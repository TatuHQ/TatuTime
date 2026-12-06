use uuid::Uuid;

use super::io::write_json;
use super::*;

impl Store {
    // ----------------------------------------------------------- categories --

    pub fn list_categories(&self) -> Result<Vec<Category>, StoreError> {
        let mut out = self.list_docs::<Category>()?;
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// Seed common expense categories once for a fresh installation. The
    /// marker prevents deleted defaults from reappearing on a later restart.
    pub fn ensure_default_categories(&self) -> Result<(), StoreError> {
        let marker = self.doc_dir::<Category>().join(".defaults-seeded");
        if marker.exists() {
            return Ok(());
        }
        let _guard = self.write_lock()?;
        if marker.exists() {
            return Ok(());
        }

        let existing = self.list_docs::<Category>()?;
        let dir = self.doc_dir::<Category>();
        std::fs::create_dir_all(&dir)?;
        if existing.is_empty() {
            for name in ["Food", "Travel", "Lodging", "Supplies", "Software"] {
                let category = Category {
                    id: Uuid::new_v4(),
                    name: name.to_string(),
                    default_billable: true,
                    active: true,
                };
                write_json(
                    &self.doc_path::<Category>(&category.id.to_string()),
                    &category,
                )?;
            }
        }

        let marker_tmp = dir.join(".defaults-seeded.tmp");
        std::fs::write(&marker_tmp, b"expense-category-defaults-v1\n")?;
        std::fs::rename(marker_tmp, marker)?;
        Ok(())
    }

    pub fn get_category(&self, id: Uuid) -> Result<Option<Category>, StoreError> {
        self.get_doc::<Category>(&id.to_string())
    }

    pub fn put_category(&self, category: &Category) -> Result<(), StoreError> {
        self.put_doc(category)
    }

    /// Create or rename a category with the case-insensitive uniqueness check
    /// inside the writer lock (#570). The previous handler checked first and
    /// wrote second, so two concurrent creates could both pass.
    pub fn put_category_unique(&self, category: &Category) -> Result<(), StoreError> {
        let _guard = self.write_lock()?;
        let key = category.name.trim().to_lowercase();
        if let Some(existing) = self
            .list_docs::<Category>()?
            .into_iter()
            .find(|c| c.id != category.id && c.name.trim().to_lowercase() == key)
        {
            return Err(StoreError::AlreadyExists(format!(
                "a category named '{}' already exists",
                existing.name
            )));
        }
        self.ensure_capacity_for_new::<Category>(&category.id.to_string())?;
        self.write_doc_locked(category)
    }

    pub fn update_category(&self, category: &Category) -> Result<(), StoreError> {
        let _guard = self.write_lock()?;
        let path = self.doc_path::<Category>(&category.id.to_string());
        if !path.exists() {
            return Err(StoreError::NotFound);
        }
        write_json(&path, category)
    }

    /// Rename/update with the uniqueness check inside the same writer lock.
    /// Capacity is not rechecked: this path never creates a document.
    pub fn update_category_unique(&self, category: &Category) -> Result<(), StoreError> {
        let _guard = self.write_lock()?;
        let path = self.doc_path::<Category>(&category.id.to_string());
        if !path.exists() {
            return Err(StoreError::NotFound);
        }
        let key = category.name.trim().to_lowercase();
        if let Some(existing) = self
            .list_docs::<Category>()?
            .into_iter()
            .find(|c| c.id != category.id && c.name.trim().to_lowercase() == key)
        {
            return Err(StoreError::AlreadyExists(format!(
                "a category named '{}' already exists",
                existing.name
            )));
        }
        self.write_doc_locked(category)
    }

    pub fn delete_category(&self, id: Uuid) -> Result<(), StoreError> {
        let _guard = self.write_lock()?;
        if !self.doc_path::<Category>(&id.to_string()).exists() {
            return Err(StoreError::NotFound);
        }
        if self
            .list_expenses()?
            .iter()
            .any(|e| e.category_id == Some(id))
        {
            // A record still referenced by others is a *state conflict*, not an
            // id collision, so `Conflict` is the honest variant at this seam.
            // The full typed-error-family consolidation is deferred to #187.
            return Err(StoreError::Conflict(
                "category still used by expenses".into(),
            ));
        }
        self.remove_doc_locked::<Category>(&id.to_string())
    }

    // ------------------------------------------------------------- expenses --

    pub fn list_expenses(&self) -> Result<Vec<Expense>, StoreError> {
        let mut out = self.walk_docs(&self.doc_dir::<Expense>(), |p| self.read_expense(p))?;
        out.sort_by_key(|e| std::cmp::Reverse((e.date, e.created_at)));
        Ok(out)
    }

    pub fn get_expense(&self, id: Uuid) -> Result<Option<Expense>, StoreError> {
        self.get_doc::<Expense>(&id.to_string())
    }

    /// Lock, ensure the directory, atomic write — and file the row in the
    /// per-user index (#335) under the same lock, so a crash can only strand a
    /// stale index (safe: reads verify it) and never a phantom row.
    pub fn put_expense(&self, expense: &Expense) -> Result<(), StoreError> {
        let _guard = self.write_lock()?;
        let path = self.doc_path::<Expense>(&expense.id.to_string());
        if !path.exists() {
            self.ensure_capacity::<Expense>()?;
        }
        std::fs::create_dir_all(self.doc_dir::<Expense>())?;
        write_json(&path, expense)?;
        self.index_expense_locked(expense)
    }

    pub fn delete_expense(&self, id: Uuid) -> Result<(), StoreError> {
        let _guard = self.write_lock()?;
        self.remove_doc_locked::<Expense>(&id.to_string())?;
        self.unindex_expense_locked(&id.to_string())
    }

    // ---------------------------------------------------------- submissions --

    pub fn list_submissions(&self) -> Result<Vec<Submission>, StoreError> {
        let mut out = self.list_docs::<Submission>()?;
        out.sort_by_key(|s| std::cmp::Reverse(s.week_start));
        Ok(out)
    }

    pub fn get_submission(&self, id: Uuid) -> Result<Option<Submission>, StoreError> {
        self.get_doc::<Submission>(&id.to_string())
    }

    pub fn put_submission(&self, submission: &Submission) -> Result<(), StoreError> {
        self.put_doc(submission)
    }

    // --------------------------------------------------------------- claims --

    pub fn list_claims(&self) -> Result<Vec<ExpenseClaim>, StoreError> {
        let mut out = self.list_docs::<ExpenseClaim>()?;
        out.sort_by_key(|c| std::cmp::Reverse(c.created_at));
        Ok(out)
    }

    pub fn get_claim(&self, id: Uuid) -> Result<Option<ExpenseClaim>, StoreError> {
        self.get_doc::<ExpenseClaim>(&id.to_string())
    }

    pub fn put_claim(&self, claim: &ExpenseClaim) -> Result<(), StoreError> {
        self.put_doc(claim)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn category(name: &str) -> Category {
        Category {
            id: Uuid::new_v4(),
            name: name.into(),
            default_billable: false,
            active: true,
        }
    }

    #[test]
    fn concurrent_same_name_creates_have_exactly_one_winner() {
        use std::sync::{Arc, Barrier};

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("data")).unwrap());
        let barrier = Arc::new(Barrier::new(6));
        let mut handles = Vec::new();
        for _ in 0..6 {
            let store = Arc::clone(&store);
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                store.put_category_unique(&category("Same"))
            }));
        }
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(
            results.iter().filter(|r| r.is_ok()).count(),
            1,
            "exactly one concurrent create may win"
        );
        for result in results.iter().filter(|r| r.is_err()) {
            assert!(
                matches!(result, Err(StoreError::AlreadyExists(_))),
                "losers must be AlreadyExists, got {result:?}"
            );
        }
        assert_eq!(store.list_categories().unwrap().len(), 1);
    }

    #[test]
    fn category_uniqueness_is_checked_inside_the_write() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("data")).unwrap();
        let travel = category("Travel");
        store.put_category_unique(&travel).unwrap();

        let duplicate = category(" travel ");
        assert!(matches!(
            store.put_category_unique(&duplicate),
            Err(StoreError::AlreadyExists(_))
        ));

        let mut renamed = category("Travel");
        renamed.id = travel.id;
        renamed.name = "TRAVEL".into();
        store.update_category_unique(&renamed).unwrap();

        let mut clash = category("Meals");
        store.put_category_unique(&clash).unwrap();
        clash.name = "travel".into();
        assert!(matches!(
            store.update_category_unique(&clash),
            Err(StoreError::AlreadyExists(_))
        ));
    }
}
