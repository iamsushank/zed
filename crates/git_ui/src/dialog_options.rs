//! What the Pull, Merge and Rebase dialogs share: the options behind "Modify options", where they
//! are remembered, and the selection of the repository.

use std::collections::{BTreeSet, HashMap};

use crate::choice_field::{Choice, ChoiceField};
use db::kvp::KeyValueStore;
use git::repository::Branch;
use gpui::{App, Entity, FocusHandle, WeakEntity, Window};
use project::git_store::Repository;
use serde::{Deserialize, Serialize};
use ui::{ContextMenu, PopoverMenu, prelude::*, spec_rems};
use util::ResultExt as _;
use workspace::Workspace;

/// An option as the command line has it, and the options it cannot be combined with.
pub(crate) type OptionSpec = (&'static str, &'static [&'static str]);

#[derive(Clone)]
pub(crate) struct Options {
    specs: &'static [OptionSpec],
    set: BTreeSet<&'static str>,
}

impl Options {
    /// Takes the remembered options that exist and that go together.
    pub fn restore(specs: &'static [OptionSpec], saved: &[String]) -> Self {
        let mut options = Self {
            specs,
            set: BTreeSet::new(),
        };
        for (label, _) in specs {
            if saved.iter().any(|saved| saved == label) && !options.is_blocked(label) {
                options.set.insert(label);
            }
        }
        options
    }

    pub fn has(&self, label: &str) -> bool {
        self.set.contains(label)
    }

    /// Whether an option that is set excludes this one.
    pub fn is_blocked(&self, label: &str) -> bool {
        !self.has(label)
            && self.specs.iter().any(|(other, excluded)| {
                (*other == label && excluded.iter().any(|excluded| self.has(excluded)))
                    || (self.has(other) && excluded.contains(&label))
            })
    }

    pub fn toggle(&mut self, label: &'static str) {
        if !self.set.remove(label) && !self.is_blocked(label) {
            self.set.insert(label);
        }
    }

    /// In the order of the menu.
    pub fn labels(&self) -> Vec<&'static str> {
        self.specs
            .iter()
            .map(|(label, _)| *label)
            .filter(|label| self.has(label))
            .collect()
    }

    pub fn menu<T: 'static>(
        &self,
        dialog: WeakEntity<T>,
        on_toggle: fn(&mut T, &'static str, &mut Window, &mut Context<T>),
    ) -> impl IntoElement {
        let options = self.clone();
        PopoverMenu::new("modify-options")
            .trigger(
                Button::new("modify-options-button", "Modify options")
                    .end_icon(Icon::new(IconName::ChevronDown).size(IconSize::Small)),
            )
            .menu(move |window, cx| {
                let options = options.clone();
                let dialog = dialog.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    for &(label, _) in options.specs {
                        let dialog = dialog.clone();
                        menu = menu.toggleable_entry_disabled_when(
                            label,
                            options.has(label),
                            options.is_blocked(label),
                            IconPosition::Start,
                            None,
                            move |window, cx| {
                                dialog
                                    .update(cx, |dialog, cx| on_toggle(dialog, label, window, cx))
                                    .log_err();
                            },
                        );
                    }
                    menu
                }))
            })
    }

    /// The options that are set, as chips.
    pub fn chips(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let labels = self.labels();
        let colors = cx.theme().colors();
        (!labels.is_empty()).then(|| {
            h_flex()
                .flex_wrap()
                .gap_1()
                .children(labels.into_iter().map(|label| {
                    div()
                        .px(spec_rems(6.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(colors.border)
                        .child(Label::new(label).size(LabelSize::Small).buffer_font(cx))
                }))
        })
    }
}

/// What a dialog remembers for a project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Remembered {
    pub revision: Option<String>,
    pub options: Vec<String>,
}

fn key(dialog: &str, workspace: &Workspace, cx: &App) -> Option<String> {
    let project = workspace.project().read(cx);
    let root = project.visible_worktrees(cx).next()?;
    Some(format!(
        "git-{dialog}-dialog:{}",
        root.read(cx).abs_path().display()
    ))
}

pub(crate) fn remembered(dialog: &str, workspace: &Workspace, cx: &App) -> Remembered {
    let Some(key) = key(dialog, workspace, cx) else {
        return Remembered::default();
    };
    KeyValueStore::global(cx)
        .read_kvp(&key)
        .log_err()
        .flatten()
        .and_then(|stored| serde_json::from_str(&stored).log_err())
        .unwrap_or_default()
}

pub(crate) fn remember(
    dialog: &str,
    value: Remembered,
    workspace: &WeakEntity<Workspace>,
    cx: &mut App,
) {
    let key = workspace
        .read_with(cx, |workspace, cx| key(dialog, workspace, cx))
        .log_err()
        .flatten();
    let (Some(key), Some(value)) = (key, serde_json::to_string(&value).log_err()) else {
        return;
    };
    let store = KeyValueStore::global(cx);
    cx.background_spawn(async move { store.write_kvp(key, value).await })
        .detach_and_log_err(cx);
}

/// The local branches, then those of the remotes, by their full names. Where two of them are
/// shown by one name, each says which it is.
pub(crate) fn branch_choices<'a>(branches: impl Iterator<Item = &'a Branch>) -> Vec<Choice> {
    let mut sorted = branches.collect::<Vec<_>>();
    sorted.sort_by(|first, second| {
        (first.is_remote(), first.name()).cmp(&(second.is_remote(), second.name()))
    });
    let mut counts = HashMap::<&str, usize>::new();
    for branch in &sorted {
        *counts.entry(branch.name()).or_default() += 1;
    }
    sorted
        .iter()
        .map(|branch| {
            let choice = Choice::new(branch.ref_name.clone(), branch.name().to_string());
            if counts.get(branch.name()).is_some_and(|count| *count > 1) {
                choice.detail(if branch.is_remote() {
                    "Remote"
                } else {
                    "Local"
                })
            } else {
                choice
            }
        })
        .collect()
}

/// The choice of the repository, which a project with one repository does not have.
pub(crate) fn repository_choices(repositories: &[Entity<Repository>], cx: &App) -> Vec<Choice> {
    repositories
        .iter()
        .map(|repository| {
            let repository = repository.read(cx);
            Choice::new(
                repository.work_directory_abs_path.display().to_string(),
                repository.display_name(),
            )
        })
        .collect()
}

pub(crate) fn chosen_repository(
    field: &Entity<ChoiceField>,
    repositories: &[Entity<Repository>],
    cx: &App,
) -> Option<Entity<Repository>> {
    let value = field.read(cx).value()?;
    repositories
        .iter()
        .find(|repository| {
            repository
                .read(cx)
                .work_directory_abs_path
                .display()
                .to_string()
                == value.as_ref()
        })
        .cloned()
}

/// Moves the focus to the next or the previous of the fields of a dialog.
pub(crate) fn focus_sibling(
    fields: &[FocusHandle],
    is_backwards: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let count = fields.len();
    if count == 0 {
        return;
    }
    let current = fields
        .iter()
        .position(|field| field.contains_focused(window, cx));
    let next = match current {
        Some(index) if is_backwards => (index + count - 1) % count,
        Some(index) => (index + 1) % count,
        None => 0,
    };
    if let Some(field) = fields.get(next) {
        window.focus(field, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPECS: &[OptionSpec] = &[
        ("--rebase", &["--squash"]),
        ("--squash", &[]),
        ("--no-verify", &[]),
    ];

    #[test]
    fn branches_of_one_name_say_where_they_are() {
        let branches = [
            "refs/remotes/origin/a",
            "refs/heads/origin/a",
            "refs/heads/b",
        ]
        .map(|ref_name| Branch {
            ref_name: ref_name.into(),
            is_head: false,
            upstream: None,
            most_recent_commit: None,
        });
        let shown = branch_choices(branches.iter())
            .into_iter()
            .map(|choice| (choice.value, choice.detail))
            .collect::<Vec<_>>();
        assert_eq!(
            shown,
            [
                ("refs/heads/b".into(), None),
                ("refs/heads/origin/a".into(), Some("Local".into())),
                ("refs/remotes/origin/a".into(), Some("Remote".into())),
            ]
        );
    }

    #[test]
    fn excluded_options_stay_away() {
        let saved = ["--squash", "--rebase", "--no-verify", "--gone"].map(String::from);
        let mut options = Options::restore(SPECS, &saved);
        assert_eq!(options.labels(), ["--rebase", "--no-verify"]);
        assert!(options.is_blocked("--squash"));
        options.toggle("--squash");
        assert!(!options.has("--squash"));
        options.toggle("--rebase");
        options.toggle("--squash");
        assert_eq!(options.labels(), ["--squash", "--no-verify"]);
        assert!(options.is_blocked("--rebase"));
    }
}
