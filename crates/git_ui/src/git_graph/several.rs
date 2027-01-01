//! Selecting several commits with shift and with the secondary modifier, and their menu.

use super::GitGraph;
use crate::commit_context_menu::{SelectedCommit, commits_context_menu};
#[cfg(test)]
use git::Oid;
use gpui::{Context, Modifiers, Pixels, Point, ScrollStrategy, Window};

impl GitGraph {
    pub(super) fn is_row_selected(&self, index: usize) -> bool {
        self.selected_entry_idx == Some(index) || self.selected_commits.contains(&index)
    }

    /// The selected commits, newest first.
    #[cfg(test)]
    pub(crate) fn selected_commit_ids(&self) -> Vec<Oid> {
        let indices = if self.selected_commits.is_empty() {
            self.selected_entry_idx.into_iter().collect::<Vec<_>>()
        } else {
            self.selected_commits.iter().copied().collect()
        };
        indices
            .into_iter()
            .filter_map(|index| Some(self.graph_data.commits.get(index)?.data.sha))
            .collect()
    }

    /// Handles a click that adds to the selection. The details stay those of the commit that
    /// was selected first. Returns `false` for a plain click.
    pub(super) fn add_to_selection(
        &mut self,
        index: usize,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(lead) = self.selected_entry_idx else {
            return false;
        };
        let mut selected = self.selected_commits.clone();
        if modifiers.shift {
            selected = self.rows_between(lead, index).into_iter().collect();
        } else if modifiers.secondary(cx) {
            if selected.is_empty() {
                selected.insert(lead);
            }
            if !selected.remove(&index) {
                selected.insert(index);
            }
        } else {
            return false;
        }
        match selected.first().copied() {
            // Taking the first commit out of the selection hands the details to another one.
            Some(first) if !selected.contains(&lead) => {
                self.select_entry(first, ScrollStrategy::Nearest, cx)
            }
            None => self.clear_selection(),
            Some(_) => {}
        }
        if selected.len() < 2 {
            selected.clear();
        }
        self.selected_commits = selected;
        cx.notify();
        true
    }

    /// The commits of the rows from one commit to another, as they are listed.
    fn rows_between(&self, first: usize, second: usize) -> Vec<usize> {
        let row_of = |index: usize| match &self.commit_filter {
            Some(filter) => filter.matching.iter().position(|&commit| commit == index),
            None => Some(index),
        };
        let (Some(first_row), Some(second_row)) = (row_of(first), row_of(second)) else {
            return vec![second];
        };
        (first_row.min(second_row)..=first_row.max(second_row))
            .map(|row| self.display_row_to_commit_idx(row))
            .collect()
    }

    /// A click on the row of a commit, as the mouse makes it.
    #[cfg(test)]
    pub(crate) fn click_commit(
        &mut self,
        commit: Oid,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.commit_ids().iter().position(|&id| id == commit) else {
            panic!("the commit {commit} is not in the Log");
        };
        let event = gpui::ClickEvent::Mouse(gpui::MouseClickEvent {
            down: gpui::MouseDownEvent {
                modifiers,
                click_count: 1,
                ..Default::default()
            },
            up: gpui::MouseUpEvent {
                modifiers,
                click_count: 1,
                ..Default::default()
            },
        });
        self.handle_entry_click(index, &event, ScrollStrategy::Nearest, None, window, cx);
    }

    /// Shows the menu for several commits, if `index` is one of them.
    pub(super) fn deploy_several_menu(
        &mut self,
        position: Point<Pixels>,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.selected_commits.contains(&index) {
            return false;
        }
        let commits = self
            .selected_commits
            .iter()
            .filter_map(|&index| {
                let commit = self.graph_data.commits.get(index)?;
                Some(SelectedCommit {
                    sha: commit.data.sha,
                    is_merge: commit.data.parents.len() > 1,
                })
            })
            .collect();
        let repository = self
            .get_repository(cx)
            .map(|repository| repository.downgrade());
        let menu = commits_context_menu(
            commits,
            self.focus_handle.clone(),
            repository,
            self.workspace.clone(),
            window,
            cx,
        );
        self.set_context_menu(menu, position, Some(index), window, cx);
        true
    }
}
