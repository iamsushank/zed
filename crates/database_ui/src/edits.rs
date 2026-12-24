//! Changes to the rows of a table that were not submitted yet.

use database::{CellValue, DbRowEdit, ResultColumn};
use std::collections::{BTreeMap, BTreeSet};

type Row = Vec<Option<String>>;
type Cells = BTreeMap<usize, Option<String>>;

/// Rows are counted as the grid shows them: the ones that were read, then the new ones.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingEdits {
    updated: BTreeMap<usize, Cells>,
    deleted: BTreeSet<usize>,
    inserted: Vec<Cells>,
}

impl PendingEdits {
    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }

    /// How many rows are changed.
    pub fn count(&self) -> usize {
        let updated = self.updated.keys().filter(|row| !self.is_deleted(**row));
        updated.count() + self.deleted.len() + self.inserted.len()
    }

    pub fn inserted_count(&self) -> usize {
        self.inserted.len()
    }

    pub fn is_deleted(&self, row: usize) -> bool {
        self.deleted.contains(&row)
    }

    /// The value that a cell was given; the outer `None` when it was not changed.
    pub fn value(&self, row_count: usize, row: usize, column: usize) -> Option<&Option<String>> {
        match row.checked_sub(row_count) {
            Some(new_row) => self.inserted.get(new_row)?.get(&column),
            None => self.updated.get(&row)?.get(&column),
        }
    }

    pub fn set(&mut self, rows: &[Row], row: usize, column: usize, value: Option<String>) {
        if let Some(new_row) = row.checked_sub(rows.len()) {
            if let Some(cells) = self.inserted.get_mut(new_row) {
                cells.insert(column, value);
            }
            return;
        }
        let is_original = rows.get(row).and_then(|cells| cells.get(column)) == Some(&value);
        let cells = self.updated.entry(row).or_default();
        if is_original {
            cells.remove(&column);
        } else {
            cells.insert(column, value);
        }
        if cells.is_empty() {
            self.updated.remove(&row);
        }
    }

    /// Adds a row whose columns have their defaults, and gives its place.
    pub fn insert(&mut self, row_count: usize) -> usize {
        self.inserted.push(Cells::new());
        row_count + self.inserted.len() - 1
    }

    /// Marks rows as deleted, or keeps them after all when all of them were marked. New rows go
    /// away.
    pub fn toggle_deleted(&mut self, row_count: usize, rows: impl Iterator<Item = usize>) {
        let (new_rows, rows): (Vec<_>, Vec<_>) = rows.partition(|row| *row >= row_count);
        for row in new_rows.into_iter().rev() {
            if row - row_count < self.inserted.len() {
                self.inserted.remove(row - row_count);
            }
        }
        if rows.iter().all(|row| self.deleted.contains(row)) {
            for row in rows {
                self.deleted.remove(&row);
            }
        } else {
            self.deleted.extend(rows);
        }
    }

    /// The edits to send, in the order: deletions, changes, new rows. `keys` are the columns
    /// that identify a row.
    pub fn row_edits(
        &self,
        columns: &[ResultColumn],
        keys: &[usize],
        rows: &[Row],
    ) -> Vec<DbRowEdit> {
        let cell = |column: usize, value: &Option<String>| {
            columns.get(column).map(|column| CellValue {
                column: column.name.clone(),
                value: value.clone(),
            })
        };
        let key = |row: usize| -> Option<Vec<CellValue>> {
            let row = rows.get(row)?;
            keys.iter()
                .map(|column| cell(*column, row.get(*column)?))
                .collect()
        };
        let values = |cells: &Cells| -> Vec<CellValue> {
            cells
                .iter()
                .filter_map(|(column, value)| cell(*column, value))
                .collect()
        };
        let deleted = self
            .deleted
            .iter()
            .filter_map(|row| Some(DbRowEdit::Delete { key: key(*row)? }));
        let updated = self
            .updated
            .iter()
            .filter(|(row, _)| !self.is_deleted(**row))
            .filter_map(|(row, cells)| {
                Some(DbRowEdit::Update {
                    key: key(*row)?,
                    values: values(cells),
                })
            });
        let inserted = self.inserted.iter().map(|cells| DbRowEdit::Insert {
            values: values(cells),
        });
        deleted.chain(updated).chain(inserted).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> Option<String> {
        Some(value.to_owned())
    }

    fn cell(column: &str, value: &str) -> CellValue {
        CellValue {
            column: column.into(),
            value: text(value),
        }
    }

    #[test]
    fn edits_name_the_original_key_and_only_what_changed() {
        let columns = ["id", "name"].map(|name| ResultColumn {
            name: name.into(),
            type_name: String::new(),
        });
        let rows = vec![
            vec![text("1"), text("a")],
            vec![text("2"), text("b")],
            vec![text("3"), None],
        ];
        let mut edits = PendingEdits::default();
        edits.set(&rows, 0, 1, text("changed"));
        edits.set(&rows, 0, 1, text("a"));
        assert!(edits.is_empty(), "back to the value it had");

        edits.set(&rows, 0, 0, text("10"));
        edits.set(&rows, 1, 1, None);
        edits.toggle_deleted(rows.len(), [2].into_iter());
        let row = edits.insert(rows.len());
        assert_eq!(row, 3);
        edits.set(&rows, row, 1, text("new"));
        assert_eq!(edits.count(), 4);
        assert_eq!(
            edits.row_edits(&columns, &[0], &rows),
            [
                DbRowEdit::Delete {
                    key: vec![cell("id", "3")]
                },
                DbRowEdit::Update {
                    key: vec![cell("id", "1")],
                    values: vec![cell("id", "10")]
                },
                DbRowEdit::Update {
                    key: vec![cell("id", "2")],
                    values: vec![CellValue {
                        column: "name".into(),
                        value: None
                    }]
                },
                DbRowEdit::Insert {
                    values: vec![cell("name", "new")]
                },
            ]
        );

        edits.toggle_deleted(rows.len(), [2, 3].into_iter());
        assert_eq!(edits.count(), 2, "the row is kept, the new one is gone");
        edits.toggle_deleted(rows.len(), [0].into_iter());
        assert_eq!(edits.count(), 2, "a deleted row is not changed as well");
    }
}
