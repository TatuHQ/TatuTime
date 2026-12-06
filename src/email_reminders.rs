//! Overdue-payment reminder job (#35). A daily scheduler job finds issued,
//! unpaid invoices past their due date and emails the customer a reminder,
//! honouring a configurable cadence (days between reminders per invoice). The
//! per-invoice "last reminded" date is persisted under the data dir so a
//! restart does not re-spam. Sending is behind the `EmailSender` port, so tests
//! inject a recorder and nothing is emailed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::domain::Invoice;
use crate::email::{EmailMessage, EmailSender, due_for_reminder, render_reminder_email};
use crate::scheduler::Job;
use crate::store::Store;
use crate::time::*;

pub struct EmailReminderJob {
    store: Arc<Store>,
    sender: Arc<dyn EmailSender>,
    cadence_days: i64,
    state_path: PathBuf,
    /// The `org_name` config fallback captured at boot (#94). The profile name
    /// is read at send time, so a Company-name change applies without a
    /// restart (SET-03).
    fallback_org_name: String,
}

/// The configured display name + Reply-To from the org profile (#146);
/// absent/empty means "built-in / omit" — never a credential.
pub(crate) fn sender_opt(store: &Store) -> (Option<String>, Option<String>) {
    let profile = store
        .read_json_rel::<crate::domain::OrgProfile>("org_profile.json")
        .ok()
        .flatten()
        .unwrap_or_default();
    let field = |v: &str| (!v.trim().is_empty()).then(|| v.trim().to_string());
    (field(&profile.from_name), field(&profile.reply_to))
}

impl EmailReminderJob {
    pub fn new(
        store: Arc<Store>,
        sender: Arc<dyn EmailSender>,
        cadence_days: i64,
        root: &Path,
        fallback_org_name: String,
    ) -> Self {
        Self {
            store,
            sender,
            cadence_days,
            state_path: root.join("email_reminders.json"),
            fallback_org_name,
        }
    }

    /// The issuing identity as it is **now**: the saved org profile wins over
    /// the boot-time `org_name` config fallback, through the same resolver as
    /// the invoice PDF and email paths (`pdf::Org::resolve`, SET-03). Reading
    /// it per run is what makes a Company-name change apply without a restart;
    /// a corrupt profile degrades to the fallback here, exactly as the
    /// lazily-rendered PDF path always did.
    fn resolve_org(&self) -> crate::pdf::Org {
        let profile = self
            .store
            .read_json_rel::<crate::domain::OrgProfile>("org_profile.json")
            .ok()
            .flatten()
            .unwrap_or_default();
        crate::pdf::Org::resolve(&profile, &self.fallback_org_name)
    }

    fn load_state(&self) -> HashMap<String, CivilDate> {
        std::fs::read_to_string(&self.state_path)
            .ok()
            .and_then(|s| serde_json::from_str::<HashMap<String, String>>(&s).ok())
            .map(|m| {
                m.into_iter()
                    .filter_map(|(k, v)| CivilDate::strptime("%Y-%m-%d", &v).ok().map(|d| (k, d)))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn save_state(&self, state: &HashMap<String, CivilDate>) {
        let serial: HashMap<String, String> = state
            .iter()
            .map(|(k, d)| (k.clone(), d.strftime("%Y-%m-%d").to_string()))
            .collect();
        let bytes = match serde_json::to_vec(&serial) {
            Ok(bytes) => bytes,
            Err(err) => {
                tracing::error!(error = %err, "invoice reminders: failed to encode state");
                return;
            }
        };
        if let Err(err) = crate::state_file::write_atomic(&self.state_path, &bytes) {
            tracing::error!(error = %err, "invoice reminders: failed to write state");
        }
    }

    /// Pure selection: overdue invoices due for a reminder, given the map of
    /// last-reminded dates. Exposed for tests.
    pub fn plan(
        invoices: &[Invoice],
        state: &HashMap<String, CivilDate>,
        today: CivilDate,
        cadence_days: i64,
    ) -> Vec<(Invoice, i64)> {
        invoices
            .iter()
            .filter(|inv| !inv.is_superseded())
            .filter_map(|inv| {
                // #114: reminders chase the BALANCE — written-off and fully
                // paid invoices are out, partly paid ones are in. A superseded
                // original is history; its revision is what gets chased.
                if !inv.status.is_open() || inv.balance_minor() == 0 {
                    return None;
                }
                let due = inv.due_date?;
                if due >= today {
                    return None;
                }
                let last = state.get(&inv.id.to_string()).copied();
                if due_for_reminder(last, today, cadence_days) {
                    Some((inv.clone(), (today - due).num_days()))
                } else {
                    None
                }
            })
            .collect()
    }
    /// The archived (or lazily-rendered) PDF for a reminder email. A store
    /// error must not drop the reminder: on failure we send without the
    /// attachment, exactly as the pre-#113 path did.
    fn resolve_pdf(
        &self,
        inv: &Invoice,
        customer: &crate::domain::Customer,
        now: Timestamp,
        org: &crate::pdf::Org,
    ) -> Option<(String, Vec<u8>)> {
        match self.store.invoice_pdf_bytes(inv.id) {
            Ok(Some(bytes)) => Some((
                inv.pdf
                    .as_ref()
                    .map(|h| h.filename.clone())
                    .unwrap_or_else(|| format!("{}.pdf", inv.number)),
                bytes,
            )),
            Ok(None) => {
                // Same content source as the API lazy path (#116): current
                // template + customer notes merged into the doc. The absent
                // singleton resolves to the seeded defaults, matching
                // `api::invoicing::load_template`.
                let template = self
                    .store
                    .read_json_rel::<crate::domain::InvoiceTemplate>("invoice_template.json")
                    .ok()
                    .flatten()
                    .unwrap_or_else(crate::domain::InvoiceTemplate::seeded);
                let vars = crate::template::vars_for(
                    inv,
                    customer,
                    Some(
                        inv.issued_at
                            .unwrap_or(inv.created_at)
                            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
                            .date(),
                    ),
                );
                let content = crate::template::doc_content(inv, &template, customer, &vars);
                // Same identity resolution as the API (#138, SET-03): the org
                // profile wins over the config fallback. The resolved subject
                // rides the document too, so a legacy invoice re-rendered here
                // matches what `/document` and the email report.
                let mut view = inv.clone();
                view.subject = content.subject.clone().unwrap_or_default();
                let mut doc = crate::pdf::doc_for_labeled(&view, customer, org, &template.labels);
                crate::template::apply_doc_content(&mut doc, &content);
                // Subtask C: this path also archives a PDF (for an issued,
                // undelivered invoice), so it carries the same generation-time
                // `Draft` stage as the issue path.
                doc.watermark = Some(crate::domain::InvoiceWatermarkStage::Draft);
                let bytes = crate::pdf::render_invoice_pdf(&doc);
                let filename = match self.store.attach_invoice_pdf(inv.id, &bytes, now) {
                    Ok(updated) => updated
                        .pdf
                        .map(|h| h.filename)
                        .unwrap_or_else(|| format!("{}.pdf", inv.number)),
                    Err(_) => format!("{}.pdf", inv.number),
                };
                Some((filename, bytes))
            }
            Err(e) => {
                tracing::warn!(invoice = %inv.number, error = %e, "reminder pdf read failed");
                None
            }
        }
    }
}

impl Job for EmailReminderJob {
    fn name(&self) -> &str {
        "email-reminders"
    }
    fn interval_secs(&self) -> i64 {
        24 * 3600 // daily
    }
    fn run(&self, now: Timestamp) {
        // #553: customer-facing mail is opt-in. Read the switch per run so the
        // operator can stop reminders without a restart; an unreadable config
        // fails closed (no send).
        let config = match crate::appconfig::AppConfig::load(self.store.root()) {
            Ok(config) => config,
            Err(e) => {
                tracing::error!(error = %e, "invoice reminder config unreadable; not sending");
                return;
            }
        };
        if !config.get_bool("invoice_reminders_enabled", &crate::appconfig::process_env) {
            return;
        }
        let guard = crate::bulk_mail::BulkMailGuard::new(self.store.root());
        let audit = crate::audit::AuditLog::new(self.store.root());
        let today = now.to_zoned_datetime(jiff::tz::TimeZone::UTC).date();
        // Resolve the issuing identity once per run, at send time (SET-03).
        let org = self.resolve_org();
        let invoices = match self.store.list_invoices() {
            Ok(v) => v,
            Err(_) => return,
        };
        let customers = match self.store.list_customers() {
            Ok(v) => v,
            Err(_) => return,
        };
        let mut state = self.load_state();
        for (inv, days_over) in Self::plan(&invoices, &state, today, self.cadence_days) {
            let Some(customer) = customers.iter().find(|c| c.id == inv.customer_id) else {
                continue;
            };
            // #139: prefer the billing contact, fall back to the top-level email.
            let billing_email = customer.billing_email().to_string();
            if billing_email.is_empty() {
                continue;
            }
            // Resolve the PDF to attach (#113): the archived bytes when the
            // invoice has them, else render from the snapshot-locked document
            // and archive on first sight. The reminder must carry the same
            // document the customer was issued, never a freshly derived one.
            let attachment = self.resolve_pdf(&inv, customer, now, &org);
            // Subtask B: a reminder chases an invoice that was ALREADY
            // delivered, so this job deliberately appends no timeline event.
            // `domain::invoice_watermark_stage` derives "sent" from the
            // timeline, so a reminder stamped as `sent`/`email_sent` here would
            // move the derived `sent_at` backwards-to-forwards and invent a
            // second delivery. The reminder's own trace is the per-invoice
            // last-reminded `state` below plus the failure log; this job holds
            // no audit handle, and the timeline is not a substitute for one.
            let amount = crate::api::money_for_email(inv.balance_minor(), &inv.currency.0);
            let due = inv.due_date.map(|d| d.to_string()).unwrap_or_default();
            let payment = customer
                .payment_details
                .as_ref()
                .and_then(|p| p.email_block());
            let text = render_reminder_email(
                &customer.name,
                &inv.number,
                &amount,
                &due,
                days_over,
                &org.name,
                attachment.is_some(),
                payment.as_deref(),
            );
            let msg = EmailMessage {
                to: vec![billing_email.clone()],
                subject: format!("Overdue invoice {}", inv.number),
                text,
                html: None,
                attachments: attachment.into_iter().collect(),
                // Same configured sender identity as the API paths (#146).
                from_name: sender_opt(&self.store).0,
                reply_to: sender_opt(&self.store).1,
            };
            match guard.deliver(&config, self.sender.as_ref(), &msg, "invoice", now) {
                Ok(crate::bulk_mail::BulkOutcome::Sent) => {
                    state.insert(inv.id.to_string(), today);
                    audit.record("invoice_reminder_sent", &billing_email, now);
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(invoice = %inv.number, error = %e, "reminder send failed");
                    audit.record("invoice_reminder_failed", &billing_email, now);
                }
            }
        }
        self.save_state(&state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Currency, Invoice, InvoiceStatus};
    fn issued_due(id: &str, due: CivilDate, status: InvoiceStatus) -> Invoice {
        Invoice {
            supersedes: None,
            superseded_by: None,
            imported: None,
            id: id.parse().unwrap(),
            number: format!("INV-{id}"),
            customer_id: uuid::Uuid::new_v4(),
            currency: Currency("EUR".into()),
            period_from: due,
            period_to: due,
            lines: vec![],
            total_minor: 10000,
            status,
            created_at: jiff::Timestamp::new(1, 0).unwrap(),
            issued_at: None,
            due_date: Some(due),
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

    #[test]
    fn invoice_reminders_are_off_by_default() {
        use crate::email::RecordingEmailSender;

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("data")).unwrap());
        let recorder = Arc::new(RecordingEmailSender::default());
        let job =
            EmailReminderJob::new(store.clone(), recorder.clone(), 7, dir.path(), "Org".into());

        // No config.json: the default is off, so nothing is sent.
        job.run(Timestamp::now());
        assert!(recorder.messages().is_empty());

        // Explicitly enabled, but the store has no invoices: still nothing.
        std::fs::write(
            store.root().join("config.json"),
            r#"{"invoice_reminders_enabled": true}"#,
        )
        .unwrap();
        job.run(Timestamp::now());
        assert!(recorder.messages().is_empty());
    }

    /// SET-03: the reminder body and the attached PDF resolve the organisation
    /// name through the same profile-first rule at send time — a profile name
    /// wins over the config fallback, and clearing it applies without a restart.
    #[test]
    fn reminder_signs_off_with_the_profile_name_resolved_at_send_time() {
        use crate::domain::{Customer, OrgProfile};
        use crate::email::RecordingEmailSender;

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("data")).unwrap());
        std::fs::write(
            store.root().join("config.json"),
            r#"{"invoice_reminders_enabled": true, "bulk_mail_cooldown_hours": 0}"#,
        )
        .unwrap();
        let today = Timestamp::now()
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .date();
        let due = today - (1).days();
        let customer_id = uuid::Uuid::new_v4();
        store
            .put_customer(&Customer {
                id: customer_id,
                name: "TatuTime".into(),
                currency: Currency("EUR".into()),
                default_rate_minor: 6000,
                active: true,
                email: "billing@tatutime.test".into(),
                payment_terms: None,
                invoice_notes: String::new(),
                invoice_subject: String::new(),
                invoice_prefix: Default::default(),
                address: None,
                contacts: vec![],
                tax_hundredths: 0,
                discount_hundredths: 0,
                payment_details: None,
                legal_id: String::new(),
            })
            .unwrap();
        let mut invoice = issued_due(
            "00000000-0000-0000-0000-000000000010",
            due,
            InvoiceStatus::Issued,
        );
        invoice.customer_id = customer_id;
        store.put_invoice(&invoice).unwrap();
        store
            .write_json_rel(
                "org_profile.json",
                &OrgProfile {
                    name: "Profile Ltd".into(),
                    ..Default::default()
                },
            )
            .unwrap();

        let recorder = Arc::new(RecordingEmailSender::default());
        let job = EmailReminderJob::new(
            store.clone(),
            recorder.clone(),
            7,
            dir.path(),
            "Config Corp".into(),
        );
        job.run(Timestamp::now());

        let sent = recorder.messages();
        assert_eq!(sent.len(), 1, "one reminder sent");
        assert!(
            sent[0].text.contains("Profile Ltd"),
            "profile name wins: {}",
            sent[0].text
        );
        assert!(
            !sent[0].text.contains("Config Corp"),
            "config fallback is not used while the profile has a name: {}",
            sent[0].text
        );

        // Clear the profile name; the config fallback applies on the next run
        // without rebuilding the job (and so without a restart).
        store
            .write_json_rel("org_profile.json", &OrgProfile::default())
            .unwrap();
        std::fs::remove_file(dir.path().join("email_reminders.json")).unwrap();
        job.run(Timestamp::now());

        let sent = recorder.messages();
        assert_eq!(sent.len(), 2, "a second reminder was sent");
        assert!(
            sent[1].text.contains("Config Corp"),
            "config fallback applies after the profile name is cleared: {}",
            sent[1].text
        );
        assert!(
            !sent[1].text.contains("Profile Ltd"),
            "the old profile name is gone: {}",
            sent[1].text
        );
    }

    #[test]
    fn plan_selects_only_overdue_and_unreminded() {
        let today = CivilDate::new(2026, 10, 10).unwrap();
        let due = CivilDate::new(2026, 10, 1).unwrap(); // 9 days over
        let not_due = CivilDate::new(2026, 10, 20).unwrap();
        let invoices = vec![
            issued_due(
                "00000000-0000-0000-0000-000000000001",
                due,
                InvoiceStatus::Issued,
            ),
            issued_due(
                "00000000-0000-0000-0000-000000000002",
                not_due,
                InvoiceStatus::Issued,
            ),
            issued_due(
                "00000000-0000-0000-0000-000000000003",
                due,
                InvoiceStatus::Paid,
            ),
        ];
        let mut state = HashMap::new();
        // Invoice 1 reminded 3 days ago -> not due at 7-day cadence.
        state.insert(
            invoices[0].id.to_string(),
            CivilDate::new(2026, 10, 7).unwrap(),
        );
        let plan = EmailReminderJob::plan(&invoices, &state, today, 7);
        assert!(plan.is_empty()); // 1 gated by cadence, 2 not overdue, 3 paid

        // Clear the recent reminder -> invoice 1 becomes due.
        state.remove(&invoices[0].id.to_string());
        let plan = EmailReminderJob::plan(&invoices, &state, today, 7);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].1, 9);
    }
}
