use super::*;
use crate::domain::ReminderPrefs;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ReminderPrefsDoc {
    user_id: Uuid,
    #[serde(flatten)]
    prefs: ReminderPrefs,
}

impl Entity for ReminderPrefsDoc {
    const DIR: &'static str = "reminder_prefs";

    fn id(&self) -> String {
        self.user_id.to_string()
    }
}

impl Store {
    pub fn get_reminder_prefs(&self, user_id: Uuid) -> Result<ReminderPrefs, StoreError> {
        match self.get_doc::<ReminderPrefsDoc>(&user_id.to_string())? {
            Some(doc) => Ok(doc.prefs),
            None => Ok(ReminderPrefs::default()),
        }
    }

    pub fn put_reminder_prefs(
        &self,
        user_id: Uuid,
        prefs: ReminderPrefs,
    ) -> Result<(), StoreError> {
        let doc = ReminderPrefsDoc { user_id, prefs };
        self.put_doc(&doc)
    }

    pub fn list_reminder_prefs(&self) -> Result<Vec<(Uuid, ReminderPrefs)>, StoreError> {
        Ok(self
            .list_docs::<ReminderPrefsDoc>()?
            .into_iter()
            .map(|doc| (doc.user_id, doc.prefs))
            .collect())
    }

    /// Remove a user's preference document. The caller already holds the
    /// store write lock (user deletion); the file may be absent.
    pub(super) fn delete_reminder_prefs_locked(&self, user_id: Uuid) -> Result<(), StoreError> {
        let path = self.doc_path::<ReminderPrefsDoc>(&user_id.to_string());
        if path.exists() {
            std::fs::remove_file(&path)?;
        }
        Ok(())
    }
}
