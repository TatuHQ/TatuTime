use uuid::Uuid;

use super::invoices::pdf_hint;
use super::io::{read_json, write_bytes_atomic, write_json};
use super::*;
use crate::domain::{Entry, InvoiceStatus, PaymentTerms};
use crate::time::*;

/// #564: every read of an archived invoice PDF goes through the same 8 MiB
/// cap as the public download helper. A bare `fs::read` here could OOM the
/// process on a corrupt/oversized archive while issuing or revising.
fn read_capped_pdf(path: &std::path::Path) -> Result<Vec<u8>, StoreError> {
    use std::io::Read;
    // Read at most MAX + 1 bytes: an oversized/corrupt archive is refused
    // without ever buffering more than the cap, even if the file grows while
    // it is being read. `fs::read` alone would allocate the whole file first.
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(super::MAX_PDF_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > super::MAX_PDF_BYTES {
        return Err(StoreError::Io("archived PDF exceeds the size cap".into()));
    }
    Ok(bytes)
}

// -------------------------------------------- multi-document transactions --
//
// The fs2 write lock is non-reentrant, so handlers must NOT compose
// read-check-write across several public methods: two locked steps can
// interleave with another writer and leave half the pair applied (review
// B4). Each of these takes the lock once and applies the whole unit.

pub struct IssueInvoice<'a> {
    pub id: Uuid,
    pub now: Timestamp,
    pub due: CivilDate,
    pub subject: String,
    pub terms: Option<PaymentTerms>,
    pub pdf: &'a [u8],
}

impl Store {
    /// Issue an invoice atomically: refuse unless the stored invoice is a
    /// draft, then persist the transition **and** the archived PDF in one
    /// transaction (#113) — no issue-vs-pay race window, and the document is
    /// on file exactly when the invoice is. The PDF is written only if absent
    /// (the archive is never overwritten for an issued invoice); the invoice
    /// JSON is the record of authority, so the write fails as a whole if the
    /// archive cannot be persisted (no partial persistence).
    ///
    /// QA-02: a draft that no longer describes the current timesheet is
    /// refused with [`StoreError::DraftOutOfDate`] **inside this transaction**
    /// — an entry edit cannot slip between the check and the persist, and the
    /// refusal writes nothing (no status change, no PDF, no lock).
    pub fn issue_invoice(&self, input: IssueInvoice<'_>) -> Result<Invoice, StoreError> {
        let IssueInvoice {
            id,
            now,
            due,
            subject,
            terms,
            pdf,
        } = input;
        let _guard = self.write_lock()?;
        let Some(mut invoice) = read_json::<Invoice>(&self.doc_path::<Invoice>(&id.to_string()))?
        else {
            return Err(StoreError::NotFound);
        };
        if invoice.status != InvoiceStatus::Draft {
            return Err(StoreError::Conflict(
                "only a draft invoice can be issued".into(),
            ));
        }
        if self.draft_is_stale(&invoice)? {
            return Err(StoreError::DraftOutOfDate);
        }
        let pdf_path = self.invoice_pdf_path(&id.to_string());
        let hint = if pdf_path.exists() {
            // Archive already on file (e.g. a retry after the invoice write
            // failed): the historical bytes stand, so hash what is stored.
            let on_disk = read_capped_pdf(&pdf_path)?;
            pdf_hint(&invoice.number, &on_disk, now)
        } else {
            std::fs::create_dir_all(self.doc_dir::<Invoice>())?;
            write_bytes_atomic(&pdf_path, pdf)?;
            // #255: the file just written *is* `pdf`, so hash the in-memory
            // bytes instead of re-reading up to 8 MB under the write lock.
            pdf_hint(&invoice.number, pdf, now)
        };
        invoice.status = InvoiceStatus::Issued;
        invoice.issued_at = Some(now);
        invoice.due_date = Some(due);
        // Freeze the subject + terms in the SAME transactional write as the
        // status/due date and the archive, so the document can never drift.
        invoice.subject = subject;
        invoice.terms = terms;
        invoice.pdf = Some(hint);
        self.write_doc_locked(&invoice)?;
        Ok(invoice)
    }

    /// QA-02: whether `draft`'s tracked lines still bill exactly what the
    /// timesheet holds. Called with the writer lock already held (so no entry
    /// edit can land between the answer and the persist); every read below is
    /// an unlock-only scan. The policy itself is pure and lives in
    /// [`crate::domain::draft_is_stale`].
    fn draft_is_stale(&self, draft: &Invoice) -> Result<bool, StoreError> {
        // A manual draft tracks no timesheet record, so there is nothing that
        // could have drifted: skip every scan.
        if !draft
            .lines
            .iter()
            .any(|l| l.entry_id.is_some() || l.expense_id.is_some())
        {
            return Ok(false);
        }
        let customer = self
            .get_customer(draft.customer_id)?
            .ok_or(StoreError::NotFound)?;
        let projects = self.list_projects(customer.id)?;
        let users = self.list_users()?;
        let entries = self.list_range(draft.period_from, draft.period_to)?;
        let expenses = self.list_expenses()?;
        let invoices = self.list_invoices()?;
        // #248: the same non-draft exclusion every builder uses, so a draft
        // whose line was billed elsewhere is stale too (never double-billed).
        let (excluded_entries, excluded_expenses) = crate::domain::already_invoiced(&invoices);
        Ok(crate::domain::draft_is_stale(crate::domain::StaleDraft {
            draft,
            customer: &customer,
            projects: &projects,
            users: &users,
            entries: &entries,
            expenses: &expenses,
            excluded_entries: &excluded_entries,
            excluded_expenses: &excluded_expenses,
        }))
    }

    /// Archive an already-rendered PDF for an issued invoice that has no
    /// archive yet (the legacy-invoice path of #113: bytes are stable because
    /// the invoice is snapshot-locked). Never overwrites an existing file;
    /// (re-)writes only the hint, from the bytes actually on file.
    pub fn attach_invoice_pdf(
        &self,
        id: Uuid,
        pdf: &[u8],
        now: Timestamp,
    ) -> Result<Invoice, StoreError> {
        let _guard = self.write_lock()?;
        let Some(mut invoice) = read_json::<Invoice>(&self.doc_path::<Invoice>(&id.to_string()))?
        else {
            return Err(StoreError::NotFound);
        };
        if invoice.status == InvoiceStatus::Draft {
            return Err(StoreError::Conflict("drafts have no PDF archive".into()));
        }
        let path = self.invoice_pdf_path(&id.to_string());
        if invoice.pdf.is_some() && path.exists() {
            // Already archived and hinted: the historical record stands.
            return Ok(invoice);
        }
        if !path.exists() {
            std::fs::create_dir_all(self.doc_dir::<Invoice>())?;
            write_bytes_atomic(&path, pdf)?;
        }
        let archived = read_capped_pdf(&path)?;
        invoice.pdf = Some(pdf_hint(&invoice.number, &archived, now));
        self.write_doc_locked(&invoice)?;
        Ok(invoice)
    }

    /// Create a correction revision and mark the original `superseded_by`, in
    /// one writer lock. The original document and its archived PDF are never
    /// rewritten (only the link field changes); the revision keeps the original
    /// number but gets its own id, and, when it is not a draft, its own archived
    /// PDF. The number index is written revision-last so lookups by number find
    /// the active document.
    pub fn create_invoice_revision(
        &self,
        original_id: Uuid,
        mut revision: Invoice,
        pdf: Option<&[u8]>,
        now: Timestamp,
    ) -> Result<Invoice, StoreError> {
        let _guard = self.write_lock()?;
        let original_path = self.doc_path::<Invoice>(&original_id.to_string());
        let Some(mut original) = read_json::<Invoice>(&original_path)? else {
            return Err(StoreError::NotFound);
        };
        if original.superseded_by.is_some() {
            return Err(StoreError::Conflict(
                "this invoice already has a correction revision".into(),
            ));
        }
        revision.number = original.number.clone();
        revision.created_at = now;
        revision.supersedes = Some(original_id);
        revision.superseded_by = None;
        let revision_path = self.doc_path::<Invoice>(&revision.id.to_string());
        if revision_path.exists() {
            return Err(StoreError::Conflict(
                "a revision id is already taken".into(),
            ));
        }
        self.ensure_capacity::<Invoice>()?;
        std::fs::create_dir_all(self.doc_dir::<Invoice>())?;
        let pdf_path = self.invoice_pdf_path(&revision.id.to_string());
        if let Some(bytes) = pdf {
            std::fs::create_dir_all(self.doc_dir::<Invoice>())?;
            write_bytes_atomic(&pdf_path, bytes)?;
            // #564: the writer lock is held for the whole transaction and
            // `bytes` is exactly what was just written, so hashing it in
            // memory cannot diverge from the archive. Re-reading would only
            // add an allocation.
            revision.pdf = Some(pdf_hint(&revision.number, bytes, now));
        }
        self.write_doc_locked(&revision)?;
        original.superseded_by = Some(revision.id);
        if let Err(error) = self.write_doc_locked(&original) {
            // The original is the record of authority: leave it untouched and
            // remove everything the failed revision wrote.
            let _ = std::fs::remove_file(&revision_path);
            if pdf.is_some() {
                let _ = std::fs::remove_file(&pdf_path);
            }
            // The revision write above bumped the generation; the rollback
            // removed a document too, so drop the snapshot again (#510).
            self.invalidate_lock_snapshot();
            return Err(error);
        }
        self.index_invoice_locked(&original);
        self.index_invoice_locked(&revision);
        Ok(revision)
    }

    /// Mark paid atomically with the issued-state check: records the full
    /// remaining balance (#114 default; keeps the pre-ledger behaviour for
    /// callers that do not pass an amount).
    pub fn pay_invoice(
        &self,
        id: Uuid,
        now: Timestamp,
        reference: String,
    ) -> Result<Invoice, StoreError> {
        // No actual date is known on this path: the ledger stamps `now` (#639).
        self.record_payment(id, None, reference, "manual".into(), now, None)
    }

    /// Record a payment on the invoice ledger (#114), state check + write
    /// under one lock. `amount` defaults to the full balance; rejection is
    /// all-or-nothing (zero, over-balance, closed states) with no partial
    /// persistence. Settling the last cent flips to `Paid`; anything less
    /// parks at `PartlyPaid`.
    ///
    /// `received_at` (#639) is the actual date the money arrived when the
    /// caller has one (a late entry); `None` keeps the historical behaviour
    /// and stamps `now`. It lands on the ledger entry and, when the payment
    /// settles the invoice, on `paid_at` — the days-to-pay/DSO record.
    pub fn record_payment(
        &self,
        id: Uuid,
        amount: Option<u64>,
        reference: String,
        method: String,
        now: Timestamp,
        received_at: Option<Timestamp>,
    ) -> Result<Invoice, StoreError> {
        let _guard = self.write_lock()?;
        self.record_payment_locked(id, amount, reference, method, now, received_at)
    }

    fn record_payment_locked(
        &self,
        id: Uuid,
        amount: Option<u64>,
        reference: String,
        method: String,
        now: Timestamp,
        received_at: Option<Timestamp>,
    ) -> Result<Invoice, StoreError> {
        let path = self.doc_path::<Invoice>(&id.to_string());
        let Some(mut invoice) = read_json::<Invoice>(&path)? else {
            return Err(StoreError::NotFound);
        };
        match invoice.status {
            InvoiceStatus::Issued | InvoiceStatus::PartlyPaid => {}
            InvoiceStatus::Draft => {
                return Err(StoreError::Conflict(
                    "only an issued invoice can be paid".into(),
                ));
            }
            InvoiceStatus::Paid => {
                return Err(StoreError::Conflict("this invoice is already paid".into()));
            }
            InvoiceStatus::WrittenOff => {
                return Err(StoreError::Conflict("this invoice is written off".into()));
            }
        }
        let balance = invoice.balance_minor();
        if balance == 0 {
            return Err(StoreError::Conflict(
                "this invoice has no balance to collect".into(),
            ));
        }
        let amt = amount.unwrap_or(balance);
        if amt == 0 {
            return Err(StoreError::Conflict(
                "payment amount must be positive".into(),
            ));
        }
        if amt > balance {
            return Err(StoreError::Conflict(format!(
                "payment of {amt} exceeds the balance of {balance}"
            )));
        }
        // #639: the ledger records the *actual* payment date when the caller
        // supplies one (a payment entered late must not rewrite history); the
        // `now` stamp stays for every other audit field.
        let received = received_at.unwrap_or(now);
        invoice.payments.push(crate::domain::InvoicePayment {
            id: uuid::Uuid::new_v4(),
            amount_minor: amt,
            received_at: received,
            reference: reference.clone(),
            method,
        });
        // The legacy mirror fields stay truthful for pre-#114 readers.
        invoice.payment_reference = reference;
        if amt == balance {
            invoice.status = InvoiceStatus::Paid;
            invoice.paid_at = Some(received);
        } else {
            invoice.status = InvoiceStatus::PartlyPaid;
        }
        self.write_doc_locked(&invoice)?;
        Ok(invoice)
    }

    /// Forgive the remaining balance (#114): final for the open states;
    /// `paid_minor` and the ledger stay untouched.
    pub fn write_off_invoice(
        &self,
        id: Uuid,
        reason: String,
        now: Timestamp,
    ) -> Result<Invoice, StoreError> {
        let _guard = self.write_lock()?;
        let path = self.doc_path::<Invoice>(&id.to_string());
        let Some(mut invoice) = read_json::<Invoice>(&path)? else {
            return Err(StoreError::NotFound);
        };
        if !invoice.status.is_open() {
            return Err(StoreError::Conflict(
                "only an issued or partly-paid invoice can be written off".into(),
            ));
        }
        if reason.trim().is_empty() {
            return Err(StoreError::Conflict(
                "a write-off reason is required".into(),
            ));
        }
        invoice.status = InvoiceStatus::WrittenOff;
        invoice.write_off_reason = reason.trim().to_string();
        invoice.written_off_at = Some(now);
        self.write_doc_locked(&invoice)?;
        Ok(invoice)
    }

    /// Create the numbered invoice **and** advance the schedule under one
    /// lock (review B2): either both happen or neither, so a failed write
    /// can never double-bill a period or silently skip it. (The
    /// document→index pairing inside `create_invoice_inner` is #612.)
    pub fn create_invoice_and_advance(
        &self,
        invoice: Invoice,
        schedule: &RecurringSchedule,
    ) -> Result<Invoice, StoreError> {
        let _guard = self.write_lock()?;
        // Pre-checks that do not depend on the invoice run before it is
        // persisted, so a failure here leaves nothing to roll back.
        // QA-05: an advancing schedule is normally an existing document, but a
        // missing one would be a *new* collection member — honour the cap.
        self.ensure_capacity_for_new::<RecurringSchedule>(&schedule.id.to_string())?;
        std::fs::create_dir_all(self.root.join("schedules"))?;
        let invoice = self.create_invoice_inner(invoice)?;
        let invoice_id = invoice.id.to_string();
        if let Err(error) = write_json(
            &self.doc_path::<RecurringSchedule>(&schedule.id.to_string()),
            schedule,
        ) {
            // The invoice is already on disk (and the number ledger advanced).
            // Roll the document back so the next tick cannot draft the same
            // period twice; the sequence stays advanced because a number is
            // never reused (review B3). The schedule error is the one the
            // caller must see, but a failed rollback is a data-integrity
            // problem of its own and must be visible in the log.
            if let Err(e) = self.remove_doc_locked::<Invoice>(&invoice_id) {
                tracing::warn!(
                    invoice = %invoice_id,
                    error = %e,
                    "recurring rollback could not remove the draft; it may be drafted again"
                );
            }
            self.unindex_invoice_locked(&invoice_id);
            return Err(error);
        }
        Ok(invoice)
    }

    /// Write an entry in one locked step; when the date moved, the old
    /// day-folder document is removed in the same transaction (review B4:
    /// never an entry living in two folders).
    pub fn save_entry(
        &self,
        existing_date: Option<CivilDate>,
        updated: &Entry,
    ) -> Result<(), StoreError> {
        let _guard = self.write_lock()?;
        self.save_entry_inner(existing_date, updated)
    }

    /// #218: run a handler-side guard (typically the `EntryLock` check)
    /// INSIDE this store's write lock, before anything is written. Without
    /// this shape the check and the write were two separate lock
    /// acquisitions, so an `issue_invoice` landing between them let an edit
    /// through on now-locked entries (round-2 finding R2-5 — the residual
    /// B4-pattern race). `verify` returns the handler's own error type;
    /// store errors fold in through `From`. `write` must use `*_locked`
    /// internals — the process lock is not reentrant.
    pub fn guarded_write<F, G, E>(&self, verify: F, write: G) -> Result<(), E>
    where
        F: FnOnce() -> Result<(), E>,
        G: FnOnce(&Self) -> Result<(), StoreError>,
        E: From<StoreError>,
    {
        let _guard = self.write_lock().map_err(E::from)?;
        verify()?;
        write(self).map_err(E::from)
    }

    /// `save_entry` with the lock check executed in the same transaction.
    pub fn save_entry_guarded<F, E>(
        &self,
        existing_date: Option<CivilDate>,
        updated: &Entry,
        verify_unlocked: F,
    ) -> Result<(), E>
    where
        F: FnOnce() -> Result<(), E>,
        E: From<StoreError>,
    {
        self.guarded_write(verify_unlocked, |s| {
            s.save_entry_inner(existing_date, updated)
        })
    }

    /// `delete_entry` with the lock check executed in the same transaction.
    pub fn delete_entry_guarded<F, E>(&self, entry: &Entry, verify_unlocked: F) -> Result<(), E>
    where
        F: FnOnce() -> Result<(), E>,
        E: From<StoreError>,
    {
        self.guarded_write(verify_unlocked, |s| {
            // #350: a cold entry is an ordinary entry to every caller — the
            // handler has already resolved it through `get_entry`, so the delete
            // may not 404 because the document happens to be in the archive. The
            // existence check and the removal span both trees.
            if !s.entry_exists(entry.date, entry.id) {
                return Err(StoreError::NotFound);
            }
            s.remove_entry_copies_locked(entry.date, entry.id)?;
            s.unindex_entry_locked(entry.date, entry.id)
        })
    }

    /// `delete_expense` with the invoice/claim lock scans executed in the
    /// same transaction (#218).
    pub fn delete_expense_guarded<F, E>(&self, id: Uuid, verify_unlocked: F) -> Result<(), E>
    where
        F: FnOnce() -> Result<(), E>,
        E: From<StoreError>,
    {
        self.guarded_write(verify_unlocked, |s| {
            s.remove_doc_locked::<Expense>(&id.to_string())?;
            s.unindex_expense_locked(&id.to_string())
        })
    }

    /// `put_expense` with the invoice/claim lock check executed in the same
    /// transaction (#18/#218): an expense referenced by an issued invoice or a
    /// submitted/approved claim is frozen against edits exactly as it is against
    /// deletes, and an unverifiable lock state refuses the write (#185).
    pub fn update_expense_guarded<F, E>(
        &self,
        expense: &Expense,
        verify_unlocked: F,
    ) -> Result<(), E>
    where
        F: FnOnce() -> Result<(), E>,
        E: From<StoreError>,
    {
        self.guarded_write(verify_unlocked, |s| {
            let path = s.doc_path::<Expense>(&expense.id.to_string());
            if !path.exists() {
                return Err(StoreError::NotFound);
            }
            std::fs::create_dir_all(s.doc_dir::<Expense>())?;
            write_json(&path, expense)?;
            s.index_expense_locked(expense)
        })
    }

    fn save_entry_inner(
        &self,
        existing_date: Option<CivilDate>,
        updated: &Entry,
    ) -> Result<(), StoreError> {
        std::fs::create_dir_all(self.day_dir(updated.date))?;
        write_json(&self.entry_path(updated.date, updated.id), updated)?;
        // #350: the write is authoritative and leaves one document, hot. The cold
        // copy under the new date goes (rehydration), and so does one left under
        // the old date — moving out of, or between, cold days strands nothing.
        self.rehydrate_entry_locked(updated.date, updated.id)?;
        if let Some(old_date) = existing_date
            && old_date != updated.date
        {
            let old = self.entry_path(old_date, updated.id);
            if old.exists() {
                std::fs::remove_file(old)?;
            }
            self.rehydrate_entry_locked(old_date, updated.id)?;
            self.unindex_entry_locked(old_date, updated.id)?;
        }
        self.index_entry_locked(updated)
    }

    /// Log the timer's entry and clear the timer under one lock: a failure
    /// leaves the timer intact rather than double-logging on retry.
    ///
    /// #214: the timer's existence is verified INSIDE the same lock, before the
    /// entry is written. Two concurrent `POST /api/timer/stop` calls may both
    /// read the unlocked timer, but only the winner sees it under the lock; the
    /// loser finds none and 404s, so the time is never double-logged.
    pub fn finish_timer(&self, user_id: Uuid, entry: &Entry) -> Result<(), StoreError> {
        let _guard = self.write_lock()?;
        let path = self.doc_path::<Timer>(&user_id.to_string());
        if !path.exists() {
            return Err(StoreError::NotFound);
        }
        std::fs::create_dir_all(self.day_dir(entry.date))?;
        write_json(&self.entry_path(entry.date, entry.id), entry)?;
        std::fs::remove_file(&path)?;
        self.index_entry_locked(entry)
    }

    /// First-user (bootstrap) creation: the has-users check and the write
    /// share one lock, closing the double-admin TOCTOU (review A12/B4).
    pub fn put_user_if_none(&self, user: &User) -> Result<(), StoreError> {
        let _guard = self.write_lock()?;
        // The guard is *the same predicate* the public status probe and the
        // bootstrap pre-check use (`Store::has_users`): only a decodable user
        // document counts. A tolerant re-implementation here would let a
        // corrupt file keep the instance unlocked while bootstrap refuses it,
        // or the reverse; `has_users` takes no store lock, so calling it while
        // this guard is held cannot re-enter the non-reentrant write lock.
        // The "no users yet" answer keeps `AlreadyExists` on purpose:
        // `api::auth` matches it to raise the `initialised` code. Folding it
        // into the typed-error cleanup is tracked by #187.
        if self.has_users()? {
            return Err(StoreError::AlreadyExists("initialised".into()));
        }
        self.ensure_capacity::<User>()?;
        write_json(&self.doc_path::<User>(&user.id.to_string()), user)?;
        self.index_user_locked(user)
    }
}

#[cfg(test)]
mod txn_tests {
    use super::*;
    use crate::domain::{Cadence, Currency, InvoiceLine, InvoiceStatus, LineKind, RecurMode};

    // Fixed due date shared by every issue test: assertions on due-date
    // propagation stay stable while each test varies only the transition.
    fn issue_draft(
        store: &Store,
        id: Uuid,
        subject: String,
        pdf: &[u8],
    ) -> Result<Invoice, StoreError> {
        store.issue_invoice(IssueInvoice {
            id,
            now: Timestamp::now(),
            due: CivilDate::new(2026, 10, 21).unwrap(),
            subject,
            terms: None,
            pdf,
        })
    }
    fn invoice() -> Invoice {
        Invoice {
            supersedes: None,
            superseded_by: None,
            imported: None,
            id: Uuid::new_v4(),
            number: "_".into(),
            customer_id: Uuid::new_v4(),
            currency: Currency("EUR".into()),
            period_from: CivilDate::new(2026, 10, 1).unwrap(),
            period_to: CivilDate::new(2026, 10, 7).unwrap(),
            lines: vec![InvoiceLine {
                kind: LineKind::Fixed,
                date: CivilDate::new(2026, 10, 2).unwrap(),
                entry_id: None,
                expense_id: None,
                project_code: None,
                task_code: None,
                hours: None,
                rate_minor: None,
                amount_minor: 100,
                note: String::new(),
                quantity_hundredths: None,
                unit_price_minor: None,
                item_kind: None,
            }],
            total_minor: 100,
            status: InvoiceStatus::Draft,
            created_at: crate::time::utc_timestamp(2026, 10, 1, 0, 0, 0),
            issued_at: None,
            due_date: None,
            paid_at: None,
            payment_reference: String::new(),
            pdf: None,
            payments: vec![],
            write_off_reason: String::new(),
            written_off_at: None,
            tax_hundredths: 0,
            discount_hundredths: 0,
            subject: String::new(),
            terms: None,
            document: Default::default(),
        }
    }

    fn user(email: &str) -> User {
        User {
            id: Uuid::new_v4(),
            name: "U".into(),
            email: email.into(),
            role: crate::auth::Role::Member,
            active: true,
            default_rate_minor: 0,
            cost_rate_minor: 0,
            password_hash: String::new(),
            created_at: crate::time::utc_timestamp(2026, 10, 1, 0, 0, 0),
            session_version: 1,
        }
    }

    #[test]
    fn put_user_if_none_is_atomic_first_user() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("data")).unwrap();
        store.put_user_if_none(&user("a@b.co")).unwrap();
        let err = store.put_user_if_none(&user("c@d.co")).unwrap_err();
        assert!(matches!(err, StoreError::AlreadyExists(_)));
        assert_eq!(store.list_users().unwrap().len(), 1);
    }

    #[test]
    fn issue_then_pay_transitions() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("data")).unwrap();
        let inv = store.create_invoice(invoice()).unwrap();
        // Cannot pay a draft.
        let e = store
            .pay_invoice(inv.id, Timestamp::now(), "ref".into())
            .unwrap_err();
        assert!(matches!(e, StoreError::Conflict(_)));
        issue_draft(&store, inv.id, "INV subject".into(), b"%PDF-1.4 test").unwrap();
        let paid = store
            .pay_invoice(inv.id, Timestamp::now(), "wire:1".into())
            .unwrap();
        assert_eq!(paid.status, InvoiceStatus::Paid);
        assert_eq!(paid.payment_reference, "wire:1");
        // Double issue now conflicts.
        assert!(matches!(
            issue_draft(&store, inv.id, String::new(), b"%PDF-1.4 test"),
            Err(StoreError::Conflict(_))
        ));
    }

    /// #510: the memoized lock snapshot is keyed on the source directories'
    /// stamps *and* a write generation. A revision writes two invoice
    /// documents; on a filesystem whose directory mtime does not move (1 s
    /// granularity), only the generation can tell the cache its answer is
    /// stale. Freeze the stamp back to what the cache saw and the frozen entry
    /// must still be reported frozen — otherwise an issued correction leaves
    /// its lines editable, the #255 bug on the documents that matter most.
    #[test]
    fn a_revision_invalidates_a_snapshot_whose_stamp_is_frozen() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("data")).unwrap();
        let entry_id = Uuid::new_v4();

        let original = store.create_invoice(invoice()).unwrap();
        // Warm the cache: the entry is not on any invoice yet.
        let warm = store.lock_snapshot().unwrap();
        assert!(!warm.invoiced_entries.contains_key(&entry_id));

        let stamp = std::fs::metadata(store.doc_dir::<Invoice>())
            .unwrap()
            .modified()
            .unwrap();

        let mut revision = invoice();
        revision.status = InvoiceStatus::Issued;
        revision.lines[0].entry_id = Some(entry_id);
        store
            .create_invoice_revision(original.id, revision, None, Timestamp::now())
            .unwrap();

        // Force the exact situation a coarse-mtime filesystem produces: the
        // directory stamp the cache holds is still current.
        std::fs::File::open(store.doc_dir::<Invoice>())
            .unwrap()
            .set_modified(stamp)
            .unwrap();

        let after = store.lock_snapshot().unwrap();
        assert!(
            after.invoiced_entries.contains_key(&entry_id),
            "a revision must not leave its lines editable through a stale snapshot"
        );
        assert!(after.invoiced_entries.contains_key(&entry_id));
    }

    #[test]
    fn pdf_archive_is_written_once_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("data")).unwrap();
        // A draft has no archive.
        let inv = store.create_invoice(invoice()).unwrap();
        assert!(store.invoice_pdf_bytes(inv.id).unwrap().is_none());
        issue_draft(&store, inv.id, String::new(), b"%PDF-1.4 first").unwrap();
        assert_eq!(
            store.invoice_pdf_bytes(inv.id).unwrap().unwrap(),
            b"%PDF-1.4 first"
        );
        // A later attach with different bytes must NOT rewrite history.
        let again = store
            .attach_invoice_pdf(inv.id, b"%PDF-1.4 second", Timestamp::now())
            .unwrap();
        assert_eq!(
            store.invoice_pdf_bytes(inv.id).unwrap().unwrap(),
            b"%PDF-1.4 first",
            "the archive is immutable once issued"
        );
        assert_eq!(again.pdf.as_ref().unwrap().bytes, 14);
        // Hint carries a sha256 of the archived bytes.
        assert_eq!(again.pdf.as_ref().unwrap().sha256.len(), 64);
    }

    #[test]
    fn attach_refuses_drafts_and_deletes_with_the_invoice() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("data")).unwrap();
        let inv = store.create_invoice(invoice()).unwrap();
        assert!(matches!(
            store.attach_invoice_pdf(inv.id, b"x", Timestamp::now()),
            Err(StoreError::Conflict(_))
        ));
        issue_draft(&store, inv.id, String::new(), b"%PDF-1.4 doc").unwrap();
        // Drafts-only delete guard lives in the API; the store removes the
        // PDF together with the document (same transaction).
        store.delete_invoice(inv.id).unwrap();
        assert!(store.invoice_pdf_bytes(inv.id).unwrap().is_none());
    }

    #[test]
    fn partial_payments_walk_the_ledger_to_paid() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("data")).unwrap();
        let mut inv = invoice();
        inv.total_minor = 30_000;
        let inv = store.create_invoice(inv).unwrap();
        issue_draft(&store, inv.id, String::new(), b"%PDF x").unwrap();
        let p1 = store
            .record_payment(
                inv.id,
                Some(10_000),
                "a:1".into(),
                "manual".into(),
                Timestamp::now(),
                None,
            )
            .unwrap();
        assert_eq!(p1.status, InvoiceStatus::PartlyPaid);
        assert_eq!(p1.balance_minor(), 20_000);
        // Zero is refused without persisting; over-balance too.
        assert!(
            store
                .record_payment(
                    inv.id,
                    Some(0),
                    "x".into(),
                    "manual".into(),
                    Timestamp::now(),
                    None,
                )
                .is_err()
        );
        assert!(
            store
                .record_payment(
                    inv.id,
                    Some(20_001),
                    "x".into(),
                    "manual".into(),
                    Timestamp::now(),
                    None,
                )
                .is_err()
        );
        assert_eq!(
            store.get_invoice(inv.id).unwrap().unwrap().payments.len(),
            1
        );
        let p2 = store
            .record_payment(
                inv.id,
                None,
                "a:2".into(),
                "bank".into(),
                Timestamp::now(),
                None,
            )
            .unwrap();
        assert_eq!(p2.status, InvoiceStatus::Paid);
        assert_eq!(p2.balance_minor(), 0);
        assert_eq!(p2.payments.len(), 2);
        assert!(p2.paid_at.is_some(), "final settlement stamps paid_at");
    }

    /// #639: an explicitly supplied actual payment date lands on the ledger
    /// entry and — when the payment settles the invoice — on `paid_at`, so
    /// days-to-pay stays truthful for late entries. `None` keeps stamping
    /// `now` (the historical behaviour).
    #[test]
    fn an_actual_payment_date_stamps_the_ledger_and_paid_at() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("data")).unwrap();
        let mut inv = invoice();
        inv.total_minor = 30_000;
        let inv = store.create_invoice(inv).unwrap();
        issue_draft(&store, inv.id, String::new(), b"%PDF x").unwrap();
        let received = utc_timestamp(2026, 1, 15, 0, 0, 0);
        // Partly paid: the ledger keeps the actual date, `paid_at` stays nil.
        let p1 = store
            .record_payment(
                inv.id,
                Some(10_000),
                "a:1".into(),
                "manual".into(),
                Timestamp::now(),
                Some(received),
            )
            .unwrap();
        assert_eq!(p1.status, InvoiceStatus::PartlyPaid);
        assert_eq!(p1.payments[0].received_at.as_second(), received.as_second());
        assert!(
            p1.paid_at.is_none(),
            "a partial payment never stamps paid_at"
        );
        // Full settlement: `paid_at` follows the ledger's actual date.
        let settled = store
            .record_payment(
                inv.id,
                None,
                "a:2".into(),
                "manual".into(),
                Timestamp::now(),
                Some(received),
            )
            .unwrap();
        assert_eq!(settled.status, InvoiceStatus::Paid);
        assert_eq!(settled.paid_at.unwrap().as_second(), received.as_second());
        // Without an actual date the ledger keeps stamping `now`.
        let dir2 = tempfile::tempdir().unwrap();
        let store2 = Store::open(dir2.path().join("data")).unwrap();
        let inv2 = invoice();
        let inv2 = store2.create_invoice(inv2).unwrap();
        issue_draft(&store2, inv2.id, String::new(), b"%PDF x").unwrap();
        let before = Timestamp::now();
        let stamped = store2
            .record_payment(inv2.id, None, "a:1".into(), "manual".into(), before, None)
            .unwrap();
        assert_eq!(
            stamped.payments[0].received_at.as_second(),
            before.as_second()
        );
        assert_eq!(stamped.paid_at.unwrap().as_second(), before.as_second());
    }

    #[test]
    fn archived_pdf_reader_enforces_the_size_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.pdf");
        std::fs::write(&path, vec![0u8; (MAX_PDF_BYTES + 1) as usize]).unwrap();
        let err = read_capped_pdf(&path).unwrap_err();
        assert!(
            matches!(&err, StoreError::Io(message) if message.contains("size cap")),
            "an oversized archive must be refused, got {err:?}"
        );
        std::fs::write(&path, vec![0u8; MAX_PDF_BYTES as usize]).unwrap();
        assert_eq!(
            read_capped_pdf(&path).unwrap().len() as u64,
            MAX_PDF_BYTES,
            "the cap is inclusive"
        );
        std::fs::write(&path, b"%PDF-1.7").unwrap();
        assert_eq!(read_capped_pdf(&path).unwrap(), b"%PDF-1.7");
    }

    #[test]
    fn write_off_is_final_and_keeps_the_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("data")).unwrap();
        let mut inv = invoice();
        inv.total_minor = 5_000;
        let inv = store.create_invoice(inv).unwrap();
        issue_draft(&store, inv.id, String::new(), b"%PDF x").unwrap();
        store
            .record_payment(
                inv.id,
                Some(2_000),
                "a:1".into(),
                "manual".into(),
                Timestamp::now(),
                None,
            )
            .unwrap();
        let wo = store
            .write_off_invoice(inv.id, "forgiven".into(), Timestamp::now())
            .unwrap();
        assert_eq!(wo.status, InvoiceStatus::WrittenOff);
        assert_eq!(wo.write_off_reason, "forgiven");
        assert_eq!(wo.payments.len(), 2 - 1, "ledger untouched by write-off");
        assert_eq!(wo.paid_minor(), 2_000);
        assert_eq!(wo.balance_minor(), 0, "forgiven balance is not outstanding");
        // Final: pay + re-write-off conflict.
        assert!(
            store
                .record_payment(
                    inv.id,
                    Some(100),
                    "x".into(),
                    "manual".into(),
                    Timestamp::now(),
                    None,
                )
                .is_err()
        );
        assert!(
            store
                .write_off_invoice(inv.id, "again".into(), Timestamp::now())
                .is_err()
        );
    }

    /// #611: the recurring path writes the invoice and then the schedule. If
    /// the schedule write fails, the draft must not survive — otherwise the
    /// next tick re-drafts the same period and both can be issued.
    #[test]
    fn a_failed_schedule_write_rolls_back_the_draft() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("data")).unwrap();
        let schedule = RecurringSchedule {
            id: Uuid::new_v4(),
            customer_id: Uuid::new_v4(),
            cadence: Cadence::Monthly,
            mode: RecurMode::Time,
            retainer_amount_minor: 0,
            currency: Currency("EUR".into()),
            active: true,
            last_period_end: None,
            created_at: crate::time::utc_timestamp(2026, 10, 1, 0, 0, 0),
        };
        // A directory at the schedule's document path makes the rename after
        // the invoice has been persisted fail, exercising the rollback.
        std::fs::create_dir_all(store.root().join("schedules")).unwrap();
        std::fs::create_dir(
            store
                .root()
                .join("schedules")
                .join(format!("{}.json", schedule.id)),
        )
        .unwrap();

        let draft = invoice();
        let draft_id = draft.id;
        let err = store
            .create_invoice_and_advance(draft, &schedule)
            .unwrap_err();
        assert!(
            matches!(err, StoreError::Io(_)),
            "unexpected error: {err:?}"
        );
        // Prove the invoice was actually persisted before the rollback: the
        // number ledger advanced. Without this the test would pass even if the
        // failure happened before anything was written.
        assert_eq!(
            read_json::<u64>(&store.root().join("invoices").join(".seq.json")).unwrap(),
            Some(1),
            "the invoice must have been numbered and persisted before the rollback"
        );
        assert!(
            store.get_invoice(draft_id).unwrap().is_none(),
            "the draft document must be removed"
        );
        assert!(
            store.find_invoice_by_number("INV-0001").unwrap().is_none(),
            "the number index entry must be removed"
        );
        let index = store.root().join("invoices").join(".idx.numbers.json");
        let entries: std::collections::HashMap<String, String> =
            serde_json::from_slice(&std::fs::read(&index).unwrap()).unwrap();
        assert!(
            !entries.values().any(|id| id == &draft_id.to_string()),
            "the hint must not point at the rolled-back draft"
        );
        assert!(
            store.list_invoices().unwrap().is_empty(),
            "the draft must be rolled back when the schedule write fails"
        );
    }
}

#[cfg(test)]
mod timer_finish_tests {
    // #214: two concurrent POST /api/timer/stop calls must not both log time.
    use super::*;
    use crate::domain::{Entry, Hours, ProjectCode, Source};
    fn entry(id: Uuid, user: Uuid) -> Entry {
        Entry {
            imported: None,
            id,
            date: CivilDate::new(2026, 10, 2).unwrap(),
            customer_id: Uuid::new_v4(),
            user_id: Some(user),
            project_code: ProjectCode("P1".into()),
            task_code: None,
            hours: Hours(200),
            note: String::new(),
            billable: true,
            source: Source::Timer,
            created_at: crate::time::utc_timestamp(2026, 10, 2, 9, 0, 0),
            updated_at: crate::time::utc_timestamp(2026, 10, 2, 11, 0, 0),
        }
    }

    #[test]
    fn second_finish_timer_under_lock_is_refused_and_logs_one_entry() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("data")).unwrap();
        let user = Uuid::new_v4();
        let timer = Timer {
            user_id: user,
            customer_id: Uuid::new_v4(),
            project_code: ProjectCode("P1".into()),
            task_code: None,
            note: String::new(),
            started_at: crate::time::utc_timestamp(2026, 10, 2, 9, 0, 0),
        };
        store.put_timer(&timer).unwrap();

        // Two racing stops: both read the timer, both attempt to finish.
        let first = store.finish_timer(user, &entry(Uuid::new_v4(), user));
        let second = store.finish_timer(user, &entry(Uuid::new_v4(), user));
        assert!(first.is_ok(), "first stop logs the entry: {first:?}");
        assert!(
            matches!(second, Err(StoreError::NotFound)),
            "loser must be refused, never write a second entry: {second:?}"
        );
        assert_eq!(store.list_all_entries().unwrap().len(), 1);
        assert!(store.get_timer(user).unwrap().is_none());
    }
}
