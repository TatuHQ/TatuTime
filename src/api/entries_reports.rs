//! Entries and reports: the CRUD surface for time entries (#51 rules) and
//! the read-side reports built over them.

use super::pagination::{self, Order};
use super::*;

/// Entry list body: serialised exactly once by `Json`, with no intermediate
/// `serde_json::Value` per row (#256).
///
/// `next_cursor` is always a key, with no `skip_serializing_if` (#334): `null`
/// is the answer to "was that all of it?", and dropping the key would leave the
/// caller guessing — the silent cut this endpoint must never be.
#[derive(serde::Serialize)]
struct EntryList<'a> {
    entries: Vec<&'a Entry>,
    next_cursor: Option<String>,
}

/// Entry cross-references: the customer must exist and the project must
/// belong to it. Violations are field errors (422), not 404s, because the
/// payload names them.
fn validate_entry_refs(
    store: &Store,
    draft: &crate::domain::EntryDraft,
) -> Result<Vec<FieldError>, crate::store::StoreError> {
    // #187: a store failure (corrupt customer doc, IO fault, oversized
    // collection) must never answer 422 "customer does not exist" — that would
    // be an infrastructure outage masquerading as client input. Only a provable
    // miss is a field error; a genuine store error propagates.
    let mut errors = Vec::new();
    let Some(customer) = store.get_customer(draft.customer_id)? else {
        // The whole reference tree is unreachable without its customer:
        // report every dangling reference at once (the documented 422 shape).
        errors.push(FieldError::new("customer_id", "customer does not exist"));
        errors.push(FieldError::new(
            "project_code",
            "project does not exist for this customer",
        ));
        if draft.task_code.is_some() {
            errors.push(FieldError::new(
                "task_code",
                "task does not exist for this project",
            ));
        }
        return Ok(errors);
    };
    if store
        .get_project(customer.id, &draft.project_code)?
        .is_none()
    {
        errors.push(FieldError::new(
            "project_code",
            "project does not exist for this customer",
        ));
    }
    // A task, when present, must belong to the entry's project.
    if let Some(task_code) = &draft.task_code
        && store
            .get_task(customer.id, &draft.project_code, task_code)?
            .is_none()
    {
        errors.push(FieldError::new(
            "task_code",
            "task does not exist for this project",
        ));
    }
    Ok(errors)
}

/// Map `validate_entry_refs`' two failure kinds: a store fault is the API
/// error it is; collected field errors are the documented 422.
/// #185 semantics + #218 placement: consulted from INSIDE the write-lock
/// transaction of the guarded store calls, so no issue can race in between
/// checking and writing. Unverifiable lock state fails closed (503).
fn ensure_unlocked(app: &AppState, id: Uuid, action: &str) -> Result<(), ApiError> {
    match app.locks.entry_lock(id) {
        Ok(Some(reason)) => Err(ApiError::conflict(reason.message())),
        Ok(None) => Ok(()),
        Err(e) => {
            tracing::warn!(error = ?e.0, entry = %id, "lock state unavailable; refusing entry {action}");
            Err(ApiError::lock_unavailable())
        }
    }
}

fn ensure_entry_refs(store: &Store, draft: &crate::domain::EntryDraft) -> Result<(), ApiError> {
    let errors = validate_entry_refs(store, draft)?;
    if errors.is_empty() {
        Ok(())
    } else {
        Err(ApiError::validation(errors))
    }
}

/// `GET /entries`: either `?date=` for one day or `?from=&to=` for a range,
/// with `?limit=`/`?cursor=` for the page (#334).
#[derive(Debug, serde::Deserialize)]
pub struct EntryQuery {
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    limit: Option<String>,
    #[serde(default)]
    cursor: Option<String>,
}

pub async fn list_entries(
    State(app): State<AppState>,
    actor: AuthUser,
    Query(q): Query<EntryQuery>,
) -> ApiResult {
    // #334: the page is part of the query, so a malformed `limit`/`cursor` is
    // the caller's error — resolved (and refused) before the scan runs.
    let page = pagination::page_request(q.limit.as_ref(), q.cursor.as_ref())?;
    // #335: an admin sees every user's rows, so the scan is already the answer;
    // a member reads through the per-user side index, which decodes only their
    // own documents. Both yield the same set, and the `visible_to` filter below
    // stays the one authority on visibility for either actor.
    let admin = actor.0.role == crate::auth::Role::Admin;
    let viewer = actor.0.id;
    // #254: the range/day scans read the whole entry tree from disk; run them
    // on the blocking pool so a large scan never stalls an async worker.
    let entries = match (&q.date, &q.from, &q.to) {
        (Some(date), None, None) => {
            let date = parse_date(date)?;
            if admin {
                store_blocking("entry day list", &app.store, move |s| s.list_by_date(date)).await?
            } else {
                store_blocking("entry day list", &app.store, move |s| {
                    s.list_by_date_for_user(date, viewer)
                })
                .await?
            }
        }
        (None, Some(_), Some(_)) => {
            let (from, to) = parse_range(q.from.as_ref(), q.to.as_ref())?;
            if admin {
                store_blocking("entry range list", &app.store, move |s| {
                    s.list_range(from, to)
                })
                .await?
            } else {
                store_blocking("entry range list", &app.store, move |s| {
                    s.list_range_for_user(from, to, viewer)
                })
                .await?
            }
        }
        _ => {
            return Err(ApiError::bad_request(
                "query needs 'date' or 'from' and 'to'",
            ));
        }
    };
    // Private-per-user (#51): a member sees only their own entries — and only
    // afterwards is the page cut, so a page for a member holds `limit` of
    // *their* rows, not whatever survived someone else's filtering.
    let mut items: Vec<&Entry> = entries
        .iter()
        .filter(|e| visible_to(&actor.0, e.user_id))
        .collect();
    // #334: the documented total order — `(date, id)` ascending — applied here
    // rather than relied on from the store, because a keyset cursor is only
    // sound over an order the contract fixes. `id` is unique and immutable, so
    // no two rows compare equal and a write cannot move one across the walk.
    items.sort_by_key(|e| (e.date, e.id));
    let (items, next_cursor) =
        pagination::paginate(items, |e| (e.date, e.id), &page, Order::Ascending);
    Ok(Json(EntryList {
        entries: items,
        next_cursor,
    })
    .into_response())
}

pub async fn create_entry(
    State(app): State<AppState>,
    actor: AuthUser,
    ValidJson(input): ValidJson<EntryInput>,
) -> ApiResult {
    let draft = validate_entry_input(&input).map_err(ApiError::validation)?;
    ensure_entry_refs(&app.store, &draft)?;
    let now = app.clock.now();
    let entry = Entry {
        imported: None,
        id: Uuid::new_v4(),
        date: draft.date,
        customer_id: draft.customer_id,
        user_id: Some(actor.0.id),
        project_code: ProjectCode(draft.project_code),
        task_code: draft.task_code.map(ProjectCode),
        hours: draft.hours,
        note: draft.note,
        billable: draft.billable,
        source: crate::domain::Source::Manual,
        created_at: now,
        updated_at: now,
    };
    let entry_for_store = entry.clone();
    store_blocking("put_entry", &app.store, move |s| {
        s.put_entry(&entry_for_store)
    })
    .await?;
    Ok((StatusCode::CREATED, Json(&entry)).into_response())
}

pub async fn get_entry(
    State(app): State<AppState>,
    actor: AuthUser,
    Path(id): Path<Uuid>,
) -> ApiResult {
    let entry = app
        .store
        .get_entry(id)?
        .filter(|e| visible_to(&actor.0, e.user_id))
        .ok_or_else(|| ApiError::not_found("entry"))?;
    Ok(Json(&entry).into_response())
}

pub async fn update_entry(
    State(app): State<AppState>,
    actor: AuthUser,
    Path(id): Path<Uuid>,
    ValidJson(input): ValidJson<EntryInput>,
) -> ApiResult {
    let existing = app
        .store
        .get_entry(id)?
        .filter(|e| visible_to(&actor.0, e.user_id))
        .ok_or_else(|| ApiError::not_found("entry"))?;
    let draft = validate_entry_input(&input).map_err(ApiError::validation)?;
    ensure_entry_refs(&app.store, &draft)?;
    let updated = Entry {
        imported: existing.imported.clone(),
        id,
        date: draft.date,
        customer_id: draft.customer_id,
        user_id: existing.user_id,
        project_code: ProjectCode(draft.project_code),
        task_code: draft.task_code.map(ProjectCode),
        hours: draft.hours,
        note: draft.note,
        billable: draft.billable,
        source: existing.source,
        created_at: existing.created_at,
        updated_at: app.clock.now(),
    };
    if existing.imported.is_some()
        && (existing.customer_id != updated.customer_id
            || existing.project_code != updated.project_code
            || existing.task_code != updated.task_code)
    {
        return Err(ApiError::conflict(
            "imported billing references cannot be reassigned",
        ));
    }
    // Relocation across day folders is one store transaction (review B4):
    // half-applying it would double-count the entry in every report. #218: the
    // lock check runs INSIDE that transaction, so an issue_invoice landing
    // between check and save cannot let the edit through.
    let store = app.store.clone();
    let updated_for_store = updated.clone();
    blocking("save_entry_guarded", move || {
        store.save_entry_guarded(Some(existing.date), &updated_for_store, || {
            ensure_unlocked(&app, id, "edit")
        })
    })
    .await?;
    Ok(Json(&updated).into_response())
}

pub async fn delete_entry(
    State(app): State<AppState>,
    actor: AuthUser,
    Path(id): Path<Uuid>,
) -> ApiResult {
    let entry = app
        .store
        .get_entry(id)?
        .filter(|e| visible_to(&actor.0, e.user_id))
        .ok_or_else(|| ApiError::not_found("entry"))?;
    // #218: verified inside the delete transaction (see update_entry).
    let store = app.store.clone();
    blocking("delete_entry_guarded", move || {
        store.delete_entry_guarded(&entry, || ensure_unlocked(&app, id, "delete"))
    })
    .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// --------------------------------------------------------------- reports --

/// `GET /reports/summary`: a range plus optional grouping and billable filter.
#[derive(Debug, serde::Deserialize)]
pub struct SummaryQuery {
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    group: Option<String>,
    #[serde(default)]
    billable: Option<String>,
}

pub async fn summary(
    State(app): State<AppState>,
    actor: AuthUser,
    Query(q): Query<SummaryQuery>,
) -> ApiResult {
    let (from, to) = parse_range(q.from.as_ref(), q.to.as_ref())?;
    let group = q.group.as_deref().unwrap_or("customer");
    let kind = match group {
        "customer" => report::Group::Customer,
        "project" => report::Group::Project,
        "person" => report::Group::Person,
        "week" => report::Group::Week,
        other => {
            return Err(ApiError::bad_request(format!(
                "unknown group '{other}' (use customer, project, person or week)"
            )));
        }
    };
    let billable_filter = match q.billable.as_deref() {
        None => None,
        Some("true") => Some(true),
        Some("false") => Some(false),
        Some(other) => {
            return Err(ApiError::bad_request(format!(
                "'billable' must be true or false, got '{other}'"
            )));
        }
    };
    let mut entries = store_blocking("summary entries", &app.store, move |s| {
        s.list_range(from, to)
    })
    .await?;
    // Private-per-user (#51): members report only on their own time.
    entries.retain(|e| visible_to(&actor.0, e.user_id));
    let customers: Vec<Customer> =
        store_blocking("summary customers", &app.store, |s| s.list_customers()).await?;
    let (projects, users) = gather_hierarchy(&app, &customers).await?;
    let rows = report::summarise(
        &entries,
        &customers,
        &projects,
        &users,
        kind,
        billable_filter,
    );
    Ok(Json(rows).into_response())
}

/// Every project and user for a set of customers, loaded once for reports.
/// #189: the task tier was collected here for years after #177 removed the
/// last billing use of it — every report rate now resolves person → project →
/// customer, so the per-project `list_tasks` fan-out was pure cost.
type Hierarchy = (Vec<(Uuid, Project)>, Vec<User>);

async fn gather_hierarchy(app: &AppState, customers: &[Customer]) -> Result<Hierarchy, ApiError> {
    // #254: the per-customer project fan-out is a burst of small disk reads —
    // one blocking-pool job instead of one read per customer on the worker.
    let customers = customers.to_vec();
    store_blocking("report hierarchy", &app.store, move |s| {
        let mut projects: Vec<(Uuid, Project)> = Vec::new();
        for c in &customers {
            for p in s.list_projects(c.id)? {
                projects.push((c.id, p));
            }
        }
        let users = s.list_users()?;
        Ok((projects, users))
    })
    .await
}

/// The task tier label data for the project/customer pairs an entry set touches.
/// Only a task grouping needs it — it is a label source, never a billing input.
async fn gather_tasks(
    app: &AppState,
    entries: &[Entry],
) -> Result<Vec<(Uuid, String, crate::domain::Task)>, ApiError> {
    let needed: std::collections::BTreeSet<(Uuid, String)> = entries
        .iter()
        .map(|e| (e.customer_id, e.project_code.0.clone()))
        .collect();
    let needed: Vec<(Uuid, String)> = needed.into_iter().collect();
    store_blocking("report tasks", &app.store, move |s| {
        let mut tasks = Vec::new();
        for (customer_id, project_code) in needed {
            for task in s.list_tasks(customer_id, &project_code)? {
                tasks.push((customer_id, project_code.clone(), task));
            }
        }
        Ok(tasks)
    })
    .await
}

/// `GET /reports/monthly`: hours per calendar month, grouped by customer,
/// project or task. The read side of the GUI's Reports section; like the
/// summary it is member-tier and scoped to the caller's own entries (#51).
#[derive(Debug, serde::Deserialize)]
pub struct MonthlyQuery {
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    group: Option<String>,
    #[serde(default)]
    billable: Option<String>,
}

pub async fn monthly_report(
    State(app): State<AppState>,
    actor: AuthUser,
    Query(q): Query<MonthlyQuery>,
) -> ApiResult {
    let (from, to) = parse_range(q.from.as_ref(), q.to.as_ref())?;
    let kind = match q.group.as_deref().unwrap_or("customer") {
        "customer" => report::MonthlyGroup::Customer,
        "project" => report::MonthlyGroup::Project,
        "task" => report::MonthlyGroup::Task,
        other => {
            return Err(ApiError::bad_request(format!(
                "unknown group '{other}' (use customer, project or task)"
            )));
        }
    };
    let billable_filter = match q.billable.as_deref() {
        None => None,
        Some("true") => Some(true),
        Some("false") => Some(false),
        Some(other) => {
            return Err(ApiError::bad_request(format!(
                "'billable' must be true or false, got '{other}'"
            )));
        }
    };
    let mut entries = store_blocking("monthly entries", &app.store, move |s| {
        s.list_range(from, to)
    })
    .await?;
    // Private-per-user (#51): members report only on their own time.
    entries.retain(|e| visible_to(&actor.0, e.user_id));
    let customers: Vec<Customer> =
        store_blocking("monthly customers", &app.store, |s| s.list_customers()).await?;
    let (projects, _users) = gather_hierarchy(&app, &customers).await?;
    // The task tier is loaded only for a task grouping: it is label data, not
    // billing input, so a customer/project report must not pay for the fan-out.
    let tasks = if kind == report::MonthlyGroup::Task {
        gather_tasks(&app, &entries).await?
    } else {
        Vec::new()
    };
    let report = report::summarise_months(
        &entries,
        report::MonthlyContext {
            customers: &customers,
            projects: &projects,
            tasks: &tasks,
        },
        kind,
        billable_filter,
        from,
        to,
    );
    Ok(Json(report).into_response())
}

/// `GET /reports/unbilled`: billable time in a range that no non-draft invoice
/// has claimed yet, grouped by customer, project or task, with the amount
/// billable at today's resolved rate. Member-tier and scoped to the caller's
/// own entries (#51), like the other time reports.
#[derive(Debug, serde::Deserialize)]
pub struct UnbilledQuery {
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    group: Option<String>,
}

pub async fn unbilled_report(
    State(app): State<AppState>,
    actor: AuthUser,
    Query(q): Query<UnbilledQuery>,
) -> ApiResult {
    let (from, to) = parse_range(q.from.as_ref(), q.to.as_ref())?;
    let kind = match q.group.as_deref().unwrap_or("customer") {
        "customer" => report::MonthlyGroup::Customer,
        "project" => report::MonthlyGroup::Project,
        "task" => report::MonthlyGroup::Task,
        other => {
            return Err(ApiError::bad_request(format!(
                "unknown group '{other}' (use customer, project or task)"
            )));
        }
    };
    let mut entries = store_blocking("unbilled entries", &app.store, move |s| {
        s.list_range(from, to)
    })
    .await?;
    // Private-per-user (#51): members report only on their own time.
    entries.retain(|e| visible_to(&actor.0, e.user_id));
    let customers: Vec<Customer> =
        store_blocking("unbilled customers", &app.store, |s| s.list_customers()).await?;
    let (projects, users) = gather_hierarchy(&app, &customers).await?;
    let invoices = store_blocking("unbilled invoices", &app.store, |s| s.list_invoices()).await?;
    // The single "already invoiced" predicate (#8/#248): drafts stay billable,
    // every other status (issued, settled, written off) is excluded.
    let (excluded_entries, _excluded_expenses) = crate::domain::already_invoiced(&invoices);
    let tasks = if kind == report::MonthlyGroup::Task {
        gather_tasks(&app, &entries).await?
    } else {
        Vec::new()
    };
    let report = report::summarise_unbilled(
        &entries,
        report::UnbilledContext {
            customers: &customers,
            projects: &projects,
            tasks: &tasks,
            users: &users,
            excluded_entries: &excluded_entries,
        },
        kind,
        from,
        to,
    );
    Ok(Json(report).into_response())
}

/// `GET /reports/export.csv`: a range plus optional customer filter.
#[derive(Debug, serde::Deserialize)]
pub struct ExportQuery {
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    customer_id: Option<String>,
}

pub async fn export_csv(
    State(app): State<AppState>,
    actor: AuthUser,
    Query(q): Query<ExportQuery>,
) -> ApiResult {
    let (from, to) = parse_range(q.from.as_ref(), q.to.as_ref())?;
    let filter = match &q.customer_id {
        Some(s) => Some(
            Uuid::parse_str(s)
                .map_err(|_| ApiError::bad_request("'customer_id' must be a UUID"))?,
        ),
        None => None,
    };
    let mut entries = store_blocking("export entries", &app.store, move |s| {
        s.list_range(from, to)
    })
    .await?;
    entries.retain(|e| visible_to(&actor.0, e.user_id));
    let customers = store_blocking("export customers", &app.store, |s| s.list_customers()).await?;
    let (projects, users) = gather_hierarchy(&app, &customers).await?;
    let csv = report::export_csv(&entries, &customers, &projects, &users, filter);
    Ok((
        [(axum::http::header::CONTENT_TYPE, "text/csv; charset=utf-8")],
        csv,
    )
        .into_response())
}

/// Profitability per customer AND currency: revenue (non-draft invoices) vs
/// cost (billable expenses + labour at each person's cost rate) (#29, #186).
pub async fn profitability(State(app): State<AppState>, Query(q): Query<RangeQuery>) -> ApiResult {
    let (from, to) = q.dates()?;
    let invoices = store_blocking("profit invoices", &app.store, |s| s.list_invoices()).await?;
    let expenses = store_blocking("profit expenses", &app.store, |s| s.list_expenses()).await?;
    let entries = store_blocking("profit entries", &app.store, move |s| {
        s.list_range(from, to)
    })
    .await?;
    let customers = store_blocking("profit customers", &app.store, |s| s.list_customers()).await?;
    let (projects, users) = gather_hierarchy(&app, &customers).await?;
    let result = report::summarise_profit(
        &invoices,
        &expenses,
        &entries,
        report::ProfitContext {
            customers: &customers,
            projects: &projects,
            users: &users,
        },
        from,
        to,
    );
    Ok(Json(result).into_response())
}

/// Project-level profitability (#638): revenue vs cost, margin, billable hours
/// and the realized hourly rate per project (customer + project code) and
/// currency. Admin tier like the other management reports: members keep
/// `/reports/summary`, never margins. Manual invoice lines and expenses that
/// carry no resolvable project code roll into an honest Unassigned row per
/// customer and currency.
pub async fn project_profitability(
    State(app): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> ApiResult {
    let (from, to) = q.dates()?;
    let invoices =
        store_blocking("project profit invoices", &app.store, |s| s.list_invoices()).await?;
    let expenses =
        store_blocking("project profit expenses", &app.store, |s| s.list_expenses()).await?;
    let entries = store_blocking("project profit entries", &app.store, move |s| {
        s.list_range(from, to)
    })
    .await?;
    let customers = store_blocking("project profit customers", &app.store, |s| {
        s.list_customers()
    })
    .await?;
    let (projects, users) = gather_hierarchy(&app, &customers).await?;
    let result = report::project_profit(
        &invoices,
        &expenses,
        &entries,
        report::ProfitContext {
            customers: &customers,
            projects: &projects,
            users: &users,
        },
        from,
        to,
    );
    Ok(Json(result).into_response())
}

/// Budget burn vs budget for budgeted projects (#30).
pub async fn budget_report(State(app): State<AppState>) -> ApiResult {
    let customers = store_blocking("budget customers", &app.store, |s| s.list_customers()).await?;
    // Reuse the shared hierarchy walk (review D3) and the lifetime entry scan:
    // budgets are lifetime totals, so a date-windowed query would undercount.
    let (projects, users) = gather_hierarchy(&app, &customers).await?;
    let entries = store_blocking("budget entries", &app.store, |s| s.list_all_entries()).await?;
    let rows = crate::budgets::burn_report(&projects, &entries, &customers, &users);
    Ok(Json(serde_json::json!({ "rows": rows })).into_response())
}
