//! Query history: the statements each data source ran, newest first. One JSON file in the
//! application's data folder for all projects, keyed by project, then by data source.

use crate::{DbDriver, Error, ErrorKind, Result, guard, source::write_file};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

/// Statements kept per data source.
pub const MAX_ENTRIES: usize = 500;
/// Longer statements, such as pasted dumps, are not kept.
const MAX_LENGTH: usize = 64 << 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub text: String,
    /// Milliseconds since the Unix epoch.
    pub time: i64,
}

type Contents = BTreeMap<String, BTreeMap<String, Vec<HistoryEntry>>>;

/// Serialises read-modify-write across the projects sharing the file.
static LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug)]
pub struct HistoryStore {
    path: PathBuf,
    project: String,
}

impl HistoryStore {
    pub fn new(path: PathBuf, project: String) -> Self {
        Self { path, project }
    }

    pub fn list(&self, source: &str) -> Result<Vec<HistoryEntry>> {
        let _guard = LOCK.lock();
        Ok(self
            .read()?
            .remove(&self.project)
            .and_then(|mut project| project.remove(source))
            .unwrap_or_default())
    }

    /// Records `text`, unless it sets a password; running a statement again moves it to the top.
    pub fn add(&self, source: &str, driver: DbDriver, text: &str, time: i64) -> Result<()> {
        let text = text.trim();
        if text.is_empty() || text.len() > MAX_LENGTH || guard::holds_password(text, driver) {
            return Ok(());
        }
        let _guard = LOCK.lock();
        let mut contents = self.read()?;
        let entries = contents
            .entry(self.project.clone())
            .or_default()
            .entry(source.to_owned())
            .or_default();
        entries.retain(|entry| entry.text != text);
        entries.insert(
            0,
            HistoryEntry {
                text: text.to_owned(),
                time,
            },
        );
        entries.truncate(MAX_ENTRIES);
        self.write(&contents)
    }

    pub fn clear(&self, source: &str) -> Result<()> {
        let _guard = LOCK.lock();
        let mut contents = self.read()?;
        if let Some(project) = contents.get_mut(&self.project)
            && project.remove(source).is_some()
        {
            self.write(&contents)?;
        }
        Ok(())
    }

    /// Forgets the statements of `source` in every project, for a source that all projects share.
    pub fn clear_in_all_projects(&self, source: &str) -> Result<()> {
        let _guard = LOCK.lock();
        let mut contents = self.read()?;
        let mut is_changed = false;
        for project in contents.values_mut() {
            is_changed |= project.remove(source).is_some();
        }
        if is_changed {
            self.write(&contents)?;
        }
        Ok(())
    }

    fn read(&self) -> Result<Contents> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| self.error(error)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Contents::new()),
            Err(error) => Err(self.error(error)),
        }
    }

    fn write(&self, contents: &Contents) -> Result<()> {
        write_file(
            &self.path,
            &serde_json::to_vec(contents).map_err(|error| self.error(error))?,
        )
    }

    fn error(&self, error: impl std::fmt::Display) -> Error {
        Error::new(
            ErrorKind::Storage,
            format!("Query history: {}: {error}", self.path.display()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(entries: Result<Vec<HistoryEntry>>) -> Vec<String> {
        entries
            .unwrap()
            .into_iter()
            .map(|entry| entry.text)
            .collect()
    }

    #[test]
    fn keeps_newest_first_without_duplicates_per_project_and_source() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("history.json");
        let first = HistoryStore::new(file.clone(), "/p/a".into());
        let second = HistoryStore::new(file, "/p/b".into());
        let driver = DbDriver::Postgres;
        first.add("s1", driver, "select 1", 1).unwrap();
        first.add("s1", driver, " select 2 ", 2).unwrap();
        first.add("s1", driver, "select 1", 3).unwrap();
        first.add("s2", driver, "select 3", 4).unwrap();
        second.add("s1", driver, "select 4", 5).unwrap();
        assert_eq!(texts(first.list("s1")), ["select 1", "select 2"]);
        assert_eq!(texts(first.list("s2")), ["select 3"]);
        first.clear("s1").unwrap();
        assert!(first.list("s1").unwrap().is_empty());
        assert_eq!(texts(second.list("s1")), ["select 4"]);
        first.add("s1", driver, "select 5", 6).unwrap();
        first.clear_in_all_projects("s1").unwrap();
        assert!(first.list("s1").unwrap().is_empty());
        assert!(second.list("s1").unwrap().is_empty());
        assert_eq!(texts(first.list("s2")), ["select 3"]);
    }

    #[test]
    fn caps_entries_and_leaves_passwords_out() {
        let folder = tempfile::tempdir().unwrap();
        let history = HistoryStore::new(folder.path().join("history.json"), "/p".into());
        for index in 0..MAX_ENTRIES + 5 {
            history
                .add(
                    "s",
                    DbDriver::Mysql,
                    &format!("select {index}"),
                    index as i64,
                )
                .unwrap();
        }
        history
            .add(
                "s",
                DbDriver::Mysql,
                "CREATE USER a IDENTIFIED BY 'hunter2'",
                0,
            )
            .unwrap();
        let list = history.list("s").unwrap();
        assert_eq!(list.len(), MAX_ENTRIES);
        assert_eq!(list[0].text, format!("select {}", MAX_ENTRIES + 4));
        assert!(
            !std::fs::read_to_string(folder.path().join("history.json"))
                .unwrap()
                .contains("hunter2")
        );
    }
}
