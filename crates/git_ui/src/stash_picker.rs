use crate::commit_view::stash_matches_index;
use crate::git_timestamp::format_git_timestamp;
use crate::shelf_tree::{TreeFile, count_of_files, file_label};
use crate::shelf_ui::show_message;
use fuzzy::StringMatchCandidate;

use git::{Oid, repository::CommitFileStatus, stash::StashEntry};
use gpui::{
    Action, AnyElement, App, ClickEvent, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement, IntoElement, Modifiers, ModifiersChangedEvent, MouseDownEvent,
    ParentElement, Pixels, Point, PromptLevel, Render, SharedString, Styled, Subscription, Task,
    TaskExt, WeakEntity, Window, actions, anchored, deferred, rems, uniform_list,
};
use merge_editor::{DiffRequest, SideBySideDiffView};
use picker::{Picker, PickerDelegate};
use project::git_store::{CommitFile, Repository, RepositoryEvent};
use settings::Settings;
use shelf::ChangeKind;
use std::{ops::Range, sync::Arc};
use time::OffsetDateTime;
use time_format;
use ui::{
    ContextMenu, Divider, HighlightedLabel, KeyBinding, ListItem, ListItemSpacing, Tooltip,
    prelude::*,
};
use util::ResultExt;
use workspace::notifications::DetachAndPromptErr;
use workspace::{ModalView, Workspace};

use crate::commit_view::{CommitView, CommitViewOptions};
use crate::stash_picker;

actions!(
    stash_picker,
    [
        /// Drop the selected stash entry.
        DropStashItem,
        /// Show the diff view of the selected stash entry.
        ShowStashItem,
    ]
);

pub fn open(
    workspace: &mut Workspace,
    _: &zed_actions::git::ViewStash,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let repository = workspace.project().read(cx).active_repository(cx);
    let weak_workspace = workspace.weak_handle();
    workspace.toggle_modal(window, cx, |window, cx| {
        StashList::new(repository, weak_workspace, rems(34.), window, cx)
    })
}

pub fn create_embedded(
    repository: Option<Entity<Repository>>,
    workspace: WeakEntity<Workspace>,
    width: Rems,
    show_footer: bool,
    window: &mut Window,
    cx: &mut Context<StashList>,
) -> StashList {
    StashList::new_embedded(repository, workspace, width, show_footer, window, cx)
}

/// The Stash tab of the Git panel. Its rows are only selected by a click, and there is a toolbar
/// for what can be done with the selected stash.
pub(crate) fn create_tab(
    repository: Option<Entity<Repository>>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut Context<StashList>,
) -> StashList {
    let mut stash_list =
        StashList::new_embedded(repository, workspace, rems(20.), false, window, cx);
    let this = cx.weak_entity();
    stash_list.picker.update(cx, |picker, _| {
        picker.delegate.tab = Some(this);
    });
    stash_list
        ._subscriptions
        .push(cx.observe(&stash_list.picker, |this, _, cx| this.load_files(cx)));
    stash_list.files = Some(StashFiles::default());
    stash_list
}

/// The files of the selected stash.
#[derive(Default)]
struct StashFiles {
    stash: Option<Oid>,
    state: StashFilesState,
    selected: Option<usize>,
    load: Option<Task<()>>,
}

#[derive(Default)]
enum StashFilesState {
    #[default]
    Loading,
    Failed(SharedString),
    Loaded {
        files: Vec<(TreeFile, CommitFile)>,
        /// The index of the first file that was untracked.
        untracked_from: usize,
    },
}

impl StashFilesState {
    fn row_count(&self) -> usize {
        match self {
            StashFilesState::Loading | StashFilesState::Failed(_) => 0,
            StashFilesState::Loaded {
                files,
                untracked_from,
            } => files.len() + usize::from(*untracked_from < files.len()),
        }
    }

    /// `None` for the row that is the title of the untracked files.
    fn file_index(&self, row: usize) -> Option<usize> {
        let StashFilesState::Loaded { untracked_from, .. } = self else {
            return None;
        };
        match row.cmp(untracked_from) {
            std::cmp::Ordering::Less => Some(row),
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Greater => Some(row - 1),
        }
    }

    fn file(&self, index: usize) -> Option<&(TreeFile, CommitFile)> {
        match self {
            StashFilesState::Loaded { files, .. } => files.get(index),
            StashFilesState::Loading | StashFilesState::Failed(_) => None,
        }
    }
}

fn stash_file(file: CommitFile) -> (TreeFile, CommitFile) {
    let kind = match file.status() {
        CommitFileStatus::Added => ChangeKind::Added,
        CommitFileStatus::Modified => ChangeKind::Modified,
        CommitFileStatus::Deleted => ChangeKind::Deleted,
    };
    let path = file.path.as_unix_str().to_string().into();
    (TreeFile { path, kind }, file)
}

pub struct StashList {
    /// `None` unless this is the Stash tab.
    files: Option<StashFiles>,
    context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    width: Rems,
    embedded: bool,
    pub picker: Entity<Picker<StashListDelegate>>,
    picker_focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl StashList {
    fn new(
        repository: Option<Entity<Repository>>,
        workspace: WeakEntity<Workspace>,
        width: Rems,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::new_inner(repository, workspace, width, false, window, cx);
        this._subscriptions
            .push(cx.subscribe(&this.picker, |_, _, _, cx| {
                cx.emit(DismissEvent);
            }));
        this
    }

    fn new_inner(
        repository: Option<Entity<Repository>>,
        workspace: WeakEntity<Workspace>,
        width: Rems,
        embedded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut _subscriptions = Vec::new();
        let stash_request = repository
            .clone()
            .map(|repository| repository.read_with(cx, |repo, _| repo.cached_stash()));

        if let Some(repo) = repository.clone() {
            _subscriptions.push(
                cx.subscribe_in(&repo, window, |this, _, event, window, cx| {
                    if matches!(event, RepositoryEvent::StashEntriesChanged) {
                        let stash_entries = this.picker.read_with(cx, |picker, cx| {
                            picker
                                .delegate
                                .repo
                                .clone()
                                .map(|repo| repo.read(cx).cached_stash().entries.to_vec())
                        });
                        this.picker.update(cx, |this, cx| {
                            this.delegate.all_stash_entries = stash_entries;
                            this.refresh(window, cx);
                        });
                    }
                }),
            )
        }

        cx.spawn_in(window, async move |this, cx| {
            let stash_entries = stash_request
                .map(|git_stash| git_stash.entries.to_vec())
                .unwrap_or_default();

            this.update_in(cx, |this, window, cx| {
                this.picker.update(cx, |picker, cx| {
                    picker.delegate.all_stash_entries = Some(stash_entries);
                    picker.refresh(window, cx);
                })
            })?;

            anyhow::Ok(())
        })
        .detach_and_log_err(cx);

        let delegate = StashListDelegate::new(repository, workspace, window, cx);
        let picker = cx.new(|cx| {
            Picker::uniform_list(delegate, window, cx)
                .initial_width(width)
                .show_scrollbar(true)
                .when(embedded, |picker| picker.embedded())
        });
        let picker_focus_handle = picker.focus_handle(cx);
        picker.update(cx, |picker, _| {
            picker.delegate.focus_handle = picker_focus_handle.clone();
            picker.delegate.show_footer = !embedded;
        });

        Self {
            files: None,
            context_menu: None,
            picker,
            picker_focus_handle,
            width,
            embedded,
            _subscriptions,
        }
    }

    fn new_embedded(
        repository: Option<Entity<Repository>>,
        workspace: WeakEntity<Workspace>,
        width: Rems,
        show_footer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::new_inner(repository, workspace, width, true, window, cx);
        this.picker.update(cx, |picker, _| {
            picker.delegate.show_footer = show_footer;
        });
        this._subscriptions
            .push(cx.subscribe(&this.picker, |_, _, _, cx| {
                cx.emit(DismissEvent);
            }));
        this
    }

    pub fn handle_drop_stash(
        &mut self,
        _: &DropStashItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker.update(cx, |picker, cx| {
            picker
                .delegate
                .drop_stash_at(picker.delegate.selected_index(), window, cx);
        });
        cx.notify();
    }

    pub fn handle_show_stash(
        &mut self,
        _: &ShowStashItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker.update(cx, |picker, cx| {
            picker
                .delegate
                .show_stash_at(picker.delegate.selected_index(), window, cx);
        });

        cx.emit(DismissEvent);
    }

    fn selected_entry(&self, cx: &App) -> Option<StashEntry> {
        let delegate = &self.picker.read(cx).delegate;
        let selected = delegate.matches.get(delegate.selected_index)?;
        Some(selected.entry.clone())
    }

    fn unstash_selected(&mut self, is_dropped: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.selected_entry(cx) else {
            return;
        };
        self.picker.update(cx, |picker, cx| {
            if is_dropped {
                picker.delegate.pop_stash(entry.index, window, cx);
            } else {
                picker.delegate.apply_stash(entry.index, window, cx);
            }
        });
    }

    fn load_files(&mut self, cx: &mut Context<Self>) {
        let selected = self.selected_entry(cx).map(|entry| entry.oid);
        let repository = self.picker.read(cx).delegate.repo.clone();
        let Some(files) = &mut self.files else {
            return;
        };
        if files.stash == selected {
            return;
        }
        *files = StashFiles {
            stash: selected,
            ..Default::default()
        };
        cx.notify();
        let (Some(stash), Some(repository)) = (selected, repository) else {
            return;
        };
        let (tracked, untracked) = repository.read_with(cx, |repository, cx| {
            (
                repository.load_commit_diff(stash.to_string(), true, cx),
                // Git keeps the untracked files in a third parent.
                repository.load_commit_diff(format!("{stash}^3"), true, cx),
            )
        });
        let load = cx.spawn(async move |this, cx| {
            let tracked = tracked.await;
            let untracked = untracked.await;
            this.update(cx, |this, cx| {
                let Some(files) = &mut this.files else {
                    return;
                };
                files.state = match tracked {
                    Ok(tracked) => {
                        let mut all = tracked
                            .files
                            .into_iter()
                            .map(stash_file)
                            .collect::<Vec<_>>();
                        let untracked_from = all.len();
                        match untracked {
                            Ok(untracked) => {
                                all.extend(untracked.files.into_iter().map(stash_file))
                            }
                            // Most stashes have no third parent.
                            Err(error) => {
                                log::debug!("no untracked files in stash {stash}: {error:#}")
                            }
                        }
                        StashFilesState::Loaded {
                            files: all,
                            untracked_from,
                        }
                    }
                    Err(error) => StashFilesState::Failed(format!("{error:#}").into()),
                };
                cx.notify();
            })
            .log_err();
        });
        files.load = Some(load);
    }

    /// Opens the selected file, or the first one.
    fn show_file_diff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.selected_entry(cx) else {
            return;
        };
        let Some(files) = &self.files else {
            return;
        };
        let StashFilesState::Loaded { files: all, .. } = &files.state else {
            return;
        };
        let selected = files.selected.unwrap_or_default();
        let mut requests = Vec::new();
        let mut first = None;
        for (index, (tree_file, file)) in all.iter().enumerate() {
            if file.is_binary {
                continue;
            }
            let left = file.old_text.clone().unwrap_or_default();
            let right = file.new_text.clone().unwrap_or_default();
            if index == selected {
                first = Some(requests.len());
            }
            requests.push((tree_file.path.clone(), file.path.clone(), left, right));
        }
        let path = all.get(selected).map(|(file, _)| file.path.clone());
        let workspace = self.picker.read(cx).delegate.workspace.clone();
        workspace
            .update(cx, |workspace, cx| {
                let Some(first) = first else {
                    if let Some(path) = path {
                        show_message(workspace, format!("No diff available for {path}"), cx);
                    }
                    return;
                };
                let requests = requests
                    .into_iter()
                    .map(|(path, repo_path, left, right)| {
                        DiffRequest::from_texts(
                            format!("Stash: {path}"),
                            Some(repo_path),
                            "Before the stash",
                            format!("stash@{{{}}}", entry.index),
                            left,
                            right,
                            cx,
                        )
                    })
                    .collect();
                SideBySideDiffView::open_chain(requests, first, workspace, window, cx);
            })
            .log_err();
    }

    fn deploy_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let entry =
                |menu: ContextMenu,
                 label: &'static str,
                 run: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                    let this = this.clone();
                    menu.entry(label, None, move |window, cx| {
                        this.update(cx, |this, cx| run(this, window, cx)).log_err();
                    })
                };
            let menu = entry(menu, "Apply Stash", |this, window, cx| {
                this.unstash_selected(false, window, cx)
            });
            let menu = entry(menu, "Pop Stash", |this, window, cx| {
                this.unstash_selected(true, window, cx)
            });
            let menu = entry(menu.separator(), "View Stash", |this, window, cx| {
                this.handle_show_stash(&ShowStashItem, window, cx)
            });
            entry(menu.separator(), "Drop Stash…", |this, window, cx| {
                this.handle_drop_stash(&DropStashItem, window, cx)
            })
        });
        window.focus(&menu.focus_handle(cx), cx);
        let subscription = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.context_menu = None;
            cx.notify();
        });
        self.context_menu = Some((menu, position, subscription));
        cx.notify();
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_selection = self.selected_entry(cx).is_some();
        let has_repository = self.picker.read(cx).delegate.repo.is_some();
        let button = |id: &'static str, icon: IconName, tooltip: &'static str, is_enabled: bool| {
            IconButton::new(id, icon)
                .icon_size(IconSize::Small)
                .disabled(!is_enabled)
                .tooltip(Tooltip::text(tooltip))
        };
        h_flex()
            .flex_none()
            .px_2()
            .py_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(
                button(
                    "stash-refresh",
                    IconName::ArrowCircle,
                    "Refresh",
                    has_repository,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(repository) = this.picker.read(cx).delegate.repo.clone() {
                        repository.update(cx, |repository, cx| repository.refresh(cx));
                    }
                })),
            )
            .child(
                button(
                    "stash-changes",
                    IconName::Plus,
                    "Stash Changes…",
                    has_repository,
                )
                .on_click(|_, window, cx| {
                    window.dispatch_action(git::StashAll.boxed_clone(), cx);
                }),
            )
            .child(Divider::vertical())
            .child(
                button("stash-apply", IconName::Check, "Apply Stash", has_selection).on_click(
                    cx.listener(|this, _, window, cx| this.unstash_selected(false, window, cx)),
                ),
            )
            .child(
                button(
                    "stash-pop",
                    IconName::Undo,
                    "Pop Stash (Apply and Drop)",
                    has_selection,
                )
                .on_click(
                    cx.listener(|this, _, window, cx| this.unstash_selected(true, window, cx)),
                ),
            )
            .child(
                button("stash-drop", IconName::Trash, "Drop Stash…", has_selection).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.handle_drop_stash(&DropStashItem, window, cx)
                    }),
                ),
            )
    }

    fn render_files(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let files = self.files.as_ref()?;
        files.stash?;
        let message = |message: SharedString| {
            div()
                .p_2()
                .child(
                    Label::new(message)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element()
        };
        let (title, content) = match &files.state {
            StashFilesState::Loading => ("Files".into(), message("Loading…".into())),
            StashFilesState::Failed(error) => ("Files".into(), message(error.clone())),
            StashFilesState::Loaded { files: all, .. } => (
                count_of_files(all.len()),
                uniform_list(
                    "stash-files",
                    files.state.row_count(),
                    cx.processor(|this, range, _, cx| this.render_file_rows(range, cx)),
                )
                .size_full()
                .into_any_element(),
            ),
        };
        Some(
            v_flex()
                .h(gpui::relative(0.45))
                .flex_none()
                .border_t_1()
                .border_color(cx.theme().colors().border)
                .child(
                    h_flex()
                        .flex_none()
                        .px_2()
                        .py_1()
                        .gap_1()
                        .justify_between()
                        .child(Label::new(title).size(LabelSize::Small).color(Color::Muted))
                        .child(
                            IconButton::new("stash-file-diff", IconName::Diff)
                                .icon_size(IconSize::Small)
                                .disabled(files.state.row_count() == 0)
                                .tooltip(Tooltip::text("Show Diff"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.show_file_diff(window, cx)
                                })),
                        ),
                )
                .child(div().flex_1().min_h_0().child(content))
                .into_any_element(),
        )
    }

    fn render_file_rows(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(files) = &self.files else {
            return Vec::new();
        };
        range
            .map(|row| {
                let base = h_flex().h_6().w_full().px_2().gap_1();
                let Some((index, (file, _))) = files
                    .state
                    .file_index(row)
                    .and_then(|index| Some((index, files.state.file(index)?)))
                else {
                    return base
                        .child(
                            Label::new("Untracked Files")
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                        .into_any_element();
                };
                base.id(("stash-file", index))
                    .debug_selector(move || format!("stash-file-{index}"))
                    .when(files.selected == Some(index), |this| {
                        this.bg(cx.theme().colors().element_selected)
                    })
                    .child(file_label(file, true, cx))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if let Some(files) = &mut this.files {
                            files.selected = Some(index);
                        }
                        if event.click_count() == 2 {
                            this.show_file_diff(window, cx);
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect()
    }

    pub fn handle_modifiers_changed(
        &mut self,
        ev: &ModifiersChangedEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker
            .update(cx, |picker, _| picker.delegate.modifiers = ev.modifiers)
    }
}

impl ModalView for StashList {}
impl EventEmitter<DismissEvent> for StashList {}
impl Focusable for StashList {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.picker_focus_handle.clone()
    }
}

impl Render for StashList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("StashList")
            .map(|this| {
                if self.embedded {
                    this.size_full()
                } else {
                    this.w(self.width)
                }
            })
            .on_modifiers_changed(cx.listener(Self::handle_modifiers_changed))
            .on_action(cx.listener(Self::handle_drop_stash))
            .on_action(cx.listener(Self::handle_show_stash))
            .map(|this| {
                if self.files.is_none() {
                    return this.child(self.picker.clone());
                }
                this.child(self.render_toolbar(cx))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_hidden()
                            .child(self.picker.clone()),
                    )
                    .children(self.render_files(cx))
            })
            .children(self.context_menu.as_ref().map(|(menu, position, _)| {
                deferred(anchored().position(*position).child(menu.clone())).with_priority(1)
            }))
    }
}

#[derive(Debug, Clone)]
struct StashEntryMatch {
    entry: StashEntry,
    positions: Vec<usize>,
}

pub struct StashListDelegate {
    matches: Vec<StashEntryMatch>,
    all_stash_entries: Option<Vec<StashEntry>>,
    repo: Option<Entity<Repository>>,
    workspace: WeakEntity<Workspace>,
    selected_index: usize,
    last_query: String,
    modifiers: Modifiers,
    focus_handle: FocusHandle,
    show_footer: bool,
    tab: Option<WeakEntity<StashList>>,
}

impl StashListDelegate {
    fn new(
        repo: Option<Entity<Repository>>,
        workspace: WeakEntity<Workspace>,
        _window: &mut Window,
        cx: &mut Context<StashList>,
    ) -> Self {
        Self {
            matches: vec![],
            repo,
            workspace,
            all_stash_entries: None,
            selected_index: 0,
            last_query: Default::default(),
            modifiers: Default::default(),
            focus_handle: cx.focus_handle(),
            show_footer: false,
            tab: None,
        }
    }

    fn format_message(ix: usize, message: &String) -> String {
        format!("#{}: {}", ix, message)
    }

    fn drop_stash_at(&self, ix: usize, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(entry_match) = self.matches.get(ix) else {
            return;
        };
        let StashEntry {
            index: stash_index,
            oid,
            message,
            ..
        } = entry_match.entry.clone();
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Drop stash@{{{stash_index}}} “{message}”?"),
            Some("This cannot be undone."),
            &["Drop", "Cancel"],
            cx,
        );

        cx.spawn(async move |_, cx| {
            if answer.await != Ok(0) {
                return Ok(());
            }
            let drop = repo.update(cx, |repo, cx| {
                // Another stash can have moved to this index while the question was shown.
                stash_matches_index(&oid.to_string(), stash_index, repo)
                    .then(|| repo.stash_drop(Some(stash_index), cx))
            });
            drop.ok_or_else(|| anyhow::anyhow!("The list of stashes has changed"))?
                .await??;
            Ok(())
        })
        .detach_and_prompt_err("Failed to drop stash", window, cx, |e, _, _| {
            Some(e.to_string())
        });
    }

    fn show_stash_at(&self, ix: usize, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(entry_match) = self.matches.get(ix) else {
            return;
        };
        let stash_sha = entry_match.entry.oid.to_string();
        let stash_index = entry_match.entry.index;
        let Some(repo) = self.repo.clone() else {
            return;
        };
        CommitView::open(
            stash_sha,
            repo.downgrade(),
            self.workspace.clone(),
            CommitViewOptions {
                stash: Some(stash_index),
                ..Default::default()
            },
            window,
            cx,
        );
    }

    fn pop_stash(&self, stash_index: usize, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };

        cx.spawn(async move |_, cx| {
            repo.update(cx, |repo, cx| repo.stash_pop(Some(stash_index), cx))
                .await?;
            Ok(())
        })
        .detach_and_prompt_err("Failed to pop stash", window, cx, |e, _, _| {
            Some(e.to_string())
        });
        cx.emit(DismissEvent);
    }

    fn apply_stash(&self, stash_index: usize, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };

        cx.spawn(async move |_, cx| {
            repo.update(cx, |repo, cx| repo.stash_apply(Some(stash_index), cx))
                .await?;
            Ok(())
        })
        .detach_and_prompt_err("Failed to apply stash", window, cx, |e, _, _| {
            Some(e.to_string())
        });
        cx.emit(DismissEvent);
    }
}

impl PickerDelegate for StashListDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "stash picker"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        "Select a stash…".into()
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        ix: usize,
        _window: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = ix;
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let Some(all_stash_entries) = self.all_stash_entries.clone() else {
            return Task::ready(());
        };

        cx.spawn_in(window, async move |picker, cx| {
            let matches: Vec<StashEntryMatch> = if query.is_empty() {
                all_stash_entries
                    .into_iter()
                    .map(|entry| StashEntryMatch {
                        entry,
                        positions: Vec::new(),
                    })
                    .collect()
            } else {
                let candidates = all_stash_entries
                    .iter()
                    .enumerate()
                    .map(|(ix, entry)| {
                        StringMatchCandidate::new(
                            ix,
                            &Self::format_message(entry.index, &entry.message),
                        )
                    })
                    .collect::<Vec<StringMatchCandidate>>();
                fuzzy::match_strings(
                    Arc::new(candidates),
                    &query,
                    false,
                    true,
                    10000,
                    Default::default(),
                    cx.background_executor().clone(),
                )
                .await
                .into_iter()
                .map(|candidate| {
                    let entry = all_stash_entries[candidate.candidate_id].clone();
                    StashEntryMatch {
                        entry,
                        positions: candidate.positions,
                    }
                })
                .collect()
            };

            picker
                .update(cx, |picker, _| {
                    let delegate = &mut picker.delegate;
                    delegate.matches = matches;
                    if delegate.matches.is_empty() {
                        delegate.selected_index = 0;
                    } else {
                        delegate.selected_index =
                            core::cmp::min(delegate.selected_index, delegate.matches.len() - 1);
                    }
                    delegate.last_query = query;
                })
                .log_err();
        })
    }

    fn confirm(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(entry_match) = self.matches.get(self.selected_index()) else {
            return;
        };
        // A click also ends up here, and must not change the files of the project.
        if self.tab.is_some() {
            cx.notify();
            return;
        }
        let stash_index = entry_match.entry.index;
        if secondary {
            self.pop_stash(stash_index, window, cx);
        } else {
            self.apply_stash(stash_index, window, cx);
        }
    }

    fn dismissed(&mut self, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        cx.emit(DismissEvent);
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let entry_match = self.matches.get(ix)?;
        let is_tab = self.tab.is_some();
        let timestamp = OffsetDateTime::from_unix_timestamp(entry_match.entry.timestamp)
            .unwrap_or_else(|_| OffsetDateTime::now_utc());

        let stash_message =
            Self::format_message(entry_match.entry.index, &entry_match.entry.message);
        let positions = entry_match.positions.clone();
        let stash_label = HighlightedLabel::new(stash_message, positions)
            .truncate()
            .into_any_element();

        let branch_name = entry_match.entry.branch.clone().unwrap_or_default();
        let branch_info = h_flex()
            .gap_1p5()
            .w_full()
            .child(
                Label::new(branch_name)
                    .truncate()
                    .color(Color::Muted)
                    .size(LabelSize::Small),
            )
            .child(
                Label::new("•")
                    .alpha(0.5)
                    .color(Color::Muted)
                    .size(LabelSize::Small),
            )
            .child(
                Label::new(crate::git_timestamp::format_git_date(
                    timestamp,
                    project::project_settings::ProjectSettings::get_global(cx)
                        .git
                        .stash_picker
                        .date_style,
                    cx,
                ))
                .color(Color::Muted)
                .size(LabelSize::Small),
            );

        let view_button = {
            let focus_handle = self.focus_handle.clone();
            IconButton::new(("view-stash", ix), IconName::Eye)
                .icon_size(IconSize::Small)
                .tooltip(move |_, cx| {
                    Tooltip::for_action_in("View Stash", &ShowStashItem, &focus_handle, cx)
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.delegate.show_stash_at(ix, window, cx);
                }))
        };

        let pop_button = {
            let focus_handle = self.focus_handle.clone();
            IconButton::new(("pop-stash", ix), IconName::Undo)
                .icon_size(IconSize::Small)
                .tooltip(move |_, cx| {
                    if is_tab {
                        return Tooltip::simple("Pop Stash (Apply and Drop)", cx);
                    }
                    Tooltip::for_action_in("Pop Stash", &menu::SecondaryConfirm, &focus_handle, cx)
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(entry_match) = this.delegate.matches.get(ix) {
                        let stash_index = entry_match.entry.index;
                        this.delegate.pop_stash(stash_index, window, cx);
                    }
                }))
        };

        let apply_button = {
            let focus_handle = self.focus_handle.clone();
            IconButton::new(("apply-stash", ix), IconName::Check)
                .icon_size(IconSize::Small)
                .tooltip(move |_, cx| {
                    if is_tab {
                        return Tooltip::simple("Apply Stash", cx);
                    }
                    Tooltip::for_action_in("Apply Stash", &menu::Confirm, &focus_handle, cx)
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(entry_match) = this.delegate.matches.get(ix) {
                        let stash_index = entry_match.entry.index;
                        this.delegate.apply_stash(stash_index, window, cx);
                    }
                }))
        };

        let drop_button = {
            let focus_handle = self.focus_handle.clone();
            IconButton::new(("drop-stash", ix), IconName::Trash)
                .icon_size(IconSize::Small)
                .tooltip(move |_, cx| {
                    Tooltip::for_action_in("Drop Stash", &DropStashItem, &focus_handle, cx)
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.delegate.drop_stash_at(ix, window, cx);
                }))
        };

        Some(
            ListItem::new(format!("stash-{ix}"))
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(
                    h_flex()
                        .debug_selector(move || format!("stash-row-{ix}"))
                        .min_w_0()
                        .w_full()
                        .gap_2p5()
                        .child(
                            Icon::new(IconName::BoxOpen)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                        .child(
                            v_flex()
                                .id(format!("stash-tooltip-{ix}"))
                                .min_w_0()
                                .w_full()
                                .child(stash_label)
                                .child(branch_info)
                                .tooltip({
                                    let stash_message = Self::format_message(
                                        entry_match.entry.index,
                                        &entry_match.entry.message,
                                    );
                                    Tooltip::element(move |_, cx| {
                                        v_flex()
                                            .child(Label::new(stash_message.clone()))
                                            .child(
                                                Label::new(format_git_timestamp(
                                                    timestamp,
                                                    time_format::TimestampFormat::EnhancedAbsolute,
                                                    cx,
                                                ))
                                                .size(LabelSize::Small)
                                                .color(Color::Muted),
                                            )
                                            .into_any_element()
                                    })
                                }),
                        ),
                )
                .end_slot(
                    h_flex()
                        .gap_0p5()
                        .child(view_button)
                        .child(apply_button)
                        .child(pop_button)
                        .child(drop_button),
                )
                .show_end_slot_on_hover()
                .when_some(self.tab.clone(), |this, tab| {
                    this.on_secondary_mouse_down(cx.listener(
                        move |picker, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            picker.set_selected_index(ix, None, false, window, cx);
                            let tab = tab.clone();
                            let position = event.position;
                            window.defer(cx, move |window, cx| {
                                tab.update(cx, |tab, cx| {
                                    tab.deploy_context_menu(position, window, cx)
                                })
                                .log_err();
                            });
                        },
                    ))
                }),
        )
    }

    fn no_matches_text(&self, _window: &mut Window, _cx: &mut App) -> Option<SharedString> {
        Some("No stashes".into())
    }

    fn render_footer(&self, _: &mut Window, cx: &mut Context<Picker<Self>>) -> Option<AnyElement> {
        if !self.show_footer || self.matches.is_empty() {
            return None;
        }

        let focus_handle = self.focus_handle.clone();

        Some(
            h_flex()
                .w_full()
                .p_1p5()
                .gap_0p5()
                .justify_end()
                .flex_wrap()
                .border_t_1()
                .border_color(cx.theme().colors().border_variant)
                .child(
                    Button::new("drop-stash", "Drop")
                        .key_binding(
                            KeyBinding::for_action_in(
                                &stash_picker::DropStashItem,
                                &focus_handle,
                                cx,
                            )
                            .map(|kb| kb.size(rems_from_px(12_f32))),
                        )
                        .on_click(|_, window, cx| {
                            window.dispatch_action(stash_picker::DropStashItem.boxed_clone(), cx)
                        }),
                )
                .child(
                    Button::new("view-stash", "View")
                        .key_binding(
                            KeyBinding::for_action_in(
                                &stash_picker::ShowStashItem,
                                &focus_handle,
                                cx,
                            )
                            .map(|kb| kb.size(rems_from_px(12_f32))),
                        )
                        .on_click(cx.listener(move |picker, _, window, cx| {
                            cx.stop_propagation();
                            let selected_ix = picker.delegate.selected_index();
                            picker.delegate.show_stash_at(selected_ix, window, cx);
                        })),
                )
                .child(
                    Button::new("pop-stash", "Pop")
                        .key_binding(
                            KeyBinding::for_action_in(&menu::SecondaryConfirm, &focus_handle, cx)
                                .map(|kb| kb.size(rems_from_px(12_f32))),
                        )
                        .on_click(|_, window, cx| {
                            window.dispatch_action(menu::SecondaryConfirm.boxed_clone(), cx)
                        }),
                )
                .child(
                    Button::new("apply-stash", "Apply")
                        .key_binding(
                            KeyBinding::for_action_in(&menu::Confirm, &focus_handle, cx)
                                .map(|kb| kb.size(rems_from_px(12_f32))),
                        )
                        .on_click(|_, window, cx| {
                            window.dispatch_action(menu::Confirm.boxed_clone(), cx)
                        }),
                )
                .into_any(),
        )
    }
}

#[cfg(test)]
impl StashList {
    pub(crate) fn file_paths(&self) -> Vec<String> {
        match self.files.as_ref().map(|files| &files.state) {
            Some(StashFilesState::Loaded { files, .. }) => files
                .iter()
                .map(|(file, _)| file.path.to_string())
                .collect(),
            _ => Vec::new(),
        }
    }

    pub(crate) fn has_context_menu(&self) -> bool {
        self.context_menu.is_some()
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;
    use git::{Oid, stash::StashEntry};
    use gpui::{TestAppContext, VisualTestContext, rems};
    use picker::PickerDelegate;
    use project::{FakeFs, Project};
    use settings::SettingsStore;
    use workspace::MultiWorkspace;

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);

            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        })
    }

    /// Convenience function for creating `StashEntry` instances during tests.
    /// Feel free to update in case you need to provide extra fields.
    fn stash_entry(index: usize, message: &str, branch: Option<&str>) -> StashEntry {
        let oid = Oid::from_str(&format!("{:0>40x}", index)).unwrap();

        StashEntry {
            index,
            oid,
            message: message.to_string(),
            branch: branch.map(Into::into),
            timestamp: 1000 - index as i64,
        }
    }

    #[gpui::test]
    async fn test_show_stash_dismisses(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let multi_workspace =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let cx = &mut VisualTestContext::from_window(*multi_workspace, cx);
        let workspace = multi_workspace
            .update(cx, |workspace, _, _| workspace.workspace().clone())
            .unwrap();
        let stash_entries = vec![
            stash_entry(0, "stash #0", Some("main")),
            stash_entry(1, "stash #1", Some("develop")),
        ];

        let stash_list = workspace.update_in(cx, |workspace, window, cx| {
            let weak_workspace = workspace.weak_handle();

            workspace.toggle_modal(window, cx, move |window, cx| {
                StashList::new(None, weak_workspace, rems(34.), window, cx)
            });

            assert!(workspace.active_modal::<StashList>(cx).is_some());
            workspace.active_modal::<StashList>(cx).unwrap()
        });

        cx.run_until_parked();
        stash_list.update(cx, |stash_list, cx| {
            stash_list.picker.update(cx, |picker, _| {
                picker.delegate.all_stash_entries = Some(stash_entries);
            });
        });

        stash_list
            .update_in(cx, |stash_list, window, cx| {
                stash_list.picker.update(cx, |picker, cx| {
                    picker.delegate.update_matches(String::new(), window, cx)
                })
            })
            .await;

        cx.run_until_parked();
        stash_list.update_in(cx, |stash_list, window, cx| {
            assert_eq!(stash_list.picker.read(cx).delegate.matches.len(), 2);
            stash_list.handle_show_stash(&Default::default(), window, cx);
        });

        workspace.update(cx, |workspace, cx| {
            assert!(workspace.active_modal::<StashList>(cx).is_none());
        });
    }
}
