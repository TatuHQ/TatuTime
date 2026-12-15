// Read-only aggregation and CSV export. Pure functions over already-loaded
// documents so the totals can be unit tested without touching disk.
//
// Amounts use each entry's effective rate (project override, else customer
// default) at read time. A future invoice snapshots these numbers; nothing in
// reports mutates stored data.

use std::collections::BTreeMap;

use crate::time::*;
use uuid::Uuid;

use crate::auth::User;
use crate::domain::{Customer, Entry};

fn margin_minor(revenue: u64, cost: u64) -> i64 {
    if revenue >= cost {
        i64::try_from(revenue - cost).unwrap_or(i64::MAX)
    } else {
        let difference = cost - revenue;
        if difference > i64::MAX as u64 {
            i64::MIN
        } else {
            -(difference as i64)
        }
    }
}

#[cfg(test)]
mod margin_tests {
    use super::margin_minor;

    #[test]
    fn margin_conversion_handles_signed_boundaries_without_wrapping() {
        assert_eq!(margin_minor(i64::MAX as u64, 0), i64::MAX);
        assert_eq!(margin_minor((i64::MAX as u64) + 1, 0), i64::MAX);
        assert_eq!(margin_minor(0, i64::MAX as u64), -i64::MAX);
        assert_eq!(margin_minor(0, (i64::MAX as u64) + 1), i64::MIN);
        assert_eq!(margin_minor(0, u64::MAX), i64::MIN);
        assert_eq!(margin_minor(10, 9), 1);
        assert_eq!(margin_minor(9, 10), -1);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Customer,
    Project,
    Week,
    Person,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SummaryRow {
    pub key: String,
    pub label: String,
    pub currency: String,
    pub hours: f64,
    pub amount_minor: u64,
    pub entries: usize,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Summary {
    pub group: String,
    pub rows: Vec<SummaryRow>,
    pub total_hours: f64,
    pub billable_hours: f64,
    pub nonbillable_hours: f64,
}

fn group_key(
    entry: &Entry,
    kind: Group,
    customer_name: &str,
    code: &str,
    user_name: &str,
) -> (String, String) {
    match kind {
        Group::Customer => (entry.customer_id.to_string(), customer_name.to_owned()),
        Group::Project => (
            format!("{}:{code}", entry.customer_id),
            format!("{customer_name} / {code}"),
        ),
        Group::Person => (
            entry.user_id.map(|u| u.to_string()).unwrap_or_default(),
            user_name.to_owned(),
        ),
        Group::Week => {
            let iso = entry.date.iso_week_date();
            (
                format!("{}-W{:02}", iso.year(), iso.week()),
                format!("{}-W{:02}", iso.year(), iso.week()),
            )
        }
    }
}

/// `billable_filter` scopes the rows to billable (`Some(true)`), non-billable
/// (`Some(false)`) or all (`None`); the billable/non-billable split in the
/// totals always reflects the full entry set.
pub fn summarise(
    entries: &[Entry],
    customers: &[Customer],
    projects: &[(Uuid, crate::domain::Project)],
    users: &[User],
    kind: Group,
    billable_filter: Option<bool>,
) -> Summary {
    let customer_by_id: BTreeMap<Uuid, &Customer> = customers.iter().map(|c| (c.id, c)).collect();
    // #256: index the per-entry lookups once (the Review D4 pattern already
    // used by `domain::generate_invoice`), instead of an `iter().find` scan
    // per entry per row.
    let user_by_id: std::collections::HashMap<Uuid, &User> =
        users.iter().map(|u| (u.id, u)).collect();
    let project_by_key: std::collections::HashMap<(Uuid, &str), &crate::domain::Project> = projects
        .iter()
        .map(|(cid, p)| ((*cid, p.code.0.as_str()), p))
        .collect();
    let user_name = |e: &Entry| -> String {
        e.user_id
            .and_then(|uid| user_by_id.get(&uid))
            .map(|u| u.name.clone())
            .unwrap_or_else(|| "(unattributed)".to_string())
    };
    let billable_hours: f64 = entries
        .iter()
        .filter(|e| e.billable)
        .map(|e| e.hours.0 as f64 / 100.0)
        .sum();
    let nonbillable_hours: f64 = entries
        .iter()
        .filter(|e| !e.billable)
        .map(|e| e.hours.0 as f64 / 100.0)
        .sum();
    let project_for = |e: &Entry| -> Option<&crate::domain::Project> {
        project_by_key
            .get(&(e.customer_id, e.project_code.0.as_str()))
            .copied()
    };
    let user_rate = |e: &Entry| -> Option<u64> {
        e.user_id
            .and_then(|uid| user_by_id.get(&uid))
            .map(|u| u.default_rate_minor)
    };

    // Rows keyed by (group, currency): effective_rates resolves the PROJECT
    // currency (#11), so ANY group can straddle currencies — a customer with
    // EUR and USD projects must never see cents added across currencies
    // (#186). The former comment claiming customer/project groups were
    // single-currency was false; weeks now follow the same rule as everything
    // else instead of a "|CURR" suffix hack on the visible key.
    let mut acc: BTreeMap<(String, String, String), AccRow> = BTreeMap::new();
    for e in entries {
        if let Some(want) = billable_filter
            && e.billable != want
        {
            continue;
        }
        let Some(customer) = customer_by_id.get(&e.customer_id) else {
            continue; // dangling reference: excluded from totals, never fabricated.
        };
        let project = project_for(e);
        let (currency, rate) = e.billing_rates(customer, project, user_rate(e));
        let label_customer = &customer.name;
        let (key, label) = group_key(e, kind, label_customer, &e.project_code.0, &user_name(e));
        let row = acc
            .entry((key, currency.0.clone(), label))
            .or_insert_with(|| AccRow {
                hours: 0.0,
                amount: 0,
                entries: 0,
            });
        row.hours += e.hours.0 as f64 / 100.0;
        row.amount = row.amount.saturating_add(e.billing_amount_minor(rate));
        row.entries += 1;
    }

    let mut rows: Vec<SummaryRow> = acc
        .into_iter()
        .map(|((key, cur, label), r)| SummaryRow {
            key,
            label,
            currency: cur,
            hours: round2(r.hours),
            amount_minor: r.amount,
            entries: r.entries,
        })
        .collect();
    rows.sort_by(|a, b| a.key.cmp(&b.key).then_with(|| a.currency.cmp(&b.currency)));

    Summary {
        group: group_name(kind).to_owned(),
        rows,
        total_hours: round2(entries.iter().map(|e| e.hours.0 as f64 / 100.0).sum()),
        billable_hours: round2(billable_hours),
        nonbillable_hours: round2(nonbillable_hours),
    }
}

#[derive(Debug)]
struct AccRow {
    hours: f64,
    amount: u64,
    entries: usize,
}

// ----------------------------------------------------- monthly time report --

/// The hierarchy level a monthly time report groups by. Unlike `Group` (the
/// money-oriented summary) this is time only, so no currency or rate is
/// resolved and every total is a plain hour count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonthlyGroup {
    Customer,
    Project,
    Task,
}

impl MonthlyGroup {
    pub fn name(self) -> &'static str {
        match self {
            MonthlyGroup::Customer => "customer",
            MonthlyGroup::Project => "project",
            MonthlyGroup::Task => "task",
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct MonthCell {
    pub month: String,
    pub hours: f64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct MonthRow {
    pub key: String,
    pub label: String,
    pub hours: f64,
    pub entries: usize,
    /// One cell per entry in `MonthlyReport::months`, in the same order.
    pub months: Vec<MonthCell>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct MonthlyReport {
    pub group: String,
    pub from: String,
    pub to: String,
    pub months: Vec<String>,
    pub rows: Vec<MonthRow>,
    pub total_hours: f64,
    pub billable_hours: f64,
    pub nonbillable_hours: f64,
}

/// Reference data needed to label a monthly report. Projects are keyed by
/// `(customer, code)`; tasks additionally carry their project code. A missing
/// reference never hides time — the row falls back to the code the entry
/// already stores.
pub struct MonthlyContext<'a> {
    pub customers: &'a [Customer],
    pub projects: &'a [(Uuid, crate::domain::Project)],
    pub tasks: &'a [(Uuid, String, crate::domain::Task)],
}

#[derive(Debug)]
struct MonthAcc {
    label: String,
    hundredths: u64,
    months: Vec<u64>,
    entries: usize,
}

fn month_key(date: CivilDate) -> String {
    format!("{:04}-{:02}", date.year(), date.month())
}

/// Every month touched by an inclusive `from`/`to` range, oldest first. The
/// store caps a range at 400 days, so this is at most fourteen months and a
/// simple walk needs no calendar arithmetic beyond the December rollover.
fn months_in_range(from: CivilDate, to: CivilDate) -> Vec<String> {
    let mut out = Vec::new();
    let (mut year, mut month) = (from.year(), from.month());
    while (year, month) <= (to.year(), to.month()) {
        out.push(format!("{year:04}-{month:02}"));
        if month == 12 {
            year += 1;
            month = 1;
        } else {
            month += 1;
        }
    }
    out
}

fn task_label(task: Option<&crate::domain::Task>, code: &str) -> String {
    match task {
        Some(task) if !task.name.trim().is_empty() && task.name != code => {
            format!("{code} ({})", task.name)
        }
        _ => code.to_owned(),
    }
}

/// The stable key and human label of one hierarchy grouping. Kept in one place
/// so the monthly and unbilled reports name a customer/project/task identically.
fn group_identity(
    entry: &Entry,
    customer: &Customer,
    project: Option<&crate::domain::Project>,
    task: Option<&crate::domain::Task>,
    kind: MonthlyGroup,
) -> (String, String) {
    let project_code = entry.project_code.0.as_str();
    match kind {
        MonthlyGroup::Customer => (customer.id.to_string(), customer.name.clone()),
        MonthlyGroup::Project => {
            let base = format!("{} / {project_code}", customer.name);
            let label = match project {
                Some(project)
                    if !project.name.trim().is_empty() && project.name != project_code =>
                {
                    format!("{base} ({})", project.name)
                }
                _ => base,
            };
            (format!("{}:{project_code}", customer.id), label)
        }
        MonthlyGroup::Task => match &entry.task_code {
            Some(task_code) => {
                let code = task_code.0.as_str();
                (
                    format!("{}:{project_code}:{code}", customer.id),
                    format!(
                        "{} / {project_code} / {}",
                        customer.name,
                        task_label(task, code)
                    ),
                )
            }
            None => (
                format!("{}:{project_code}:(no task)", customer.id),
                format!("{} / {project_code} / (no task)", customer.name),
            ),
        },
    }
}

/// Hours per month, grouped by customer, project or task. The totals are
/// accumulated as integer hundredths, so no float error can creep into a cell
/// before it is formatted for JSON.
///
/// Rows are ordered by total hours (largest first), which is also the order the
/// GUI's stacked monthly chart draws them in. A task-grouped report includes a
/// `(no task)` row for untasked entries, so the row totals always reconcile
/// with the report total.
pub fn summarise_months(
    entries: &[Entry],
    ctx: MonthlyContext<'_>,
    kind: MonthlyGroup,
    billable_filter: Option<bool>,
    from: CivilDate,
    to: CivilDate,
) -> MonthlyReport {
    let months = months_in_range(from, to);
    let month_index: std::collections::HashMap<&str, usize> = months
        .iter()
        .enumerate()
        .map(|(i, month)| (month.as_str(), i))
        .collect();
    let customer_by_id: std::collections::HashMap<Uuid, &Customer> =
        ctx.customers.iter().map(|c| (c.id, c)).collect();
    let project_by_key: std::collections::HashMap<(Uuid, &str), &crate::domain::Project> = ctx
        .projects
        .iter()
        .map(|(cid, p)| ((*cid, p.code.0.as_str()), p))
        .collect();
    let task_by_key: std::collections::HashMap<(Uuid, &str, &str), &crate::domain::Task> = ctx
        .tasks
        .iter()
        .map(|(cid, pcode, task)| ((*cid, pcode.as_str(), task.code.0.as_str()), task))
        .collect();

    let total_hundredths: u64 = entries.iter().map(|e| u64::from(e.hours.0)).sum::<u64>();
    let billable_hundredths: u64 = entries
        .iter()
        .filter(|e| e.billable)
        .map(|e| u64::from(e.hours.0))
        .sum();

    let mut acc: BTreeMap<String, MonthAcc> = BTreeMap::new();
    for entry in entries {
        if let Some(want) = billable_filter
            && entry.billable != want
        {
            continue;
        }
        let Some(customer) = customer_by_id.get(&entry.customer_id) else {
            continue; // dangling reference: never fabricate a row for it.
        };
        let project_code = entry.project_code.0.as_str();
        let project = project_by_key
            .get(&(entry.customer_id, project_code))
            .copied();
        let task = entry.task_code.as_ref().and_then(|task_code| {
            task_by_key
                .get(&(entry.customer_id, project_code, task_code.0.as_str()))
                .copied()
        });
        let (key, label) = group_identity(entry, customer, project, task, kind);
        let row = acc.entry(key).or_insert_with(|| MonthAcc {
            label,
            hundredths: 0,
            months: vec![0; months.len()],
            entries: 0,
        });
        row.hundredths = row.hundredths.saturating_add(u64::from(entry.hours.0));
        row.entries += 1;
        if let Some(&index) = month_index.get(month_key(entry.date).as_str()) {
            row.months[index] = row.months[index].saturating_add(u64::from(entry.hours.0));
        }
    }

    let mut rows: Vec<MonthRow> = acc
        .into_iter()
        .map(|(key, row)| MonthRow {
            key,
            label: row.label,
            hours: round2(row.hundredths as f64 / 100.0),
            entries: row.entries,
            months: months
                .iter()
                .enumerate()
                .map(|(i, month)| MonthCell {
                    month: month.clone(),
                    hours: round2(row.months[i] as f64 / 100.0),
                })
                .collect(),
        })
        .collect();
    rows.sort_by(|a, b| {
        b.hours
            .partial_cmp(&a.hours)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.label.cmp(&b.label))
    });

    MonthlyReport {
        group: kind.name().to_owned(),
        from: from.to_string(),
        to: to.to_string(),
        months,
        rows,
        total_hours: round2(total_hundredths as f64 / 100.0),
        billable_hours: round2(billable_hundredths as f64 / 100.0),
        nonbillable_hours: round2((total_hundredths - billable_hundredths) as f64 / 100.0),
    }
}

#[cfg(test)]
mod monthly_tests {
    use super::months_in_range;
    use crate::time::CivilDate;

    #[test]
    fn the_month_axis_crosses_a_year_boundary_in_order() {
        let from = CivilDate::new(2025, 11, 15).unwrap();
        let to = CivilDate::new(2026, 2, 2).unwrap();
        assert_eq!(
            months_in_range(from, to),
            vec!["2025-11", "2025-12", "2026-01", "2026-02"]
        );
        // A range inside one month yields exactly that month, and the first and
        // last month are included even when the bounds are mid-month.
        let from = CivilDate::new(2026, 10, 20).unwrap();
        let to = CivilDate::new(2026, 10, 21).unwrap();
        assert_eq!(months_in_range(from, to), vec!["2026-10"]);
    }
}

// ------------------------------------------------------------ unbilled time --

/// Reference data for the unbilled report. Entries already committed to a
/// **non-draft** invoice (`domain::already_invoiced`) are excluded: a draft
/// stays billable until issued, exactly as invoice generation treats it.
pub struct UnbilledContext<'a> {
    pub customers: &'a [Customer],
    pub projects: &'a [(Uuid, crate::domain::Project)],
    pub tasks: &'a [(Uuid, String, crate::domain::Task)],
    pub users: &'a [User],
    pub excluded_entries: &'a [Uuid],
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct UnbilledRow {
    pub key: String,
    pub label: String,
    pub currency: String,
    pub hours: f64,
    pub amount_minor: u64,
    pub entries: usize,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct UnbilledTotal {
    pub currency: String,
    pub amount_minor: u64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct UnbilledReport {
    pub group: String,
    pub from: String,
    pub to: String,
    pub rows: Vec<UnbilledRow>,
    pub total_hours: f64,
    pub totals: Vec<UnbilledTotal>,
}

#[derive(Debug)]
struct UnbilledAcc {
    label: String,
    currency: String,
    hundredths: u64,
    amount_minor: u64,
    entries: usize,
}

/// Billable time in `[from, to]` that no non-draft invoice has claimed yet,
/// grouped by customer, project or task and carrying the amount billable at
/// today's resolved rate (import provenance wins, as it does on an invoice).
///
/// Money is partitioned per currency (#186): a customer whose projects bill in
/// EUR and USD gets one row per currency rather than a merged cents figure.
/// Rows are ordered by amount (largest first), then hours, then label.
pub fn summarise_unbilled(
    entries: &[Entry],
    ctx: UnbilledContext<'_>,
    kind: MonthlyGroup,
    from: CivilDate,
    to: CivilDate,
) -> UnbilledReport {
    let customer_by_id: std::collections::HashMap<Uuid, &Customer> =
        ctx.customers.iter().map(|c| (c.id, c)).collect();
    let project_by_key: std::collections::HashMap<(Uuid, &str), &crate::domain::Project> = ctx
        .projects
        .iter()
        .map(|(cid, p)| ((*cid, p.code.0.as_str()), p))
        .collect();
    let task_by_key: std::collections::HashMap<(Uuid, &str, &str), &crate::domain::Task> = ctx
        .tasks
        .iter()
        .map(|(cid, pcode, task)| ((*cid, pcode.as_str(), task.code.0.as_str()), task))
        .collect();
    let user_by_id: std::collections::HashMap<Uuid, &User> =
        ctx.users.iter().map(|u| (u.id, u)).collect();
    let excluded: std::collections::HashSet<Uuid> = ctx.excluded_entries.iter().copied().collect();
    let user_rate = |entry: &Entry| -> Option<u64> {
        entry
            .user_id
            .and_then(|uid| user_by_id.get(&uid).map(|u| u.default_rate_minor))
    };

    let mut acc: BTreeMap<String, UnbilledAcc> = BTreeMap::new();
    for entry in entries {
        if !entry.billable
            || entry.externally_invoiced()
            || entry.date < from
            || entry.date > to
            || excluded.contains(&entry.id)
        {
            continue;
        }
        let Some(customer) = customer_by_id.get(&entry.customer_id) else {
            continue; // dangling reference: never fabricate a row for it.
        };
        let project_code = entry.project_code.0.as_str();
        let project = project_by_key
            .get(&(entry.customer_id, project_code))
            .copied();
        let task = entry.task_code.as_ref().and_then(|task_code| {
            task_by_key
                .get(&(entry.customer_id, project_code, task_code.0.as_str()))
                .copied()
        });
        let (base_key, label) = group_identity(entry, customer, project, task, kind);
        let (currency, rate) = entry.billing_rates(customer, project, user_rate(entry));
        let amount = entry.billing_amount_minor(rate);
        let key = format!("{base_key}|{}", currency.0);
        let row = acc.entry(key).or_insert_with(|| UnbilledAcc {
            label,
            currency: currency.0.clone(),
            hundredths: 0,
            amount_minor: 0,
            entries: 0,
        });
        row.hundredths = row.hundredths.saturating_add(u64::from(entry.hours.0));
        row.amount_minor = row.amount_minor.saturating_add(amount);
        row.entries += 1;
    }

    let total_hundredths: u64 = acc.values().map(|row| row.hundredths).sum();
    let mut rows: Vec<UnbilledRow> = acc
        .into_iter()
        .map(|(key, row)| UnbilledRow {
            key,
            label: row.label,
            currency: row.currency,
            hours: round2(row.hundredths as f64 / 100.0),
            amount_minor: row.amount_minor,
            entries: row.entries,
        })
        .collect();
    let mut currency_totals: BTreeMap<String, u64> = BTreeMap::new();
    for row in &rows {
        let total = currency_totals.entry(row.currency.clone()).or_insert(0);
        *total = total.saturating_add(row.amount_minor);
    }
    rows.sort_by(|a, b| {
        b.amount_minor
            .cmp(&a.amount_minor)
            .then_with(|| {
                b.hours
                    .partial_cmp(&a.hours)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.label.cmp(&b.label))
    });
    let totals = currency_totals
        .into_iter()
        .map(|(currency, amount_minor)| UnbilledTotal {
            currency,
            amount_minor,
        })
        .collect();

    UnbilledReport {
        group: kind.name().to_owned(),
        from: from.to_string(),
        to: to.to_string(),
        rows,
        total_hours: round2(total_hundredths as f64 / 100.0),
        totals,
    }
}

// ----------------------------------------------------------- profitability --

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ProfitRow {
    pub customer_id: String,
    pub label: String,
    pub currency: String,
    pub revenue_minor: u64,
    pub cost_minor: u64,
    pub margin_minor: i64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Profitability {
    pub rows: Vec<ProfitRow>,
}

/// Revenue (from non-draft invoices in the period) vs cost (billable-expense
/// amounts + labour: billable hours × each person's cost rate), per customer
/// AND currency (#186). Money is per-currency; no FX is applied (#29): an
/// invoice's currency, an expense's currency and a time entry's resolved
/// project currency (`#11`) each partition the ledger, so a customer working
/// in EUR and USD gets two honest rows, never a merged cents figure.
/// Reference data for profitability rows: who, in what currency, at what
/// cost. Grouped because `summarise_profit` needs the full hierarchy to
/// resolve entry currencies (#186).
pub struct ProfitContext<'a> {
    pub customers: &'a [Customer],
    pub projects: &'a [(Uuid, crate::domain::Project)],
    pub users: &'a [User],
}

pub fn summarise_profit(
    invoices: &[crate::domain::Invoice],
    expenses: &[crate::domain::Expense],
    entries: &[Entry],
    ctx: ProfitContext<'_>,
    from: CivilDate,
    to: CivilDate,
) -> Profitability {
    let customers = ctx.customers;
    let projects = ctx.projects;
    let users = ctx.users;
    use crate::domain::InvoiceStatus;
    // #256: build the per-entry indexes ONCE, outside the per-customer loop,
    // and group entries by customer, so the pass is O(records + entries) rather
    // than O(customers × entries).
    let user_by_id: std::collections::HashMap<Uuid, &User> =
        users.iter().map(|u| (u.id, u)).collect();
    let project_by_key: std::collections::HashMap<(Uuid, &str), &crate::domain::Project> = projects
        .iter()
        .map(|(cid, p)| ((*cid, p.code.0.as_str()), p))
        .collect();
    let mut entries_by_customer: std::collections::HashMap<Uuid, Vec<&Entry>> =
        std::collections::HashMap::new();
    for en in entries {
        entries_by_customer
            .entry(en.customer_id)
            .or_default()
            .push(en);
    }
    let mut rows: Vec<ProfitRow> = Vec::new();
    for c in customers {
        let entry_currency = |e: &Entry| -> String {
            if let Some(imported) = &e.imported {
                return imported.currency.0.clone();
            }
            project_by_key
                .get(&(e.customer_id, e.project_code.0.as_str()))
                .map(|p| p.currency.0.clone())
                .unwrap_or_else(|| c.currency.0.clone())
        };
        // (revenue, cost) accumulators keyed by currency.
        let mut ledger: std::collections::BTreeMap<String, (u64, u64)> =
            std::collections::BTreeMap::new();
        for i in invoices
            .iter()
            .filter(|i| !i.is_superseded())
            .filter(|i| i.customer_id == c.id && i.status != InvoiceStatus::Draft)
            .filter(|i| i.period_to >= from && i.period_from <= to)
        {
            let e = ledger.entry(i.currency.0.clone()).or_default();
            e.0 = e.0.saturating_add(i.total_minor);
        }
        for x in expenses
            .iter()
            .filter(|x| x.customer_id == c.id && x.date >= from && x.date <= to)
        {
            let e = ledger.entry(x.currency.0.clone()).or_default();
            e.1 = e.1.saturating_add(x.amount_minor);
        }
        if let Some(list) = entries_by_customer.get(&c.id) {
            for &en in list {
                if !((en.billable || en.imported.is_some()) && en.date >= from && en.date <= to) {
                    continue;
                }
                let rate = en
                    .user_id
                    .and_then(|uid| user_by_id.get(&uid).map(|u| u.cost_rate_minor))
                    .unwrap_or(0);
                let e = ledger.entry(entry_currency(en)).or_default();
                e.1 = e.1.saturating_add(en.imported_cost_minor(rate));
            }
        }
        for (currency, (revenue, cost)) in ledger {
            if revenue == 0 && cost == 0 {
                continue;
            }
            rows.push(ProfitRow {
                customer_id: c.id.to_string(),
                label: c.name.clone(),
                currency,
                revenue_minor: revenue,
                cost_minor: cost,
                margin_minor: margin_minor(revenue, cost),
            });
        }
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.margin_minor));
    Profitability { rows }
}

// ---------------------------------------------------- project profitability --

/// The honest label for revenue/cost that carries no resolvable project code
/// (#638). Manual invoice lines and expenses without one land here per
/// customer and currency instead of inventing a project.
pub const UNASSIGNED_LABEL: &str = "Unassigned";

/// One project x currency row of the project profitability report (#638).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ProjectProfitRow {
    pub customer_id: String,
    /// The customer's name; a dangling reference reads as "(unknown customer)"
    /// — the money stays visible, the label is never fabricated.
    pub customer: String,
    /// The project code; `null` only on the Unassigned row.
    pub project_code: Option<String>,
    /// Display label: `CODE (Name)` when the project resolves and carries a
    /// distinct name, else the code; `Unassigned` on the null-code row.
    pub project: String,
    pub currency: String,
    /// Sum of non-superseded, non-draft invoice LINE amounts attributed by
    /// `line.project_code`. Invoice-level tax and discount are document money
    /// and are never attributed to a project.
    pub revenue_minor: u64,
    /// Billable entries at the person's cost rate (the `summarise_profit`
    /// inclusion) + billable expenses in the period, attributed by project.
    pub cost_minor: u64,
    pub margin_minor: i64,
    /// Billable hours in hundredths.
    pub hours_hundredths: u64,
    /// Realized rate: `revenue_minor * 100 / hours_hundredths` in minor units
    /// per hour, integer-truncated; `null` when there are no billable hours.
    pub effective_rate_minor: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ProjectProfitability {
    pub rows: Vec<ProjectProfitRow>,
}

#[derive(Debug, Default)]
struct ProjectAcc {
    revenue_minor: u64,
    cost_minor: u64,
    hours_hundredths: u64,
}

/// Project-level profitability (#638): revenue vs cost, margin, billable hours
/// and the realized (effective) hourly rate, per project (customer + project
/// code) AND currency, reusing the profitability ledger's rules:
///
/// * revenue is the sum of non-superseded, non-draft invoice LINE amounts of
///   invoices overlapping `[from, to]` (`period_to >= from && period_from <=
///   to`, like `summarise_profit`/`invoice_report`), attributed by each line's
///   `project_code`;
/// * cost is billable entries at the person's cost rate (the same inclusion as
///   `summarise_profit`: billable OR imported, dated in range) plus billable
///   expenses dated in range, attributed by `project_code`;
/// * a line or expense whose code is missing or does not resolve to a project
///   rolls into an **Unassigned** row per customer and currency — the report
///   never invents a project. Entries always carry their code, so they keep it
///   even if the reference dangles (a corrupted store must not hide work).
///
/// Money is partitioned per currency exactly like `summarise_profit` (#186):
/// no FX is applied, so a project working in EUR and USD gets two honest rows.
/// The effective rate is integer math (`revenue * 100 / hundredths`, truncated)
/// and `null` on zero hours — never a float, never a divide-by-zero.
pub fn project_profit(
    invoices: &[crate::domain::Invoice],
    expenses: &[crate::domain::Expense],
    entries: &[Entry],
    ctx: ProfitContext<'_>,
    from: CivilDate,
    to: CivilDate,
) -> ProjectProfitability {
    use crate::domain::InvoiceStatus;
    // #256: index the reference data once, as in `summarise_profit`.
    let customer_by_id: std::collections::HashMap<Uuid, &Customer> =
        ctx.customers.iter().map(|c| (c.id, c)).collect();
    let project_by_key: std::collections::HashMap<(Uuid, &str), &crate::domain::Project> = ctx
        .projects
        .iter()
        .map(|(cid, p)| ((*cid, p.code.0.as_str()), p))
        .collect();
    let user_by_id: std::collections::HashMap<Uuid, &User> =
        ctx.users.iter().map(|u| (u.id, u)).collect();
    // The entry currency partition, identical to `summarise_profit`'s: import
    // provenance wins, then the project's currency (#11), then the customer's.
    let entry_currency = |e: &Entry| -> String {
        if let Some(imported) = &e.imported {
            return imported.currency.0.clone();
        }
        project_by_key
            .get(&(e.customer_id, e.project_code.0.as_str()))
            .map(|p| p.currency.0.clone())
            .or_else(|| {
                customer_by_id
                    .get(&e.customer_id)
                    .map(|c| c.currency.0.clone())
            })
            .unwrap_or_default()
    };
    // Invoice lines and expenses attribute by a RESOLVABLE code; anything else
    // (missing or unknown) is Unassigned. An entry's own code is always kept.
    let attributed_code =
        |cid: Uuid, code: Option<&crate::domain::ProjectCode>| -> Option<String> {
            code.filter(|code| project_by_key.contains_key(&(cid, code.0.as_str())))
                .map(|code| code.0.clone())
        };

    // (customer, project attribution, currency) -> ledger.
    let mut acc: std::collections::BTreeMap<(Uuid, Option<String>, String), ProjectAcc> =
        std::collections::BTreeMap::new();

    for inv in invoices
        .iter()
        .filter(|i| !i.is_superseded())
        .filter(|i| i.status != InvoiceStatus::Draft)
        .filter(|i| i.period_to >= from && i.period_from <= to)
    {
        for line in &inv.lines {
            let row = acc
                .entry((
                    inv.customer_id,
                    attributed_code(inv.customer_id, line.project_code.as_ref()),
                    inv.currency.0.clone(),
                ))
                .or_default();
            row.revenue_minor = row.revenue_minor.saturating_add(line.amount_minor);
        }
    }

    for x in expenses
        .iter()
        .filter(|x| x.billable && x.date >= from && x.date <= to)
    {
        let row = acc
            .entry((
                x.customer_id,
                attributed_code(x.customer_id, x.project_code.as_ref()),
                x.currency.0.clone(),
            ))
            .or_default();
        row.cost_minor = row.cost_minor.saturating_add(x.amount_minor);
    }

    for en in entries {
        // The `summarise_profit` labour inclusion, unchanged (#29/#186). That
        // report iterates customers, so an entry whose customer reference
        // dangles is excluded there; keep the same exclusion rather than
        // report the entry under an empty currency.
        if !((en.billable || en.imported.is_some()) && en.date >= from && en.date <= to)
            || !customer_by_id.contains_key(&en.customer_id)
        {
            continue;
        }
        let rate = en
            .user_id
            .and_then(|uid| user_by_id.get(&uid).map(|u| u.cost_rate_minor))
            .unwrap_or(0);
        let row = acc
            .entry((
                en.customer_id,
                Some(en.project_code.0.clone()),
                entry_currency(en),
            ))
            .or_default();
        row.cost_minor = row.cost_minor.saturating_add(en.imported_cost_minor(rate));
        if en.billable {
            row.hours_hundredths = row.hours_hundredths.saturating_add(u64::from(en.hours.0));
        }
    }

    let mut rows: Vec<ProjectProfitRow> = Vec::new();
    for ((cid, code, currency), row) in acc {
        if row.revenue_minor == 0 && row.cost_minor == 0 && row.hours_hundredths == 0 {
            continue;
        }
        let customer = customer_by_id
            .get(&cid)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "(unknown customer)".to_owned());
        let project = match &code {
            None => UNASSIGNED_LABEL.to_owned(),
            Some(code) => match project_by_key.get(&(cid, code.as_str())) {
                Some(p) if !p.name.trim().is_empty() && p.name != *code => {
                    format!("{code} ({})", p.name)
                }
                _ => code.clone(),
            },
        };
        let effective_rate_minor = (row.hours_hundredths > 0).then(|| {
            // Minor units per hour, truncated: integer math only, no floats.
            let per_hour = u128::from(row.revenue_minor) * 100 / u128::from(row.hours_hundredths);
            u64::try_from(per_hour).unwrap_or(u64::MAX)
        });
        rows.push(ProjectProfitRow {
            customer_id: cid.to_string(),
            customer,
            project_code: code,
            project,
            currency,
            revenue_minor: row.revenue_minor,
            cost_minor: row.cost_minor,
            margin_minor: margin_minor(row.revenue_minor, row.cost_minor),
            hours_hundredths: row.hours_hundredths,
            effective_rate_minor,
        });
    }
    // Worst margin first, then label order: the same reading order the GUI
    // shows, stable across runs.
    rows.sort_by(|a, b| {
        b.margin_minor
            .cmp(&a.margin_minor)
            .then_with(|| a.customer.cmp(&b.customer))
            .then_with(|| a.project.cmp(&b.project))
            .then_with(|| a.currency.cmp(&b.currency))
    });
    ProjectProfitability { rows }
}

#[cfg(test)]
mod project_profit_tests {
    use super::*;
    use crate::domain::{Expense, Invoice, InvoiceLine, Project};
    use crate::time::Timestamp;
    use serde_json::json;

    fn date(s: &str) -> CivilDate {
        CivilDate::strptime("%Y-%m-%d", s).unwrap()
    }

    fn customer(id: Uuid, currency: &str) -> Customer {
        serde_json::from_value(json!({
            "id": id, "name": "Acme", "currency": currency,
            "default_rate_minor": 5000, "active": true, "email": "",
        }))
        .unwrap()
    }

    fn project(cid: Uuid, code: &str, currency: &str, rate: u64) -> (Uuid, Project) {
        (
            cid,
            Project {
                customer_id: cid,
                code: crate::domain::ProjectCode::parse(code).unwrap(),
                name: code.to_owned(),
                currency: crate::domain::Currency(currency.to_owned()),
                rate_minor: rate,
                active: true,
                budget_hours: None,
                budget_amount_minor: None,
            },
        )
    }

    fn named_project(cid: Uuid, code: &str, name: &str, currency: &str) -> (Uuid, Project) {
        let (cid2, mut p) = project(cid, code, currency, 6000);
        p.name = name.to_owned();
        (cid2, p)
    }

    fn invoice(cid: Uuid, currency: &str, status: &str, lines: Vec<InvoiceLine>) -> Invoice {
        let total: u64 = lines.iter().map(|l| l.amount_minor).sum();
        serde_json::from_value(json!({
            "id": Uuid::new_v4(), "number": "INV-1", "customer_id": cid,
            "currency": currency, "period_from": "2026-10-01", "period_to": "2026-10-31",
            "lines": lines, "total_minor": total, "status": status,
            "created_at": "2026-10-05T09:00:00Z",
        }))
        .unwrap()
    }

    fn line(code: Option<&str>, amount: u64) -> InvoiceLine {
        serde_json::from_value(json!({
            "kind": "fixed", "date": "2026-10-02", "amount_minor": amount,
            "note": "Seat", "project_code": code,
        }))
        .unwrap()
    }

    fn expense(
        cid: Uuid,
        code: Option<&str>,
        currency: &str,
        amount: u64,
        billable: bool,
    ) -> Expense {
        serde_json::from_value(json!({
            "id": Uuid::new_v4(), "date": "2026-10-03", "customer_id": cid,
            "amount_minor": amount, "currency": currency, "billable": billable,
            "note": "", "project_code": code,
            "created_at": "2026-10-03T09:00:00Z", "updated_at": "2026-10-03T09:00:00Z",
        }))
        .unwrap()
    }

    fn entry(
        cid: Uuid,
        code: &str,
        date: &str,
        hundredths: u32,
        billable: bool,
        user: Option<Uuid>,
    ) -> Entry {
        // Hours deserialize from the shortest round-trip decimal text, so the
        // helper emits the same shape the API sees: "2", "2.5", "2.05".
        let whole = hundredths / 100;
        let frac = hundredths % 100;
        let text = if frac == 0 {
            format!("{whole}")
        } else if frac.is_multiple_of(10) {
            format!("{whole}.{}", frac / 10)
        } else {
            format!("{whole}.{frac:02}")
        };
        let hours: serde_json::Value = serde_json::from_str(&text).unwrap();
        serde_json::from_value(json!({
            "id": Uuid::new_v4(), "date": date, "customer_id": cid,
            "project_code": code, "hours": hours, "billable": billable,
            "note": "", "user_id": user,
            "created_at": "2026-10-02T09:00:00Z", "updated_at": "2026-10-02T09:00:00Z",
        }))
        .unwrap()
    }

    fn cost_user(id: Uuid, cost_rate: u64) -> User {
        User {
            id,
            name: "Bob".into(),
            email: "bob@x.test".into(),
            role: crate::auth::Role::Member,
            active: true,
            default_rate_minor: 0,
            cost_rate_minor: cost_rate,
            password_hash: String::new(),
            created_at: Timestamp::now(),
            session_version: 1,
        }
    }

    const FROM: &str = "2026-10-01";
    const TO: &str = "2026-10-31";
    fn from() -> CivilDate {
        date(FROM)
    }
    fn to() -> CivilDate {
        date(TO)
    }

    #[test]
    fn revenue_attributes_by_project_code_and_keeps_the_unassigned_row_honest() {
        let cid = Uuid::new_v4();
        let customers = [customer(cid, "EUR")];
        let projects = [project(cid, "P1", "EUR", 6000)];
        let invoices = vec![invoice(
            cid,
            "EUR",
            "issued",
            vec![line(Some("P1"), 12_000), line(None, 5_000)],
        )];
        let report = project_profit(
            &invoices,
            &[],
            &[],
            ProfitContext {
                customers: &customers,
                projects: &projects,
                users: &[],
            },
            from(),
            to(),
        );
        let p1 = report
            .rows
            .iter()
            .find(|r| r.project_code.as_deref() == Some("P1"))
            .unwrap();
        assert_eq!(p1.revenue_minor, 12_000);
        assert_eq!(p1.project, "P1");
        // The manual line without a code never invents a project.
        let unassigned = report
            .rows
            .iter()
            .find(|r| r.project_code.is_none())
            .unwrap();
        assert_eq!(unassigned.project, "Unassigned");
        assert_eq!(unassigned.revenue_minor, 5_000);
        assert_eq!(unassigned.effective_rate_minor, None, "zero hours, no rate");
        assert_eq!(report.rows.len(), 2);
    }

    #[test]
    fn unknown_project_codes_roll_into_the_unassigned_row() {
        let cid = Uuid::new_v4();
        let customers = [customer(cid, "EUR")];
        let projects = [project(cid, "P1", "EUR", 6000)];
        let invoices = vec![invoice(
            cid,
            "EUR",
            "issued",
            vec![line(Some("GONE"), 7_000)],
        )];
        let report = project_profit(
            &invoices,
            &[],
            &[],
            ProfitContext {
                customers: &customers,
                projects: &projects,
                users: &[],
            },
            from(),
            to(),
        );
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].project_code, None);
        assert_eq!(report.rows[0].revenue_minor, 7_000);
    }

    #[test]
    fn drafts_superseded_and_out_of_period_invoices_are_excluded() {
        let cid = Uuid::new_v4();
        let customers = [customer(cid, "EUR")];
        let projects = [project(cid, "P1", "EUR", 6000)];
        let draft = invoice(cid, "EUR", "draft", vec![line(Some("P1"), 9_000)]);
        let mut superseded = invoice(cid, "EUR", "issued", vec![line(Some("P1"), 9_000)]);
        superseded.superseded_by = Some(Uuid::new_v4());
        // A period that does not overlap [from, to] is history outside the window.
        let mut outside = invoice(cid, "EUR", "issued", vec![line(Some("P1"), 9_000)]);
        outside.period_from = date("2026-11-01");
        outside.period_to = date("2026-11-30");
        let active = invoice(cid, "EUR", "issued", vec![line(Some("P1"), 3_000)]);
        let report = project_profit(
            &[draft, superseded, outside, active],
            &[],
            &[],
            ProfitContext {
                customers: &customers,
                projects: &projects,
                users: &[],
            },
            from(),
            to(),
        );
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].revenue_minor, 3_000);
    }

    #[test]
    fn cost_includes_labour_at_cost_rates_and_billable_expenses_only() {
        let cid = Uuid::new_v4();
        let uid = Uuid::new_v4();
        let customers = [customer(cid, "EUR")];
        let projects = [project(cid, "P1", "EUR", 6000)];
        let users = [cost_user(uid, 2_000)]; // 20.00/h cost
        let entries = vec![
            // 2h billable at the person's cost rate -> 40.00.
            entry(cid, "P1", "2026-10-02", 200, true, Some(uid)),
            // Non-billable, manual: no cost lane at all.
            entry(cid, "P1", "2026-10-03", 500, false, Some(uid)),
        ];
        let expenses = vec![
            expense(cid, Some("P1"), "EUR", 5_000, true),
            expense(cid, Some("P1"), "EUR", 9_000, false),
        ];
        let report = project_profit(
            &[],
            &expenses,
            &entries,
            ProfitContext {
                customers: &customers,
                projects: &projects,
                users: &users,
            },
            from(),
            to(),
        );
        let row = report
            .rows
            .iter()
            .find(|r| r.project_code.as_deref() == Some("P1"))
            .unwrap();
        assert_eq!(row.cost_minor, 5_000 + 4_000);
        assert_eq!(row.hours_hundredths, 200);
        assert_eq!(row.margin_minor, -9_000);
        // The effective rate is integer-truncated minor units per hour:
        // 0 revenue over 2h -> 0, and null only on zero hours (asserted above).
        assert_eq!(row.effective_rate_minor, Some(0));
    }

    #[test]
    fn expenses_without_a_resolvable_code_roll_into_unassigned() {
        let cid = Uuid::new_v4();
        let customers = [customer(cid, "EUR")];
        let projects = [project(cid, "P1", "EUR", 6000)];
        let expenses = vec![
            expense(cid, None, "EUR", 2_500, true),
            expense(cid, Some("GONE"), "EUR", 1_500, true),
        ];
        let report = project_profit(
            &[],
            &expenses,
            &[],
            ProfitContext {
                customers: &customers,
                projects: &projects,
                users: &[],
            },
            from(),
            to(),
        );
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].project, "Unassigned");
        assert_eq!(report.rows[0].cost_minor, 4_000);
    }

    #[test]
    fn currencies_stay_separate_and_the_effective_rate_is_integer_math() {
        let cid = Uuid::new_v4();
        let customers = [customer(cid, "EUR")];
        let projects = [
            project(cid, "P-EUR", "EUR", 6000),
            project(cid, "P-USD", "USD", 5000),
        ];
        let invoices = vec![
            invoice(cid, "EUR", "issued", vec![line(Some("P-EUR"), 12_000)]),
            invoice(cid, "USD", "issued", vec![line(Some("P-USD"), 15_000)]),
        ];
        // 2h on each project: the EUR row earns 60.00/h, the USD row 75.00/h.
        let entries = vec![
            entry(cid, "P-EUR", "2026-10-02", 200, true, None),
            entry(cid, "P-USD", "2026-10-02", 200, true, None),
        ];
        let report = project_profit(
            &invoices,
            &[],
            &entries,
            ProfitContext {
                customers: &customers,
                projects: &projects,
                users: &[],
            },
            from(),
            to(),
        );
        assert_eq!(report.rows.len(), 2);
        let eur = report.rows.iter().find(|r| r.currency == "EUR").unwrap();
        let usd = report.rows.iter().find(|r| r.currency == "USD").unwrap();
        assert_eq!(eur.revenue_minor, 12_000);
        assert_eq!(eur.effective_rate_minor, Some(6_000)); // 120.00 / 2h
        assert_eq!(usd.revenue_minor, 15_000);
        assert_eq!(usd.effective_rate_minor, Some(7_500)); // 150.00 / 2h
        // Truncation, never rounding up: 100.01 over 3h is 33.33/h, not 33.34.
        let invoices = vec![invoice(
            cid,
            "EUR",
            "issued",
            vec![line(Some("P-EUR"), 10_001)],
        )];
        let entries = vec![entry(cid, "P-EUR", "2026-10-02", 300, true, None)];
        let report = project_profit(
            &invoices,
            &[],
            &entries,
            ProfitContext {
                customers: &customers,
                projects: &projects,
                users: &[],
            },
            from(),
            to(),
        );
        assert_eq!(report.rows[0].effective_rate_minor, Some(3_333));
    }

    #[test]
    fn project_labels_use_the_name_when_it_differs_from_the_code() {
        let cid = Uuid::new_v4();
        let customers = [customer(cid, "EUR")];
        let projects = [named_project(cid, "P1", "Website relaunch", "EUR")];
        let invoices = vec![invoice(cid, "EUR", "issued", vec![line(Some("P1"), 1_000)])];
        let report = project_profit(
            &invoices,
            &[],
            &[],
            ProfitContext {
                customers: &customers,
                projects: &projects,
                users: &[],
            },
            from(),
            to(),
        );
        assert_eq!(report.rows[0].project, "P1 (Website relaunch)");
    }

    #[test]
    fn a_dangling_customer_stays_visible_under_an_honest_label() {
        let cid = Uuid::new_v4();
        let invoices = vec![invoice(cid, "EUR", "issued", vec![line(None, 2_000)])];
        let report = project_profit(
            &invoices,
            &[],
            &[],
            ProfitContext {
                customers: &[],
                projects: &[],
                users: &[],
            },
            from(),
            to(),
        );
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].customer, "(unknown customer)");
        assert_eq!(report.rows[0].project, "Unassigned");
        assert_eq!(report.rows[0].revenue_minor, 2_000);
    }

    #[test]
    fn an_entry_keeps_its_own_code_even_when_the_project_reference_dangles() {
        // Entries always carry their code, so a corrupted store's dangling
        // project reference must not hide the work: the row keeps the code and
        // reads as the code itself, and it never rolls into Unassigned.
        let cid = Uuid::new_v4();
        let customers = [customer(cid, "EUR")];
        let projects = [project(cid, "P1", "EUR", 6000)];
        let entries = vec![entry(cid, "GONE", "2026-10-02", 100, true, None)];
        let report = project_profit(
            &[],
            &[],
            &entries,
            ProfitContext {
                customers: &customers,
                projects: &projects,
                users: &[],
            },
            from(),
            to(),
        );
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].project_code.as_deref(), Some("GONE"));
        assert_eq!(report.rows[0].project, "GONE");
        assert_eq!(report.rows[0].hours_hundredths, 100);
    }

    #[test]
    fn period_filtering_applies_to_entries_and_expenses_by_date() {
        let cid = Uuid::new_v4();
        let customers = [customer(cid, "EUR")];
        let projects = [project(cid, "P1", "EUR", 6000)];
        let entries = vec![
            entry(cid, "P1", "2026-09-30", 100, true, None), // before the window
            entry(cid, "P1", "2026-10-15", 100, true, None), // inside
            entry(cid, "P1", "2026-11-01", 100, true, None), // after
        ];
        let expenses = vec![
            expense(cid, Some("P1"), "EUR", 1_000, true), // 2026-10-03, inside
        ];
        let report = project_profit(
            &[],
            &expenses,
            &entries,
            ProfitContext {
                customers: &customers,
                projects: &projects,
                users: &[],
            },
            from(),
            to(),
        );
        let row = report
            .rows
            .iter()
            .find(|r| r.project_code.as_deref() == Some("P1"))
            .unwrap();
        assert_eq!(row.hours_hundredths, 100);
        assert_eq!(row.cost_minor, 1_000);
    }
}

// --------------------------------------------------------- invoice reports --

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct InvoiceReportRow {
    pub customer_id: String,
    pub label: String,
    pub currency: String,
    pub revenue_minor: u64,
    pub invoices: usize,
    /// Collected ledger total across the window (#114).
    pub paid_minor: u64,
    /// Still-collectable balance; written-off amounts are forgiven, not
    /// outstanding (#114).
    pub balance_minor: u64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct InvoiceReport {
    pub rows: Vec<InvoiceReportRow>,
    pub draft: usize,
    pub issued: usize,
    pub paid: usize,
    pub overdue: usize,
    /// Revenue by currency over the full non-draft set (#186): a single
    /// `total_revenue_minor` summed cents across currencies, which is not a
    /// meaningful number — consumers must use this map.
    pub revenue_by_currency: std::collections::BTreeMap<String, u64>,
    /// #114 additions: the two open/late lifecycle states.
    pub partly_paid: usize,
    pub written_off: usize,
}

/// Revenue by customer from non-draft invoices overlapping `[from, to]`, plus
/// overall status counts (#31).
pub fn invoice_report(
    invoices: &[crate::domain::Invoice],
    customers: &[Customer],
    from: CivilDate,
    to: CivilDate,
) -> InvoiceReport {
    use crate::domain::InvoiceStatus;
    // One register rule for every aggregate in this report (#511): a superseded
    // original is history, not an active document, so it sits out of the rows,
    // the status counts and the revenue map alike. Counting it too made a
    // revised invoice appear twice — double revenue on the panel's headline
    // card, and `issued` one higher than the table below it. The in-range
    // filter (#517) keeps every aggregate — rows and counts alike — inside
    // the `[from, to]` window, matching the row loop below.
    let active: Vec<&crate::domain::Invoice> = invoices
        .iter()
        .filter(|i| !i.is_superseded())
        .filter(|i| i.period_to >= from && i.period_from <= to)
        .collect();
    let mut rows: Vec<InvoiceReportRow> = Vec::new();
    for c in customers {
        let mine: Vec<&crate::domain::Invoice> = active
            .iter()
            .copied()
            .filter(|i| i.customer_id == c.id && i.status != InvoiceStatus::Draft)
            .collect();
        if mine.is_empty() {
            continue;
        }
        // #186: partition by INVOICE currency (projects carry independent
        // currencies since #11, so one customer can hold EUR and USD
        // invoices). Summing their cents into one row labeled with the
        // customer's default currency produced silently wrong money.
        let mut by_cur: std::collections::BTreeMap<String, Vec<&crate::domain::Invoice>> =
            std::collections::BTreeMap::new();
        for i in &mine {
            by_cur.entry(i.currency.0.clone()).or_default().push(i);
        }
        for (cur, invs) in by_cur {
            rows.push(InvoiceReportRow {
                customer_id: c.id.to_string(),
                label: c.name.clone(),
                currency: cur,
                revenue_minor: invs.iter().map(|i| i.total_minor).sum(),
                invoices: invs.len(),
                paid_minor: invs.iter().map(|i| i.paid_minor()).sum(),
                balance_minor: invs.iter().map(|i| i.balance_minor()).sum(),
            });
        }
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.revenue_minor));
    InvoiceReport {
        rows,
        draft: active
            .iter()
            .filter(|i| i.status == InvoiceStatus::Draft)
            .count(),
        issued: active
            .iter()
            .filter(|i| i.status == InvoiceStatus::Issued)
            .count(),
        paid: active
            .iter()
            .filter(|i| i.status == InvoiceStatus::Paid)
            .count(),
        overdue: active
            .iter()
            .filter(|i| {
                i.status.is_open() && i.balance_minor() > 0 && i.due_date.is_some_and(|d| d < to)
            })
            .count(),
        revenue_by_currency: {
            // Drafts are excluded here — the panel bills off this figure, and a
            // draft is not paid work.
            let mut m: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
            for i in active.iter().filter(|i| i.status != InvoiceStatus::Draft) {
                let e = m.entry(i.currency.0.clone()).or_insert(0);
                *e = e.saturating_add(i.total_minor);
            }
            m
        },
        partly_paid: active
            .iter()
            .filter(|i| i.status == InvoiceStatus::PartlyPaid)
            .count(),
        written_off: active
            .iter()
            .filter(|i| i.status == InvoiceStatus::WrittenOff)
            .count(),
    }
}

/// CSV export of invoices for accountants / other tools (#31).
pub fn invoice_csv(invoices: &[crate::domain::Invoice], customers: &[Customer]) -> String {
    let name = |id: Uuid| {
        customers
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.name.clone())
            .unwrap_or_default()
    };
    // #114: paid/balance columns appended (existing positions stable for
    // consumers that parse by index).
    let mut out = String::from(
        "number,customer,period_from,period_to,currency,total_minor,status,issued_at,due_date,paid_at,payment_reference,paid_minor,balance_minor,write_off_reason\n",
    );
    for i in invoices.iter().filter(|invoice| !invoice.is_superseded()) {
        let fields = [
            i.number.clone(),
            name(i.customer_id),
            i.period_from.strftime("%Y-%m-%d").to_string(),
            i.period_to.strftime("%Y-%m-%d").to_string(),
            i.currency.0.clone(),
            i.total_minor.to_string(),
            format!("{:?}", i.status).to_lowercase(),
            i.issued_at.map(|t| t.to_string()).unwrap_or_default(),
            i.due_date
                .map(|d| d.strftime("%Y-%m-%d").to_string())
                .unwrap_or_default(),
            i.paid_at.map(|t| t.to_string()).unwrap_or_default(),
            i.payment_reference.clone(),
            i.paid_minor().to_string(),
            i.balance_minor().to_string(),
            i.write_off_reason.clone(),
        ];
        let joined = fields
            .iter()
            .map(|f| csv_escape(f))
            .collect::<Vec<_>>()
            .join(",");
        out.push_str(&joined);
        out.push('\n');
    }
    out
}

// ------------------------------------------------------------- receivables --

/// The aging bucket an open invoice's balance falls into, measured from its
/// due date to the report date (#637). An invoice without a due date never
/// ages, so it keeps its own bucket instead of silently joining one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum ReceivablesBucket {
    /// No due date on the document: listed separately, never aged.
    #[serde(rename = "undated")]
    Undated,
    /// Due today or later: outstanding, but not late yet.
    #[serde(rename = "not_due")]
    NotDue,
    /// 1–30 days past due.
    #[serde(rename = "d1_30")]
    D1To30,
    /// 31–60 days past due.
    #[serde(rename = "d31_60")]
    D31To60,
    /// 61–90 days past due.
    #[serde(rename = "d61_90")]
    D61To90,
    /// More than 90 days past due.
    #[serde(rename = "d90_plus")]
    D90Plus,
}

/// The bucket and the day count behind it for one due date. `days_overdue` is
/// `None` exactly when `due` is `None`; it may be negative (the due date is
/// still ahead), and `<= 0` never counts as late.
fn receivables_bucket(
    due: Option<CivilDate>,
    today: CivilDate,
) -> (ReceivablesBucket, Option<i64>) {
    let Some(due) = due else {
        return (ReceivablesBucket::Undated, None);
    };
    let days = (today - due).num_days();
    let bucket = if days <= 0 {
        ReceivablesBucket::NotDue
    } else if days <= 30 {
        ReceivablesBucket::D1To30
    } else if days <= 60 {
        ReceivablesBucket::D31To60
    } else if days <= 90 {
        ReceivablesBucket::D61To90
    } else {
        ReceivablesBucket::D90Plus
    };
    (bucket, Some(days))
}

/// One (customer, currency) cell of the aging table (#637).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ReceivablesRow {
    pub customer_id: String,
    pub label: String,
    pub currency: String,
    /// Balance whose due date is today or later.
    pub not_due_minor: u64,
    pub d1_30_minor: u64,
    pub d31_60_minor: u64,
    pub d61_90_minor: u64,
    pub d90_plus_minor: u64,
    /// Balance on invoices that carry no due date.
    pub undated_minor: u64,
    /// Sum of the six buckets — what this customer owes in this currency.
    pub outstanding_minor: u64,
    pub invoice_count: usize,
    /// Oldest due date across the row's open invoices; `null` when every one
    /// of them is undated.
    pub oldest_due_date: Option<String>,
}

/// One open invoice in the drill-down list (#637).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ReceivablesInvoice {
    pub id: String,
    pub number: String,
    pub customer_id: String,
    pub label: String,
    pub currency: String,
    /// RFC 3339 issue time; `null` only on a legacy document that was never
    /// stamped.
    pub issued_at: Option<String>,
    /// ISO date of the resolved due date (#116); `null` when the document
    /// carries none.
    pub due_date: Option<String>,
    /// Days past the due date as of the report date; negative while the due
    /// date is ahead, `null` when the invoice is undated.
    pub days_overdue: Option<i64>,
    /// Still-collectable balance (#114): a partial payment contributes only
    /// its remainder.
    pub balance_minor: u64,
    pub bucket: ReceivablesBucket,
}

/// Outstanding amount of one currency (#186): the report never sums cents
/// across currencies.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ReceivablesTotal {
    pub currency: String,
    pub amount_minor: u64,
}

/// The receivables aging report (#637): what is outstanding per customer and
/// currency as of one date, with the open invoices behind every figure.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Receivables {
    /// The report date every bucket is measured against.
    pub as_of: String,
    /// One row per (customer, currency) holding an outstanding balance,
    /// ordered by outstanding (largest first), then currency, then label.
    pub rows: Vec<ReceivablesRow>,
    /// Drill-down of every open invoice, most overdue first; undated invoices
    /// come last, ordered by number.
    pub invoices: Vec<ReceivablesInvoice>,
    /// Outstanding per currency (#186).
    pub totals: Vec<ReceivablesTotal>,
}

#[derive(Debug, Default)]
struct ReceivablesAcc {
    not_due: u64,
    d1_30: u64,
    d31_60: u64,
    d61_90: u64,
    d90_plus: u64,
    undated: u64,
    count: usize,
    oldest_due: Option<CivilDate>,
}

fn add_balance(acc: &mut ReceivablesAcc, bucket: ReceivablesBucket, amount: u64) {
    match bucket {
        ReceivablesBucket::Undated => acc.undated = acc.undated.saturating_add(amount),
        ReceivablesBucket::NotDue => acc.not_due = acc.not_due.saturating_add(amount),
        ReceivablesBucket::D1To30 => acc.d1_30 = acc.d1_30.saturating_add(amount),
        ReceivablesBucket::D31To60 => acc.d31_60 = acc.d31_60.saturating_add(amount),
        ReceivablesBucket::D61To90 => acc.d61_90 = acc.d61_90.saturating_add(amount),
        ReceivablesBucket::D90Plus => acc.d90_plus = acc.d90_plus.saturating_add(amount),
    }
}

/// Receivables aging as of `today` (#637): the outstanding balance per
/// customer and currency, split into aging buckets, with the open invoices
/// behind every figure.
///
/// Inclusion is the receivable rule the dashboard summary and the reminder
/// emails already use (`domain::summarise_invoices`, #114): an invoice counts
/// when it is not superseded (a superseded original is history, #511), its
/// status is open (`issued` or `partly_paid`) and its BALANCE is positive —
/// drafts are not billable yet, paid and written-off invoices are closed, and
/// a partly paid invoice contributes only its remainder.
///
/// Money is partitioned per currency (#186): a customer holding EUR and USD
/// invoices gets one row per currency, and `totals` never sums cents across
/// currencies. Rows are ordered by outstanding (largest first); the drill-down
/// is ordered by days overdue (most overdue first, undated last).
pub fn receivables(
    invoices: &[crate::domain::Invoice],
    customers: &[Customer],
    today: CivilDate,
) -> Receivables {
    let customer_by_id: BTreeMap<Uuid, &Customer> = customers.iter().map(|c| (c.id, c)).collect();
    // A deleted customer must never hide real money: the row keeps the
    // balance under a neutral label instead of dropping it (#186's rule —
    // every outstanding cent stays visible somewhere).
    let label_of = |id: Uuid| -> String {
        customer_by_id
            .get(&id)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "(unknown customer)".to_string())
    };

    let open: Vec<&crate::domain::Invoice> = invoices
        .iter()
        .filter(|i| !i.is_superseded())
        .filter(|i| i.status.is_open() && i.balance_minor() > 0)
        .collect();

    let mut acc: BTreeMap<(Uuid, String), ReceivablesAcc> = BTreeMap::new();
    for i in &open {
        let (bucket, _) = receivables_bucket(i.due_date, today);
        let row = acc
            .entry((i.customer_id, i.currency.0.clone()))
            .or_default();
        add_balance(row, bucket, i.balance_minor());
        row.count += 1;
        if let Some(due) = i.due_date {
            row.oldest_due = Some(row.oldest_due.map_or(due, |oldest| oldest.min(due)));
        }
    }

    let mut rows: Vec<ReceivablesRow> = acc
        .into_iter()
        .map(|((cid, currency), a)| {
            let outstanding = a
                .not_due
                .saturating_add(a.d1_30)
                .saturating_add(a.d31_60)
                .saturating_add(a.d61_90)
                .saturating_add(a.d90_plus)
                .saturating_add(a.undated);
            ReceivablesRow {
                customer_id: cid.to_string(),
                label: label_of(cid),
                currency,
                not_due_minor: a.not_due,
                d1_30_minor: a.d1_30,
                d31_60_minor: a.d31_60,
                d61_90_minor: a.d61_90,
                d90_plus_minor: a.d90_plus,
                undated_minor: a.undated,
                outstanding_minor: outstanding,
                invoice_count: a.count,
                oldest_due_date: a.oldest_due.map(|d| d.strftime("%Y-%m-%d").to_string()),
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        b.outstanding_minor
            .cmp(&a.outstanding_minor)
            .then_with(|| a.currency.cmp(&b.currency))
            .then_with(|| a.label.cmp(&b.label))
    });

    let mut invoices: Vec<ReceivablesInvoice> = open
        .into_iter()
        .map(|i| {
            let (bucket, days_overdue) = receivables_bucket(i.due_date, today);
            ReceivablesInvoice {
                id: i.id.to_string(),
                number: i.number.clone(),
                customer_id: i.customer_id.to_string(),
                label: label_of(i.customer_id),
                currency: i.currency.0.clone(),
                issued_at: i.issued_at.map(|t| t.to_string()),
                due_date: i.due_date.map(|d| d.strftime("%Y-%m-%d").to_string()),
                days_overdue,
                balance_minor: i.balance_minor(),
                bucket,
            }
        })
        .collect();
    invoices.sort_by(|a, b| {
        b.days_overdue
            .unwrap_or(i64::MIN)
            .cmp(&a.days_overdue.unwrap_or(i64::MIN))
            .then_with(|| a.number.cmp(&b.number))
    });

    let mut currency_totals: BTreeMap<String, u64> = BTreeMap::new();
    for row in &rows {
        let total = currency_totals.entry(row.currency.clone()).or_insert(0);
        *total = total.saturating_add(row.outstanding_minor);
    }
    let totals = currency_totals
        .into_iter()
        .map(|(currency, amount_minor)| ReceivablesTotal {
            currency,
            amount_minor,
        })
        .collect();

    Receivables {
        as_of: today.to_string(),
        rows,
        invoices,
        totals,
    }
}

#[cfg(test)]
mod receivables_tests {
    use super::*;
    use crate::domain::{Currency, Invoice, InvoicePayment, InvoiceStatus};

    fn customer(id: Uuid, name: &str, currency: &str) -> Customer {
        Customer {
            id,
            invoice_prefix: String::new(),
            name: name.to_owned(),
            currency: Currency(currency.into()),
            default_rate_minor: 6000,
            active: true,
            email: String::new(),
            payment_terms: None,
            invoice_notes: String::new(),
            invoice_subject: String::new(),
            address: None,
            contacts: Vec::new(),
            tax_hundredths: 0,
            discount_hundredths: 0,
            payment_details: None,
            legal_id: String::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn invoice(
        id: Uuid,
        customer_id: Uuid,
        number: &str,
        currency: &str,
        total: u64,
        status: InvoiceStatus,
        due: Option<CivilDate>,
        payments: u64,
        superseded_by: Option<Uuid>,
    ) -> Invoice {
        Invoice {
            imported: None,
            supersedes: None,
            superseded_by,
            document: Default::default(),
            id,
            number: number.to_owned(),
            customer_id,
            currency: Currency(currency.into()),
            period_from: CivilDate::new(2026, 1, 1).unwrap(),
            period_to: CivilDate::new(2026, 1, 7).unwrap(),
            lines: vec![],
            total_minor: total,
            status,
            created_at: Timestamp::now(),
            issued_at: Some(Timestamp::now()),
            due_date: due,
            paid_at: None,
            payment_reference: String::new(),
            pdf: None,
            payments: if payments > 0 {
                vec![InvoicePayment {
                    id: Uuid::new_v4(),
                    amount_minor: payments,
                    received_at: Timestamp::now(),
                    reference: String::new(),
                    method: "manual".into(),
                }]
            } else {
                vec![]
            },
            write_off_reason: String::new(),
            written_off_at: None,
            tax_hundredths: 0,
            discount_hundredths: 0,
            subject: String::new(),
            terms: None,
        }
    }

    fn day(offset: i64) -> CivilDate {
        let base = CivilDate::new(2026, 6, 15).unwrap();
        if offset >= 0 {
            base.checked_add_days(u64::try_from(offset).unwrap())
                .unwrap()
        } else {
            base.checked_sub(jiff::Span::new().days(-offset)).unwrap()
        }
    }

    #[test]
    fn bucket_boundaries_are_inclusive_on_the_early_side() {
        // Due today (and any future date) is outstanding but not late.
        let cid = Uuid::new_v4();
        let cases = [
            (day(1), ReceivablesBucket::NotDue),   // tomorrow
            (day(0), ReceivablesBucket::NotDue),   // due today
            (day(-1), ReceivablesBucket::D1To30),  // 1 day late
            (day(-30), ReceivablesBucket::D1To30), // 30 days late
            (day(-31), ReceivablesBucket::D31To60),
            (day(-60), ReceivablesBucket::D31To60),
            (day(-61), ReceivablesBucket::D61To90),
            (day(-90), ReceivablesBucket::D61To90),
            (day(-91), ReceivablesBucket::D90Plus),
            (day(-400), ReceivablesBucket::D90Plus),
        ];
        let invoices: Vec<Invoice> = cases
            .iter()
            .enumerate()
            .map(|(n, (due, _))| {
                invoice(
                    Uuid::new_v4(),
                    cid,
                    &format!("INV-{n:04}"),
                    "EUR",
                    1000,
                    InvoiceStatus::Issued,
                    Some(*due),
                    0,
                    None,
                )
            })
            .collect();
        let report = receivables(&invoices, &[customer(cid, "Acme", "EUR")], day(0));
        assert_eq!(report.invoices.len(), cases.len());
        // The drill-down is ordered by days overdue, so pair by number, not
        // position.
        for (n, (due, want)) in cases.iter().enumerate() {
            let inv = report
                .invoices
                .iter()
                .find(|i| i.number == format!("INV-{n:04}"))
                .expect("every case invoice is in the drill-down");
            assert_eq!(
                &inv.bucket, want,
                "due {due} must land in {want:?}, got {:?}",
                inv.bucket
            );
            // The day count agrees with the bucket by construction.
            let (_, days) = receivables_bucket(Some(*due), day(0));
            assert_eq!(inv.days_overdue, days);
        }
        // Most overdue first, due-today-or-later last.
        let days: Vec<i64> = report
            .invoices
            .iter()
            .map(|i| i.days_overdue.unwrap())
            .collect();
        let mut sorted = days.clone();
        sorted.sort_unstable_by(|a, b| b.cmp(a));
        assert_eq!(days, sorted);
    }

    #[test]
    fn partly_paid_contributes_only_its_balance_and_closed_states_never_appear() {
        let cid = Uuid::new_v4();
        let mut invoices = vec![
            invoice(
                Uuid::new_v4(),
                cid,
                "INV-0001",
                "EUR",
                10_000,
                InvoiceStatus::PartlyPaid,
                Some(day(-5)),
                4_000,
                None,
            ),
            // Closed states: out of the report entirely.
            invoice(
                Uuid::new_v4(),
                cid,
                "INV-0002",
                "EUR",
                5_000,
                InvoiceStatus::Paid,
                Some(day(-5)),
                5_000,
                None,
            ),
            invoice(
                Uuid::new_v4(),
                cid,
                "INV-0003",
                "EUR",
                5_000,
                InvoiceStatus::WrittenOff,
                Some(day(-5)),
                0,
                None,
            ),
            invoice(
                Uuid::new_v4(),
                cid,
                "INV-0004",
                "EUR",
                5_000,
                InvoiceStatus::Draft,
                None,
                0,
                None,
            ),
            // A superseded original is history; only the revision counts.
            invoice(
                Uuid::new_v4(),
                cid,
                "INV-0005",
                "EUR",
                7_000,
                InvoiceStatus::Issued,
                Some(day(-5)),
                0,
                Some(Uuid::new_v4()),
            ),
        ];
        let revision = invoice(
            Uuid::new_v4(),
            cid,
            "INV-0005",
            "EUR",
            8_000,
            InvoiceStatus::Issued,
            Some(day(-5)),
            0,
            None,
        );
        invoices.push(revision.clone());
        let report = receivables(&invoices, &[customer(cid, "Acme", "EUR")], day(0));
        assert_eq!(report.rows.len(), 1);
        let row = &report.rows[0];
        // 6000 (the partial remainder) + 8000 (the revision); the superseded
        // original's 7000 never joins.
        assert_eq!(row.d1_30_minor, 14_000);
        assert_eq!(row.outstanding_minor, 14_000);
        assert_eq!(row.invoice_count, 2);
        assert_eq!(
            report
                .invoices
                .iter()
                .map(|i| i.number.as_str())
                .collect::<Vec<_>>(),
            vec!["INV-0001", "INV-0005"]
        );
        let partial = report
            .invoices
            .iter()
            .find(|i| i.number == "INV-0001")
            .unwrap();
        assert_eq!(partial.balance_minor, 6_000);
    }

    #[test]
    fn undated_invoices_form_their_own_bucket_and_sort_last() {
        let cid = Uuid::new_v4();
        let invoices = vec![
            invoice(
                Uuid::new_v4(),
                cid,
                "INV-0001",
                "EUR",
                1_000,
                InvoiceStatus::Issued,
                None,
                0,
                None,
            ),
            invoice(
                Uuid::new_v4(),
                cid,
                "INV-0002",
                "EUR",
                2_000,
                InvoiceStatus::Issued,
                Some(day(-2)),
                0,
                None,
            ),
        ];
        let report = receivables(&invoices, &[customer(cid, "Acme", "EUR")], day(0));
        let row = &report.rows[0];
        assert_eq!(row.undated_minor, 1_000);
        assert_eq!(row.d1_30_minor, 2_000);
        assert_eq!(row.outstanding_minor, 3_000);
        // The overdue invoice leads; the undated one comes last.
        assert_eq!(
            report
                .invoices
                .iter()
                .map(|i| i.number.as_str())
                .collect::<Vec<_>>(),
            vec!["INV-0002", "INV-0001"]
        );
        let undated = report
            .invoices
            .iter()
            .find(|i| i.number == "INV-0001")
            .unwrap();
        assert_eq!(undated.bucket, ReceivablesBucket::Undated);
        assert_eq!(undated.days_overdue, None);
        assert_eq!(undated.due_date, None);
    }

    #[test]
    fn currencies_never_mix_and_rows_order_by_outstanding() {
        let cid = Uuid::new_v4();
        let cid2 = Uuid::new_v4();
        let invoices = vec![
            // Acme EUR: 100.00 (bigger).
            invoice(
                Uuid::new_v4(),
                cid,
                "INV-0001",
                "EUR",
                10_000,
                InvoiceStatus::Issued,
                Some(day(-2)),
                0,
                None,
            ),
            // Acme USD: 50.00 (smaller, separate row).
            invoice(
                Uuid::new_v4(),
                cid,
                "INV-0002",
                "USD",
                5_000,
                InvoiceStatus::Issued,
                Some(day(-2)),
                0,
                None,
            ),
            // Beta EUR: 10.00 (smallest).
            invoice(
                Uuid::new_v4(),
                cid2,
                "INV-0003",
                "EUR",
                1_000,
                InvoiceStatus::Issued,
                Some(day(-2)),
                0,
                None,
            ),
        ];
        let customers = vec![customer(cid, "Acme", "EUR"), customer(cid2, "Beta", "EUR")];
        let report = receivables(&invoices, &customers, day(0));
        assert_eq!(report.rows.len(), 3);
        assert_eq!(report.rows[0].outstanding_minor, 10_000);
        assert_eq!(report.rows[0].label, "Acme");
        assert_eq!(report.rows[1].outstanding_minor, 5_000);
        assert_eq!(report.rows[2].outstanding_minor, 1_000);
        // Totals stay per currency: no merged cents figure (#186).
        let totals: Vec<(&str, u64)> = report
            .totals
            .iter()
            .map(|t| (t.currency.as_str(), t.amount_minor))
            .collect();
        assert_eq!(totals, vec![("EUR", 11_000), ("USD", 5_000)]);
        assert_eq!(report.as_of, "2026-06-15");
    }

    #[test]
    fn totals_reconcile_with_the_dashboard_outstanding() {
        let cid = Uuid::new_v4();
        let invoices = vec![
            invoice(
                Uuid::new_v4(),
                cid,
                "INV-0001",
                "EUR",
                10_000,
                InvoiceStatus::Issued,
                Some(day(-2)),
                0,
                None,
            ),
            invoice(
                Uuid::new_v4(),
                cid,
                "INV-0002",
                "EUR",
                8_000,
                InvoiceStatus::PartlyPaid,
                Some(day(-40)),
                3_000,
                None,
            ),
            invoice(
                Uuid::new_v4(),
                cid,
                "INV-0003",
                "USD",
                9_000,
                InvoiceStatus::Issued,
                None,
                0,
                None,
            ),
            // Excluded from both sides: paid and written-off.
            invoice(
                Uuid::new_v4(),
                cid,
                "INV-0004",
                "EUR",
                5_000,
                InvoiceStatus::Paid,
                Some(day(-2)),
                5_000,
                None,
            ),
            invoice(
                Uuid::new_v4(),
                cid,
                "INV-0005",
                "EUR",
                5_000,
                InvoiceStatus::WrittenOff,
                Some(day(-2)),
                0,
                None,
            ),
        ];
        let report = receivables(&invoices, &[customer(cid, "Acme", "EUR")], day(0));
        let summary = crate::domain::summarise_invoices(&invoices, day(0));
        for total in &report.totals {
            assert_eq!(
                Some(total.amount_minor),
                summary.outstanding.get(&total.currency).copied(),
                "{} must agree with the dashboard outstanding",
                total.currency
            );
        }
        assert_eq!(report.totals.len(), summary.outstanding.len());
    }

    #[test]
    fn a_deleted_customer_keeps_its_balance_under_a_neutral_label() {
        let invoice = invoice(
            Uuid::new_v4(),
            Uuid::new_v4(),
            "INV-0001",
            "EUR",
            4_200,
            InvoiceStatus::Issued,
            Some(day(-2)),
            0,
            None,
        );
        let report = receivables(&[invoice], &[], day(0));
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].label, "(unknown customer)");
        assert_eq!(report.rows[0].outstanding_minor, 4_200);
        assert_eq!(report.totals[0].amount_minor, 4_200);
    }

    #[test]
    fn the_oldest_due_date_wins_over_every_bucket_and_is_null_when_undated() {
        let cid = Uuid::new_v4();
        let invoices = vec![
            invoice(
                Uuid::new_v4(),
                cid,
                "INV-0001",
                "EUR",
                1_000,
                InvoiceStatus::Issued,
                Some(day(-95)),
                0,
                None,
            ),
            invoice(
                Uuid::new_v4(),
                cid,
                "INV-0002",
                "EUR",
                1_000,
                InvoiceStatus::Issued,
                Some(day(-3)),
                0,
                None,
            ),
        ];
        let report = receivables(&invoices, &[customer(cid, "Acme", "EUR")], day(0));
        assert_eq!(
            report.rows[0].oldest_due_date.as_deref(),
            Some("2026-03-12")
        );
        let undated_only = vec![invoice(
            Uuid::new_v4(),
            cid,
            "INV-0003",
            "EUR",
            1_000,
            InvoiceStatus::Issued,
            None,
            0,
            None,
        )];
        let report = receivables(&undated_only, &[customer(cid, "Acme", "EUR")], day(0));
        assert_eq!(report.rows[0].oldest_due_date, None);
    }
}

fn group_name(kind: Group) -> &'static str {
    match kind {
        Group::Customer => "customer",
        Group::Project => "project",
        Group::Person => "person",
        Group::Week => "week",
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// CSV export: one row per entry with the rate and amount that a report shows.
pub fn export_csv(
    entries: &[Entry],
    customers: &[Customer],
    projects: &[(Uuid, crate::domain::Project)],
    users: &[User],
    customer_filter: Option<Uuid>,
) -> String {
    let customer_by_id: BTreeMap<Uuid, &Customer> = customers.iter().map(|c| (c.id, c)).collect();
    // #256: index the per-entry lookups once, as in `summarise`.
    let user_by_id: std::collections::HashMap<Uuid, &User> =
        users.iter().map(|u| (u.id, u)).collect();
    let project_by_key: std::collections::HashMap<(Uuid, &str), &crate::domain::Project> = projects
        .iter()
        .map(|(cid, p)| ((*cid, p.code.0.as_str()), p))
        .collect();
    let project_for = |e: &Entry| -> Option<&crate::domain::Project> {
        project_by_key
            .get(&(e.customer_id, e.project_code.0.as_str()))
            .copied()
    };
    let user_rate = |e: &Entry| -> Option<u64> {
        e.user_id
            .and_then(|uid| user_by_id.get(&uid))
            .map(|u| u.default_rate_minor)
    };

    let mut out = String::new();
    out.push_str(
        "date,customer,project_code,task_code,hours,billable,currency,hourly_rate,amount,note\n",
    );
    for e in entries {
        if let Some(fid) = customer_filter
            && e.customer_id != fid
        {
            continue;
        }
        let Some(customer) = customer_by_id.get(&e.customer_id) else {
            continue;
        };
        let project = project_for(e);
        let (currency, rate) = e.billing_rates(customer, project, user_rate(e));
        let hours = e.hours.0 as f64 / 100.0;
        let amount = e.billing_amount_minor(rate);
        let fields = [
            e.date.strftime("%Y-%m-%d").to_string(),
            customer.name.clone(),
            e.project_code.0.clone(),
            e.task_code
                .as_ref()
                .map(|c| c.0.clone())
                .unwrap_or_default(),
            format!("{:.2}", hours),
            if e.billable {
                "yes".to_string()
            } else {
                "no".to_string()
            },
            currency.0.clone(),
            format!("{:.2}", rate as f64 / 100.0),
            format!("{:.2}", amount as f64 / 100.0),
            e.note.clone(),
        ];
        let joined = fields
            .iter()
            .map(|f| csv_escape(f))
            .collect::<Vec<_>>()
            .join(",");
        out.push_str(&joined);
        out.push('\n');
    }
    out
}

/// Quote a CSV field and defuse spreadsheet formula injection (a leading
/// `=`, `+`, `-`, `@`, tab or CR becomes a text prefix).
fn csv_escape(field: &str) -> String {
    let mut s = field.to_owned();
    if s.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        s = format!("'{s}");
    }
    if s.contains(['"', ',', '\n', '\r']) {
        s = format!("\"{}\"", s.replace('"', "\"\""));
    }
    s
}
