use editor::Editor;
use fuzzy_nucleo::StringMatchCandidate;

use collections::{HashMap, HashSet};
use git::repository::{Branch, delete_branch_flag};
use git::{GitHostingProviderRegistry, normalize_branch_name, parse_git_remote_url};
use gpui::http_client::Url;
use gpui::{
    Action, App, ClipboardItem, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, Global, InteractiveElement, IntoElement, Modifiers, ModifiersChangedEvent,
    ParentElement, PromptLevel, Render, SharedString, Styled, Subscription, Task, WeakEntity,
    Window, actions, rems,
};
use picker::{Picker, PickerDelegate, PickerEditorPosition};
use project::git_store::{Repository, RepositoryEvent};
use project::project_settings::ProjectSettings;
use settings::Settings;

use std::{path::PathBuf, sync::Arc};
use time::OffsetDateTime;
use ui::{
    Banner, ContextMenu, Divider, HighlightedLabel, Indicator, KeyBinding, ListItem,
    ListItemSpacing, ListSubHeader, PopoverMenu, PopoverMenuHandle, Severity, Tooltip, prelude::*,
};
use ui_input::ErasedEditor;
use util::{ResultExt, maybe};
use workspace::notifications::DetachAndPromptErr;
use workspace::{ModalView, Workspace};

use crate::branch_operations::{BranchOperations, NamedRevision};
use crate::branch_picker;
use crate::branch_tree::{
    BranchSection, TreeInput, TreeRow, build_tree, default_expanded, favorites_key, load_favorites,
    save_favorites,
};
use crate::shelf_ui::{has_conflicts, report_git_failure};
use git_ui_core::notifications::show_error_toast;

actions!(
    branch_picker,
    [
        /// Deletes the selected git branch. A branch of a remote is deleted there, after a question.
        DeleteBranch,
        /// Force deletes the selected git branch. A branch of a remote is deleted there, after a question.
        ForceDeleteBranch,
        /// Show all branches.
        ShowAllBranches,
        /// Show only local branches.
        ShowLocalBranches,
        /// Show only remote branches.
        ShowRemoteBranches,
        /// Cycle through branch filters.
        CycleBranchFilter,
        /// Toggles the branch filter menu.
        ToggleFilterMenu,
        /// Starts creating a new branch from the branch popup.
        NewBranch
    ]
);

pub fn popover(
    workspace: WeakEntity<Workspace>,
    modal_style: bool,
    repository: Option<Entity<Repository>>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<BranchList> {
    cx.new(|cx| {
        let mut list = BranchList::new(
            workspace,
            repository.clone(),
            BranchListStyle::Modal,
            rems(34.),
            window,
            cx,
        );
        list.picker.update(cx, |picker, _| {
            picker.delegate.show_footer = modal_style;
        });
        list.enable_tree_mode(repository.as_ref(), window, cx);
        list.picker.update(cx, |picker, cx| {
            picker.refresh(window, cx);
        });
        list.focus_handle(cx).focus(window, cx);
        list
    })
}

pub fn select_popover(
    workspace: WeakEntity<Workspace>,
    repository: Option<Entity<Repository>>,
    selected_branch: Option<SharedString>,
    on_select: SelectBranchCallback,
    window: &mut Window,
    cx: &mut App,
) -> Entity<BranchList> {
    cx.new(|cx| {
        let list = BranchList::new_select(
            workspace,
            repository,
            BranchListStyle::Popover,
            rems(20.),
            false,
            selected_branch,
            on_select,
            window,
            cx,
        );
        list.focus_handle(cx).focus(window, cx);
        list
    })
}

pub fn select_modal(
    workspace: WeakEntity<Workspace>,
    repository: Option<Entity<Repository>>,
    selected_branch: Option<SharedString>,
    on_select: SelectBranchCallback,
    window: &mut Window,
    cx: &mut Context<BranchList>,
) -> BranchList {
    let list = BranchList::new_select(
        workspace,
        repository,
        BranchListStyle::Modal,
        rems(34.),
        false,
        selected_branch,
        on_select,
        window,
        cx,
    );
    list.focus_handle(cx).focus(window, cx);
    list
}

/// A branch selector for hosts that draw their own surface and handle
/// dismissal, such as a context menu's submenu.
pub fn select_embedded(
    workspace: WeakEntity<Workspace>,
    repository: Option<Entity<Repository>>,
    selected_branch: Option<SharedString>,
    on_select: SelectBranchCallback,
    window: &mut Window,
    cx: &mut Context<BranchList>,
) -> BranchList {
    let list = BranchList::new_select(
        workspace,
        repository,
        BranchListStyle::Popover,
        rems(20.),
        true,
        selected_branch,
        on_select,
        window,
        cx,
    );
    // A popover opened from a submenu draws beneath it, so the filter gets no
    // menu here. Without one, a saved filter couldn't be seen or changed.
    list.picker.update(cx, |picker, cx| {
        picker.delegate.has_filter_menu = false;
        picker.delegate.branch_filter = BranchFilter::All;
        picker.refresh(window, cx);
    });
    list
}

pub type SelectBranchCallback = Arc<dyn Fn(Branch, &mut Window, &mut App)>;

pub fn create_embedded(
    workspace: WeakEntity<Workspace>,
    repository: Option<Entity<Repository>>,
    width: Rems,
    show_footer: bool,
    show_actions: bool,
    window: &mut Window,
    cx: &mut Context<BranchList>,
) -> BranchList {
    let mut list = BranchList::new_embedded(
        workspace,
        repository.clone(),
        width,
        show_footer,
        window,
        cx,
    );
    if show_actions {
        list.enable_tree_mode(repository.as_ref(), window, cx);
    }
    list.picker.update(cx, |picker, cx| {
        picker.refresh(window, cx);
    });
    list
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum BranchListStyle {
    Modal,
    Popover,
}

pub struct BranchList {
    pub picker: Entity<Picker<BranchListDelegate>>,
    picker_focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
    _load_default_branch: Option<Task<()>>,
    _load_remote_provider_icons: Option<Task<()>>,
    embedded: bool,
}

impl BranchList {
    fn enable_tree_mode(
        &mut self,
        repository: Option<&Entity<Repository>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker.update(cx, |picker, cx| {
            picker.delegate.show_actions = true;
            picker.delegate.has_filter_menu = false;
            picker.delegate.branch_filter = BranchFilter::All;
            picker.delegate.all_branches = repository
                .map(|repository| process_branches(&repository.read(cx).branch_list, false))
                .unwrap_or_default();
            picker.delegate.load_tree_data(window, cx);
            picker.refresh_placeholder(window, cx);
        });
    }

    fn new(
        workspace: WeakEntity<Workspace>,
        repository: Option<Entity<Repository>>,
        style: BranchListStyle,
        width: Rems,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::new_inner(workspace, repository, style, width, false, window, cx);
        this._subscriptions
            .push(cx.subscribe(&this.picker, |this, _, _, cx| {
                if !this.branch_filter_menu_open(cx) {
                    cx.emit(DismissEvent);
                }
            }));
        this
    }

    fn new_inner(
        workspace: WeakEntity<Workspace>,
        repository: Option<Entity<Repository>>,
        style: BranchListStyle,
        width: Rems,
        embedded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_inner_with_behavior(
            workspace,
            repository,
            style,
            width,
            embedded,
            BranchSelectionBehavior::Checkout,
            window,
            cx,
        )
    }

    fn new_select(
        workspace: WeakEntity<Workspace>,
        repository: Option<Entity<Repository>>,
        style: BranchListStyle,
        width: Rems,
        embedded: bool,
        selected_branch: Option<SharedString>,
        on_select: SelectBranchCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::new_inner_with_behavior(
            workspace,
            repository,
            style,
            width,
            embedded,
            BranchSelectionBehavior::Select {
                selected_branch,
                on_select,
            },
            window,
            cx,
        );
        this._subscriptions
            .push(cx.subscribe(&this.picker, |this, _, _, cx| {
                if !this.branch_filter_menu_open(cx) {
                    cx.emit(DismissEvent);
                }
            }));
        this
    }

    fn new_inner_with_behavior(
        workspace: WeakEntity<Workspace>,
        repository: Option<Entity<Repository>>,
        style: BranchListStyle,
        width: Rems,
        embedded: bool,
        branch_selection_behavior: BranchSelectionBehavior,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let all_branches = repository
            .as_ref()
            .map(|repo| {
                process_branches(
                    &repo.read(cx).branch_list,
                    !branch_selection_behavior.is_select_only(),
                )
            })
            .unwrap_or_default();
        let branch_list_error = repository
            .as_ref()
            .and_then(|repo| repo.read(cx).branch_list_error.clone());

        let default_branch_request = repository.clone().map(|repository| {
            repository.update(cx, |repository, _| repository.default_branch(false))
        });
        let remote_urls_request = repository
            .clone()
            .map(|repository| repository.update(cx, |repository, _| repository.remote_urls()));

        let mut delegate = BranchListDelegate::new(
            workspace,
            repository.clone(),
            style,
            branch_selection_behavior,
            cx,
        );
        delegate.all_branches = all_branches;
        delegate.branch_list_error = branch_list_error;

        let picker = cx.new(|cx| {
            Picker::list(delegate, window, cx)
                .initial_width(width)
                .show_scrollbar(true)
                .when(embedded, |picker| picker.embedded())
        });
        let picker_focus_handle = picker.focus_handle(cx);

        picker.update(cx, |picker, _| {
            picker.delegate.focus_handle = picker_focus_handle.clone();
            picker.delegate.show_footer = !embedded && !picker.delegate.is_select_only();
        });

        let mut subscriptions = Vec::new();

        if let Some(repo) = &repository {
            subscriptions.push(cx.subscribe_in(
                repo,
                window,
                move |this, repo, event, window, cx| {
                    if matches!(event, RepositoryEvent::BranchListChanged) {
                        let snapshot = repo.read(cx);
                        let branch_list = snapshot.branch_list.clone();
                        let branch_list_error = snapshot.branch_list_error.clone();
                        this.picker.update(cx, |picker, cx| {
                            picker.delegate.restore_selected_branch = picker
                                .delegate
                                .matches
                                .get(picker.delegate.selected_index)
                                .and_then(|entry| entry.as_branch().map(|b| b.ref_name.clone()));
                            picker.delegate.all_branches = process_branches(
                                &branch_list,
                                !picker.delegate.branch_selection_behavior.is_select_only()
                                    && !picker.delegate.show_actions,
                            );
                            picker.delegate.branch_list_error = branch_list_error;
                            picker.delegate.reload_tags(window, cx);
                            picker.refresh(window, cx);
                        });
                    }
                },
            ));
        }

        let load_default_branch = default_branch_request.map(|default_branch_request| {
            cx.spawn(async move |this, cx| {
                let default_branch = default_branch_request
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .flatten();
                this.update(cx, |this, cx| {
                    this.picker.update(cx, |picker, _| {
                        picker.delegate.default_branch = default_branch;
                    });
                })
                .log_err();
            })
        });

        let load_remote_provider_icons = remote_urls_request.map(|remote_urls_request| {
            cx.spawn(async move |this, cx| {
                maybe!(async move {
                    let Ok(remote_urls) = remote_urls_request.await else {
                        return Ok(());
                    };
                    let remote_urls = remote_urls?;
                    let remote_provider_icons =
                        cx.update(|cx| remote_provider_icons(&remote_urls, cx));
                    this.update(cx, |this, cx| {
                        this.picker.update(cx, |picker, cx| {
                            picker.delegate.remote_provider_icons = remote_provider_icons;
                            cx.notify();
                        });
                    })
                })
                .await
                .log_err();
            })
        });

        Self {
            picker,
            picker_focus_handle,
            _subscriptions: subscriptions,
            _load_default_branch: load_default_branch,
            _load_remote_provider_icons: load_remote_provider_icons,
            embedded,
        }
    }

    fn new_embedded(
        workspace: WeakEntity<Workspace>,
        repository: Option<Entity<Repository>>,
        width: Rems,
        show_footer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::new_inner(
            workspace,
            repository,
            BranchListStyle::Modal,
            width,
            true,
            window,
            cx,
        );
        this.picker.update(cx, |picker, _| {
            picker.delegate.show_footer = show_footer;
        });
        this._subscriptions
            .push(cx.subscribe(&this.picker, |_, _, _, cx| {
                cx.emit(DismissEvent);
            }));
        this
    }

    pub fn handle_modifiers_changed(
        &mut self,
        ev: &ModifiersChangedEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker.update(cx, |picker, cx| {
            picker.delegate.modifiers = ev.modifiers;
            cx.notify();
        })
    }

    pub fn handle_delete(
        &mut self,
        _: &branch_picker::DeleteBranch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker.update(cx, |picker, cx| {
            if picker.delegate.is_select_only() {
                return;
            }
            picker
                .delegate
                .delete_at(picker.delegate.selected_index, false, window, cx)
        })
    }

    pub fn handle_force_delete(
        &mut self,
        _: &branch_picker::ForceDeleteBranch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker.update(cx, |picker, cx| {
            if picker.delegate.is_select_only() {
                return;
            }
            picker
                .delegate
                .delete_at(picker.delegate.selected_index, true, window, cx)
        })
    }

    pub(crate) fn set_branch_filter(
        &mut self,
        branch_filter: BranchFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.set_global(GlobalBranchFilter(branch_filter));
        self.picker.update(cx, |picker, cx| {
            if picker.delegate.branch_filter == branch_filter {
                return;
            }
            picker.delegate.branch_filter = branch_filter;
            picker.update_matches(picker.query(cx), window, cx);
            picker.refresh_placeholder(window, cx);
        });
    }

    pub(crate) fn branch_filter_menu_open(&self, cx: &App) -> bool {
        self.picker
            .read(cx)
            .delegate
            .branch_filter_menu_handle
            .is_deployed()
    }

    pub(crate) fn cycle_branch_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let branch_filter = self.picker.read(cx).delegate.branch_filter.next();
        self.set_branch_filter(branch_filter, window, cx);
    }
}
impl ModalView for BranchList {}
impl EventEmitter<DismissEvent> for BranchList {}

impl Focusable for BranchList {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.picker_focus_handle.clone()
    }
}

impl Render for BranchList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("GitBranchSelector")
            .on_modifiers_changed(cx.listener(Self::handle_modifiers_changed))
            .on_action(cx.listener(Self::handle_delete))
            .on_action(cx.listener(Self::handle_force_delete))
            .on_action(
                cx.listener(|this, _: &branch_picker::NewBranch, window, cx| {
                    this.picker.update(cx, |picker, cx| {
                        if picker.delegate.is_tree_mode() {
                            picker.delegate.start_new_branch(window, cx);
                        }
                    });
                }),
            )
            .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                let keystroke = &event.keystroke;
                if keystroke.modifiers.modified() {
                    return;
                }
                let handled = this.picker.update(cx, |picker, cx| {
                    if !picker.query(cx).is_empty() {
                        return false;
                    }
                    match keystroke.key.as_str() {
                        "right" => picker.delegate.open_menu_for_selected(window, cx),
                        "left"
                            if matches!(
                                picker.delegate.state,
                                PickerState::BranchMenu | PickerState::RenameBranch
                            ) =>
                        {
                            picker.delegate.close_branch_menu(window, cx);
                            true
                        }
                        _ => false,
                    }
                });
                if handled {
                    cx.stop_propagation();
                }
            }))
            .on_action(
                cx.listener(|this, _: &branch_picker::ShowAllBranches, window, cx| {
                    this.set_branch_filter(BranchFilter::All, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &branch_picker::ShowLocalBranches, window, cx| {
                    this.set_branch_filter(BranchFilter::Local, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &branch_picker::ShowRemoteBranches, window, cx| {
                    this.set_branch_filter(BranchFilter::Remote, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &branch_picker::CycleBranchFilter, window, cx| {
                    this.cycle_branch_filter(window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &branch_picker::ToggleFilterMenu, window, cx| {
                    let delegate = &this.picker.read(cx).delegate;
                    if !delegate.has_filter_menu {
                        return;
                    }
                    let menu_handle = delegate.branch_filter_menu_handle.clone();
                    menu_handle.toggle(window, cx);
                }),
            )
            .child(self.picker.clone())
            .when(!self.embedded, |this| {
                this.on_mouse_down_out({
                    cx.listener(move |this, _, window, cx| {
                        // The filter menu is a deferred popover, so clicks within it are outside
                        // the branch picker's bounds even though it is part of this interaction.
                        if this.branch_filter_menu_open(cx) {
                            return;
                        }
                        this.picker.update(cx, |this, cx| {
                            this.cancel(&Default::default(), window, cx);
                        })
                    })
                })
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BranchAction {
    UpdateProject,
    Commit,
    Push,
    IncomingAndOutgoing,
    NewWorktree,
    NewBranch,
    CheckoutRevision,
    Stashes,
}

impl BranchAction {
    const ALL: [BranchAction; 8] = [
        BranchAction::UpdateProject,
        BranchAction::Commit,
        BranchAction::Push,
        BranchAction::IncomingAndOutgoing,
        BranchAction::NewWorktree,
        BranchAction::NewBranch,
        BranchAction::CheckoutRevision,
        BranchAction::Stashes,
    ];

    fn starts_group(self) -> bool {
        matches!(self, BranchAction::NewWorktree)
    }

    fn shortcut_action(self) -> Option<Box<dyn Action>> {
        match self {
            BranchAction::UpdateProject => Some(git::Pull.boxed_clone()),
            BranchAction::Commit => Some(crate::git_panel::FocusEditor.boxed_clone()),
            BranchAction::Push => Some(git::Push.boxed_clone()),
            BranchAction::IncomingAndOutgoing => Some(crate::git_graph::Open.boxed_clone()),
            BranchAction::NewWorktree => Some(zed_actions::git::Worktree.boxed_clone()),
            BranchAction::NewBranch => Some(branch_picker::NewBranch.boxed_clone()),
            BranchAction::Stashes => Some(zed_actions::git::ViewStash.boxed_clone()),
            BranchAction::CheckoutRevision => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            BranchAction::UpdateProject => "Update Project…",
            BranchAction::Commit => "Commit…",
            BranchAction::Push => "Push…",
            BranchAction::IncomingAndOutgoing => "Incoming and Outgoing Commits…",
            BranchAction::NewWorktree => "New Worktree…",
            BranchAction::NewBranch => "New Branch…",
            BranchAction::CheckoutRevision => "Checkout Tag or Revision…",
            BranchAction::Stashes => "Stashes…",
        }
    }

    fn icon(self) -> IconName {
        match self {
            BranchAction::UpdateProject => IconName::ArrowDownLeft,
            BranchAction::Commit => IconName::GitCommit,
            BranchAction::Push => IconName::GitPush,
            BranchAction::IncomingAndOutgoing => IconName::GitGraph,
            BranchAction::NewWorktree => IconName::GitWorktree,
            BranchAction::NewBranch => IconName::Plus,
            BranchAction::CheckoutRevision => IconName::GitBranch,
            BranchAction::Stashes => IconName::FolderOpen,
        }
    }

    fn workspace_action(self) -> Option<Box<dyn Action>> {
        match self {
            BranchAction::UpdateProject => Some(git::Pull.boxed_clone()),
            BranchAction::Commit => Some(zed_actions::git_panel::ToggleFocus.boxed_clone()),
            BranchAction::Push => Some(git::Push.boxed_clone()),
            BranchAction::IncomingAndOutgoing => Some(crate::git_graph::Open.boxed_clone()),
            BranchAction::NewWorktree => Some(zed_actions::git::Worktree.boxed_clone()),
            BranchAction::Stashes => Some(zed_actions::git::ViewStash.boxed_clone()),
            BranchAction::NewBranch | BranchAction::CheckoutRevision => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BranchMenuItem {
    Checkout,
    CheckoutAndUpdate,
    OpenWorktree,
    NewBranchFrom,
    NewWorktreeFrom,
    CheckoutAndRebase,
    CompareWithCurrent,
    DiffWithWorkingTree,
    ShowHistory,
    RebaseCurrentOnto,
    MergeIntoCurrent,
    PullUsingRebase,
    PullUsingMerge,
    Update,
    Push,
    TrackedBranch,
    Rename,
    CopyName,
    ToggleFavorite { favorite: bool },
    Delete,
    LoadingRemotes,
    PushTag,
    PushTagTo(SharedString),
}

impl BranchMenuItem {
    fn icon(&self) -> IconName {
        match self {
            BranchMenuItem::Checkout | BranchMenuItem::CheckoutAndUpdate => IconName::Check,
            BranchMenuItem::OpenWorktree | BranchMenuItem::NewWorktreeFrom => IconName::Folder,
            BranchMenuItem::NewBranchFrom => IconName::GitBranchPlus,
            BranchMenuItem::CheckoutAndRebase | BranchMenuItem::RebaseCurrentOnto => {
                IconName::ArrowRightLeft
            }
            BranchMenuItem::CompareWithCurrent => IconName::DiffSplit,
            BranchMenuItem::DiffWithWorkingTree => IconName::Diff,
            BranchMenuItem::ShowHistory => IconName::HistoryRerun,
            BranchMenuItem::MergeIntoCurrent => IconName::GitMergeConflict,
            BranchMenuItem::Update
            | BranchMenuItem::PullUsingRebase
            | BranchMenuItem::PullUsingMerge => IconName::ArrowDownLeft,
            BranchMenuItem::Push | BranchMenuItem::PushTag | BranchMenuItem::PushTagTo(_) => {
                IconName::GitPush
            }
            BranchMenuItem::TrackedBranch => IconName::GitBranch,
            BranchMenuItem::Rename => IconName::Pencil,
            BranchMenuItem::CopyName => IconName::Copy,
            BranchMenuItem::Delete => IconName::Trash,
            BranchMenuItem::ToggleFavorite { favorite: true } => IconName::Star,
            BranchMenuItem::ToggleFavorite { favorite: false } => IconName::StarFilled,
            BranchMenuItem::LoadingRemotes => IconName::LoadCircle,
        }
    }

    fn opens_submenu(&self) -> bool {
        matches!(
            self,
            BranchMenuItem::TrackedBranch | BranchMenuItem::PushTag
        )
    }
}

/// What the open menu acts on.
#[derive(Debug, Clone, PartialEq)]
enum MenuPage {
    Branch(Branch),
    Tag(String),
    /// The remotes that a tag can be pushed to, if they are too many for its own menu.
    PushTag(String),
}

impl MenuPage {
    fn revision(&self) -> NamedRevision {
        match self {
            MenuPage::Branch(branch) => NamedRevision::branch(branch),
            MenuPage::Tag(name) | MenuPage::PushTag(name) => NamedRevision::tag(name),
        }
    }

    fn is_remote_branch(&self) -> bool {
        matches!(self, MenuPage::Branch(branch) if branch.is_remote())
    }
}

/// What the menu of a branch depends on beside the branch.
#[derive(Default)]
struct BranchMenuContext {
    /// `None` if no branch is checked out.
    current: Option<String>,
    head_commit: Option<String>,
    is_favorite: bool,
    is_remote_busy: bool,
    is_in_other_worktree: bool,
    has_tracked_branch: bool,
}

#[derive(Default)]
struct MenuBuilder {
    entries: Vec<Entry>,
    starts_group: bool,
}

impl MenuBuilder {
    fn add(&mut self, item: BranchMenuItem, label: impl Into<SharedString>) {
        self.add_if(true, item, label);
    }

    fn add_if(&mut self, is_enabled: bool, item: BranchMenuItem, label: impl Into<SharedString>) {
        self.entries.push(Entry::MenuItem {
            item,
            label: label.into(),
            is_enabled,
            starts_group: std::mem::take(&mut self.starts_group) && !self.entries.is_empty(),
        });
    }

    fn separator(&mut self) {
        self.starts_group = true;
    }
}

fn branch_menu_items(target: &Branch, context: &BranchMenuContext) -> Vec<Entry> {
    use BranchMenuItem::*;

    let name = target.name();
    let is_local = !target.is_remote();
    let current = context.current.as_deref().unwrap_or("HEAD");
    let rebase_base = context
        .current
        .clone()
        .or_else(|| Some(context.head_commit.as_ref()?.chars().take(8).collect()));
    let can_update = target.upstream.is_some() && !context.is_remote_busy;
    let is_elsewhere = is_local && context.is_in_other_worktree;
    let tracked = target
        .upstream
        .as_ref()
        .filter(|_| is_local && context.has_tracked_branch)
        .and_then(|upstream| upstream.ref_name.strip_prefix("refs/remotes/"));
    let favorite = ToggleFavorite {
        favorite: context.is_favorite,
    };
    let favorite_label = if context.is_favorite {
        "Remove from Favorites"
    } else {
        "Add to Favorites"
    };

    let mut menu = MenuBuilder::default();
    if target.is_head {
        menu.add(NewBranchFrom, format!("New Branch from '{name}'…"));
        menu.add(NewWorktreeFrom, format!("New Worktree from '{name}'…"));
        menu.separator();
        menu.add(DiffWithWorkingTree, "Show Diff with Working Tree");
        menu.separator();
        menu.add_if(can_update, Update, "Update");
        menu.add(Push, "Push…");
        if let Some(tracked) = tracked {
            menu.add(TrackedBranch, format!("Tracked Branch '{tracked}'"));
        }
        menu.separator();
        menu.add(Rename, "Rename…");
        menu.add(CopyName, "Copy Branch Name");
        menu.add(favorite, favorite_label);
        menu.add(ShowHistory, "Show History");
        return menu.entries;
    }

    menu.add(Checkout, "Checkout");
    if is_local {
        menu.add_if(
            can_update && !is_elsewhere,
            CheckoutAndUpdate,
            "Checkout and Update",
        );
    }
    if is_elsewhere {
        menu.add(OpenWorktree, "Open Existing Worktree");
    }
    menu.add(NewBranchFrom, format!("New Branch from '{name}'…"));
    menu.add(NewWorktreeFrom, format!("New Worktree from '{name}'…"));
    if let Some(base) = &rebase_base {
        menu.add_if(
            !is_elsewhere,
            CheckoutAndRebase,
            format!("Checkout and Rebase onto '{base}'"),
        );
    }
    menu.separator();
    menu.add(CompareWithCurrent, format!("Compare with '{current}'"));
    menu.add(DiffWithWorkingTree, "Show Diff with Working Tree");
    menu.add(ShowHistory, "Show History");
    menu.separator();
    menu.add_if(
        context.current.is_some(),
        RebaseCurrentOnto,
        format!("Rebase '{current}' onto '{name}'"),
    );
    menu.add(MergeIntoCurrent, format!("Merge '{name}' into '{current}'"));
    if is_local {
        menu.separator();
        menu.add_if(can_update, Update, "Update");
        menu.add(Push, "Push…");
        if let Some(tracked) = tracked {
            menu.add(TrackedBranch, format!("Tracked Branch '{tracked}'"));
        }
    } else {
        let into = rebase_base.map_or_else(
            || "Pull into Current Branch".to_string(),
            |base| format!("Pull into '{base}'"),
        );
        menu.add(PullUsingRebase, format!("{into} Using Rebase"));
        menu.add(PullUsingMerge, format!("{into} Using Merge"));
    }
    menu.separator();
    if is_local {
        menu.add(Rename, "Rename…");
    }
    menu.add(CopyName, "Copy Branch Name");
    menu.add(favorite, favorite_label);
    menu.add(Delete, "Delete");
    menu.entries
}

/// From this many remotes on, pushing a tag has its own menu.
const REMOTES_FOR_SUBMENU: usize = 6;

/// `remotes` is `None` while they are being read.
fn tag_menu_items(tag: &str, remotes: Option<&[SharedString]>) -> Vec<Entry> {
    use BranchMenuItem::*;

    let mut menu = MenuBuilder::default();
    menu.add(Checkout, "Checkout");
    menu.add(NewBranchFrom, format!("New Branch from '{tag}'…"));
    menu.add(NewWorktreeFrom, format!("New Worktree from '{tag}'…"));
    menu.separator();
    menu.add(CompareWithCurrent, "Compare with Current");
    menu.add(DiffWithWorkingTree, "Show Diff with Working Tree");
    menu.add(ShowHistory, "Show History");
    menu.add(MergeIntoCurrent, format!("Merge '{tag}' into Current"));
    menu.separator();
    menu.add(Delete, "Delete");
    menu.separator();
    match remotes {
        None => menu.add_if(false, LoadingRemotes, "Loading…"),
        Some(remotes) if remotes.len() >= REMOTES_FOR_SUBMENU => menu.add(PushTag, "Push Tag"),
        Some(remotes) => push_tag_items(&mut menu, remotes),
    }
    menu.entries
}

fn push_tag_items(menu: &mut MenuBuilder, remotes: &[SharedString]) {
    for remote in remotes {
        menu.add(
            BranchMenuItem::PushTagTo(remote.clone()),
            format!("Push to {remote}"),
        );
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Entry {
    Action(BranchAction),
    Branch {
        branch: Branch,
        positions: Vec<usize>,
        depth: usize,
        label: Option<SharedString>,
    },
    Section {
        section: BranchSection,
        expanded: bool,
    },
    Folder {
        key: SharedString,
        name: SharedString,
        depth: usize,
        expanded: bool,
    },
    Tag {
        name: String,
        positions: Vec<usize>,
        depth: usize,
    },
    MenuItem {
        item: BranchMenuItem,
        label: SharedString,
        is_enabled: bool,
        starts_group: bool,
    },
    PromptValue {
        value: String,
    },
    NewUrl {
        url: String,
    },
    NewBranch {
        name: String,
    },
    NewRemoteName {
        name: String,
        url: SharedString,
    },
}

impl Entry {
    fn is_enabled(&self) -> bool {
        !matches!(
            self,
            Entry::MenuItem {
                is_enabled: false,
                ..
            }
        )
    }

    fn as_branch(&self) -> Option<&Branch> {
        match self {
            Entry::Branch { branch, .. } => Some(branch),
            _ => None,
        }
    }

    fn name(&self) -> &str {
        match self {
            Entry::Action(action) => action.label(),
            Entry::Branch { branch, .. } => branch.name(),
            Entry::Section { section, .. } => section.label(),
            Entry::Folder { name, .. } => name.as_ref(),
            Entry::Tag { name, .. } => name.as_str(),
            Entry::MenuItem { label, .. } => label.as_ref(),
            Entry::PromptValue { value } => value.as_str(),
            Entry::NewUrl { url, .. } => url.as_str(),
            Entry::NewBranch { name, .. } => name.as_str(),
            Entry::NewRemoteName { name, .. } => name.as_str(),
        }
    }

    fn key(&self) -> Option<SharedString> {
        match self {
            Entry::Branch { branch, .. } => Some(branch.ref_name.clone()),
            Entry::Section { section, .. } => Some(SharedString::new_static(section.key())),
            Entry::Folder { key, .. } => Some(key.clone()),
            Entry::Tag { name, .. } => Some(format!("tag:{name}").into()),
            _ => None,
        }
    }

    fn from_tree_row(row: TreeRow) -> Self {
        match row {
            TreeRow::Section { section, expanded } => Entry::Section { section, expanded },
            TreeRow::Folder {
                key,
                name,
                depth,
                expanded,
            } => Entry::Folder {
                key,
                name,
                depth,
                expanded,
            },
            TreeRow::Branch {
                branch,
                label,
                depth,
            } => Entry::Branch {
                branch,
                positions: Vec::new(),
                depth,
                label: Some(label),
            },
            TreeRow::Tag { name, depth } => Entry::Tag {
                name,
                positions: Vec::new(),
                depth,
            },
        }
    }

    #[cfg(test)]
    fn is_new_url(&self) -> bool {
        matches!(self, Self::NewUrl { .. })
    }

    #[cfg(test)]
    fn is_new_branch(&self) -> bool {
        matches!(self, Self::NewBranch { .. })
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum BranchFilter {
    /// Show both local and remote branches.
    All,
    /// Only show local branches.
    Local,
    /// Only show remote branches.
    Remote,
}

impl BranchFilter {
    fn next(self) -> Self {
        match self {
            Self::All => Self::Local,
            Self::Local => Self::Remote,
            Self::Remote => Self::All,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::All => "All Branches",
            Self::Local => "Local Branches",
            Self::Remote => "Remote Branches",
        }
    }
}

struct GlobalBranchFilter(BranchFilter);

impl Global for GlobalBranchFilter {}

fn branch_filter_menu(
    branch_filter: BranchFilter,
    focus_handle: FocusHandle,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    ContextMenu::build(window, cx, |mut menu, _, _| {
        menu = menu.context(focus_handle.clone());

        let filter_actions: [(BranchFilter, Box<dyn Action>); 3] = [
            (BranchFilter::All, ShowAllBranches.boxed_clone()),
            (BranchFilter::Local, ShowLocalBranches.boxed_clone()),
            (BranchFilter::Remote, ShowRemoteBranches.boxed_clone()),
        ];

        for (filter, action) in filter_actions {
            let handler_focus = focus_handle.clone();
            let dispatched = action.boxed_clone();
            menu = menu.toggleable_entry(
                filter.label(),
                filter == branch_filter,
                IconPosition::End,
                Some(action),
                move |window, cx| {
                    window.focus(&handler_focus, cx);
                    window.dispatch_action(dispatched.boxed_clone(), cx);
                },
            );
        }
        menu
    })
}

pub struct BranchListDelegate {
    workspace: WeakEntity<Workspace>,
    matches: Vec<Entry>,
    all_branches: Vec<Branch>,
    branch_list_error: Option<SharedString>,
    default_branch: Option<SharedString>,
    repo: Option<Entity<Repository>>,
    style: BranchListStyle,
    selected_index: usize,
    last_query: String,
    modifiers: Modifiers,
    branch_filter: BranchFilter,
    branch_filter_menu_handle: PopoverMenuHandle<ContextMenu>,
    has_filter_menu: bool,
    state: PickerState,
    branch_selection_behavior: BranchSelectionBehavior,
    focus_handle: FocusHandle,
    restore_selected_branch: Option<SharedString>,
    show_footer: bool,
    hovered_delete_index: Option<usize>,
    remote_provider_icons: HashMap<String, IconName>,
    show_actions: bool,
    tags: Vec<String>,
    favorites: HashSet<String>,
    favorites_key: Option<String>,
    expanded: HashSet<SharedString>,
    /// The open menu after those that it was opened from.
    menu_pages: Vec<MenuPage>,
    remotes: Option<Vec<SharedString>>,
    _load_remotes: Option<Task<()>>,
    create_branch_base: Option<SharedString>,
    restore_selected_key: Option<SharedString>,
    _load_tags: Option<Task<()>>,
}

enum BranchSelectionBehavior {
    Checkout,
    Select {
        selected_branch: Option<SharedString>,
        on_select: SelectBranchCallback,
    },
}

impl BranchSelectionBehavior {
    fn selected_branch(&self) -> Option<&SharedString> {
        match self {
            Self::Checkout => None,
            Self::Select {
                selected_branch, ..
            } => selected_branch.as_ref(),
        }
    }

    fn is_select_only(&self) -> bool {
        matches!(self, Self::Select { .. })
    }
}

#[derive(Clone)]
struct BranchSelectionContext {
    selected_branch: Option<SharedString>,
    active_branch_ref_name: Option<SharedString>,
    active_branch_upstream_ref_name: Option<SharedString>,
    active_branch_remote_name: Option<SharedString>,
}

impl BranchSelectionContext {
    fn new(
        selected_branch: Option<SharedString>,
        repo: Option<&Entity<Repository>>,
        cx: &App,
    ) -> Self {
        let active_branch = repo.and_then(|repo| repo.read(cx).branch.clone());
        let active_branch_ref_name = active_branch.as_ref().map(|branch| branch.ref_name.clone());
        let active_branch_upstream_ref_name = active_branch.as_ref().and_then(|branch| {
            branch
                .upstream
                .as_ref()
                .map(|upstream| upstream.ref_name.clone())
        });
        let active_branch_remote_name = active_branch.as_ref().and_then(|branch| {
            branch
                .upstream
                .as_ref()
                .and_then(|upstream| upstream.remote_name())
                .or_else(|| branch.remote_name())
                .map(SharedString::from)
        });

        Self {
            selected_branch,
            active_branch_ref_name,
            active_branch_upstream_ref_name,
            active_branch_remote_name,
        }
    }

    fn priority(&self, branch: &Branch) -> usize {
        if self
            .selected_branch
            .as_ref()
            .is_some_and(|selected_branch| branch_matches_ref(branch, selected_branch))
        {
            0
        } else if self.is_on_active_branch_remote(branch) {
            1
        } else if self.is_active_branch(branch) || self.is_active_upstream(branch) {
            3
        } else {
            2
        }
    }

    fn is_active_branch(&self, branch: &Branch) -> bool {
        self.active_branch_ref_name
            .as_ref()
            .is_some_and(|ref_name| branch.ref_name.as_ref() == ref_name.as_ref())
    }

    fn is_active_upstream(&self, branch: &Branch) -> bool {
        self.active_branch_upstream_ref_name
            .as_ref()
            .is_some_and(|ref_name| branch.ref_name.as_ref() == ref_name.as_ref())
    }

    fn is_on_active_branch_remote(&self, branch: &Branch) -> bool {
        if self.is_active_branch(branch) || self.is_active_upstream(branch) {
            return false;
        }

        let Some(active_branch_remote_name) = &self.active_branch_remote_name else {
            return false;
        };

        branch_remote_name(branch)
            .is_some_and(|remote_name| remote_name == active_branch_remote_name.as_ref())
    }
}

#[derive(Debug)]
enum PickerState {
    /// When we display list of branches/remotes
    List,
    /// When we set an url to create a new remote
    NewRemote,
    /// When we confirm the new remote url (after NewRemote)
    CreateRemote(SharedString),
    /// When we set a new branch to create
    NewBranch,
    /// When the user asked to create a branch and is typing its name
    CreateBranch,
    /// When the menu of a branch or a tag is shown
    BranchMenu,
    /// When the user is typing the new name of a branch
    RenameBranch,
    /// When the user is typing a tag or revision to check out
    CheckoutRevision,
}

fn delete_branch_command(branch_name: &str, force: bool) -> String {
    format!("branch {} {branch_name}", delete_branch_flag(false, force))
}

struct BranchDeleteForceDeletePrompt {
    required_error_substrings: &'static [&'static str],
    message: fn(&str) -> String,
}

impl BranchDeleteForceDeletePrompt {
    fn matches(&self, normalized_error_message: &str) -> bool {
        self.required_error_substrings
            .iter()
            .all(|substring| normalized_error_message.contains(substring))
    }
}

const BRANCH_DELETE_FORCE_DELETE_PROMPTS: &[BranchDeleteForceDeletePrompt] =
    &[BranchDeleteForceDeletePrompt {
        required_error_substrings: &["not fully merged"],
        message: unmerged_branch_force_delete_prompt,
    }];

fn unmerged_branch_force_delete_prompt(branch_name: &str) -> String {
    format!("Branch \"{branch_name}\" is not fully merged. Force delete it?")
}

// Git only reports these cases via localized stderr, so this best-effort check
// may miss some locales and fall back to the raw error toast.
fn force_delete_prompt_for_branch_delete_error(
    error: &anyhow::Error,
    branch_name: &str,
) -> Option<String> {
    let normalized_error_message = error.to_string().to_lowercase();
    BRANCH_DELETE_FORCE_DELETE_PROMPTS
        .iter()
        .find(|prompt| prompt.matches(&normalized_error_message))
        .map(|prompt| (prompt.message)(branch_name))
}

struct DeleteBranchTooltip {
    picker: WeakEntity<Picker<BranchListDelegate>>,
    focus_handle: FocusHandle,
    delete_index: usize,
    is_remote: bool,
    _subscription: Subscription,
}

impl DeleteBranchTooltip {
    fn new(
        picker: Entity<Picker<BranchListDelegate>>,
        focus_handle: FocusHandle,
        delete_index: usize,
        is_remote: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.observe(&picker, |_, _, cx| cx.notify());
        Self {
            picker: picker.downgrade(),
            focus_handle,
            delete_index,
            is_remote,
            _subscription: subscription,
        }
    }
}

impl Render for DeleteBranchTooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.is_remote {
            return Tooltip::with_meta_in(
                "Delete Remote Branch",
                Some(&branch_picker::DeleteBranch),
                "Also deletes the branch on the remote",
                &self.focus_handle,
                cx,
            )
            .into_any_element();
        }

        let force_delete = self
            .picker
            .read_with(cx, |picker, _| {
                picker
                    .delegate
                    .is_force_delete_hovering_index(self.delete_index)
            })
            .unwrap_or(false);
        if force_delete {
            Tooltip::for_action_in(
                "Force Delete Branch",
                &branch_picker::ForceDeleteBranch,
                &self.focus_handle,
                cx,
            )
            .into_any_element()
        } else {
            Tooltip::with_meta_in(
                "Delete Branch",
                Some(&branch_picker::DeleteBranch),
                concat!("Hold ", ui::alt_key_name!(), " to force delete"),
                &self.focus_handle,
                cx,
            )
            .into_any_element()
        }
    }
}

fn branch_matches_ref(branch: &Branch, branch_ref: &SharedString) -> bool {
    branch.ref_name.as_ref() == branch_ref.as_ref() || branch.name() == branch_ref.as_ref()
}

fn branch_remote_name(branch: &Branch) -> Option<&str> {
    branch.remote_name().or_else(|| {
        branch
            .upstream
            .as_ref()
            .and_then(|upstream| upstream.remote_name())
    })
}

fn sort_branch_entries(
    matches: &mut [Entry],
    branch_selection_context: Option<&BranchSelectionContext>,
) {
    let selected_branch_is_remote = branch_selection_context
        .and_then(|context| context.selected_branch.as_ref())
        .and_then(|selected_branch| {
            matches.iter().find_map(|entry| {
                let branch = entry.as_branch()?;
                branch_matches_ref(branch, selected_branch).then(|| branch.is_remote())
            })
        })
        .unwrap_or(false);

    matches.sort_by_key(|entry| {
        let Some(branch) = entry.as_branch() else {
            return (true, 4);
        };

        let priority = branch_selection_context
            .map(|context| context.priority(branch))
            .unwrap_or(0);
        (branch.is_remote() != selected_branch_is_remote, priority)
    });
}

// Tracked remote branches are:
// - collapsed when checking out to avoid detaching HEAD.
// - kept when selecting a diff base because they may point to a different commit.
fn process_branches(branches: &Arc<[Branch]>, collapse_tracked_remotes: bool) -> Vec<Branch> {
    let mut result: Vec<Branch> = if collapse_tracked_remotes {
        let remote_upstreams: HashSet<_> = branches
            .iter()
            .filter_map(|branch| {
                branch
                    .upstream
                    .as_ref()
                    .filter(|upstream| upstream.is_remote())
                    .map(|upstream| upstream.ref_name.clone())
            })
            .collect();

        branches
            .iter()
            .filter(|branch| !remote_upstreams.contains(&branch.ref_name))
            .cloned()
            .collect()
    } else {
        branches.to_vec()
    };

    result.sort_by_key(|branch| {
        (
            !branch.is_head,
            branch
                .most_recent_commit
                .as_ref()
                .map(|commit| 0 - commit.commit_timestamp),
        )
    });

    result
}

impl BranchListDelegate {
    fn new(
        workspace: WeakEntity<Workspace>,
        repo: Option<Entity<Repository>>,
        style: BranchListStyle,
        branch_selection_behavior: BranchSelectionBehavior,
        cx: &mut Context<BranchList>,
    ) -> Self {
        let restore_selected_branch = match &branch_selection_behavior {
            BranchSelectionBehavior::Checkout => None,
            BranchSelectionBehavior::Select {
                selected_branch, ..
            } => selected_branch.clone(),
        };
        let branch_filter = cx
            .try_global::<GlobalBranchFilter>()
            .map_or(BranchFilter::All, |filter| filter.0);

        Self {
            workspace,
            matches: vec![],
            repo,
            style,
            all_branches: Vec::new(),
            branch_list_error: None,
            default_branch: None,
            selected_index: 0,
            last_query: Default::default(),
            modifiers: Default::default(),
            branch_filter,
            branch_filter_menu_handle: PopoverMenuHandle::default(),
            has_filter_menu: true,
            state: PickerState::List,
            branch_selection_behavior,
            focus_handle: cx.focus_handle(),
            restore_selected_branch,
            show_footer: false,
            hovered_delete_index: None,
            remote_provider_icons: HashMap::default(),
            show_actions: false,
            tags: Vec::new(),
            favorites: HashSet::default(),
            favorites_key: None,
            expanded: default_expanded(),
            menu_pages: Vec::new(),
            remotes: None,
            _load_remotes: None,
            create_branch_base: None,
            restore_selected_key: None,
            _load_tags: None,
        }
    }

    fn is_tree_mode(&self) -> bool {
        self.show_actions && !self.is_select_only()
    }

    fn load_tree_data(&mut self, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        if let Some(repo) = &self.repo {
            let key = favorites_key(repo.read(cx).work_directory_abs_path.as_ref());
            self.favorites = load_favorites(&key, cx);
            self.favorites_key = Some(key);
        }
        self.reload_tags(window, cx);
    }

    fn reload_tags(&mut self, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        if !self.is_tree_mode() {
            return;
        }
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let request = repo.update(cx, |repo, _| repo.tags());
        self._load_tags = Some(cx.spawn_in(window, async move |picker, cx| {
            let tags = match request.await {
                Ok(Ok(tags)) => tags,
                Ok(Err(error)) => {
                    log::warn!("failed to list git tags: {error}");
                    return;
                }
                Err(error) => {
                    log::warn!("listing git tags was cancelled: {error}");
                    return;
                }
            };
            picker
                .update_in(cx, |picker, window, cx| {
                    if picker.delegate.tags != tags {
                        picker.delegate.tags = tags;
                        picker.refresh(window, cx);
                    }
                })
                .log_err();
        }));
    }

    fn toggle_favorite(&mut self, branch_name: &str, cx: &mut Context<Picker<Self>>) {
        if !self.favorites.remove(branch_name) {
            self.favorites.insert(branch_name.to_string());
        }
        if let Some(key) = self.favorites_key.clone() {
            save_favorites(key, &self.favorites, cx);
        }
    }

    /// The short name of a branch, or one that Git does not take for the tag of the same name.
    fn unambiguous_name(&self, branch: &Branch) -> String {
        let name = branch.name();
        if self.tags.iter().any(|tag| tag == name) {
            branch
                .ref_name
                .strip_prefix("refs/")
                .unwrap_or(name)
                .to_string()
        } else {
            name.to_string()
        }
    }

    fn menu_entries(&self, page: &MenuPage, cx: &App) -> Vec<Entry> {
        match page {
            MenuPage::Branch(branch) => branch_menu_items(branch, &self.menu_context(branch, cx)),
            MenuPage::Tag(name) => tag_menu_items(name, self.remotes.as_deref()),
            MenuPage::PushTag(_) => {
                let mut menu = MenuBuilder::default();
                push_tag_items(&mut menu, self.remotes.as_deref().unwrap_or_default());
                menu.entries
            }
        }
    }

    fn menu_context(&self, branch: &Branch, cx: &App) -> BranchMenuContext {
        BranchMenuContext {
            current: self.current_branch_name(cx),
            head_commit: self.head_commit(cx),
            is_favorite: self.favorites.contains(branch.name()),
            is_remote_busy: self
                .operations()
                .is_some_and(|operations| operations.is_remote_busy(cx)),
            is_in_other_worktree: self.other_worktree(branch, cx).is_some(),
            has_tracked_branch: self.tracked_branch(branch).is_some(),
        }
    }

    fn head_commit(&self, cx: &App) -> Option<String> {
        let repo = self.repo.as_ref()?.read(cx);
        Some(repo.head_commit.as_ref()?.sha.to_string())
    }

    fn tracked_branch(&self, branch: &Branch) -> Option<Branch> {
        let upstream = branch.upstream.as_ref()?;
        self.all_branches
            .iter()
            .find(|branch| branch.is_remote() && branch.ref_name == upstream.ref_name)
            .cloned()
    }

    /// Where a branch is checked out, if that is not here.
    fn other_worktree(&self, branch: &Branch, cx: &App) -> Option<PathBuf> {
        if branch.is_head || branch.is_remote() {
            return None;
        }
        self.repo
            .as_ref()?
            .read(cx)
            .linked_worktrees()
            .iter()
            .find(|worktree| worktree.ref_name.as_ref() == Some(&branch.ref_name))
            .map(|worktree| worktree.path.clone())
    }

    /// The local branch that a checkout of a remote one would take although it tracks another.
    fn has_conflicting_namesake(&self, branch: &Branch) -> bool {
        if !branch.is_remote() {
            return false;
        }
        self.all_branches.iter().any(|local| {
            !local.is_remote()
                && local
                    .upstream
                    .as_ref()
                    .is_some_and(|upstream| upstream.ref_name != branch.ref_name)
                && branch
                    .name()
                    .strip_suffix(local.name())
                    .is_some_and(|remote| remote.ends_with('/'))
        })
    }

    fn load_remotes(&mut self, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let request = repo.update(cx, |repo, _| repo.get_remotes(None, true));
        self._load_remotes = Some(cx.spawn_in(window, async move |picker, cx| {
            let remotes = match request.await {
                Ok(Ok(remotes)) => remotes,
                Ok(Err(error)) => {
                    log::warn!("failed to list git remotes: {error}");
                    Vec::new()
                }
                Err(error) => {
                    log::warn!("listing git remotes was cancelled: {error}");
                    return;
                }
            };
            picker
                .update_in(cx, |picker, window, cx| {
                    picker.delegate.remotes =
                        Some(remotes.into_iter().map(|remote| remote.name).collect());
                    picker.refresh(window, cx);
                })
                .log_err();
        }));
    }

    fn current_branch_name(&self, cx: &App) -> Option<String> {
        self.repo
            .as_ref()
            .and_then(|repo| {
                repo.read(cx)
                    .branch
                    .as_ref()
                    .map(|branch| branch.name().to_string())
            })
            .or_else(|| {
                self.all_branches
                    .iter()
                    .find(|branch| branch.is_head && !branch.is_remote())
                    .map(|branch| branch.name().to_string())
            })
    }

    fn is_select_only(&self) -> bool {
        self.branch_selection_behavior.is_select_only()
    }

    fn branch_filter_trigger(&self) -> IconButton {
        IconButton::new("branch-filter", IconName::Filter)
            .icon_size(IconSize::Small)
            .toggle_state(self.branch_filter != BranchFilter::All)
            .when(self.branch_filter != BranchFilter::All, |this| {
                this.indicator(Indicator::dot().color(Color::Info))
            })
    }

    fn branch_filter_tooltip(&self) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
        let focus_handle = self.focus_handle.clone();
        move |_, cx| {
            Tooltip::for_action_in(
                "Filter Branches",
                &branch_picker::ToggleFilterMenu,
                &focus_handle,
                cx,
            )
        }
    }

    fn is_force_delete_hovering_index(&self, index: usize) -> bool {
        self.modifiers.alt && self.hovered_delete_index == Some(index)
    }

    fn create_branch(
        &self,
        from_branch: Option<SharedString>,
        new_branch_name: SharedString,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let new_branch_name = normalize_branch_name(&new_branch_name);
        let base_branch = from_branch.map(|b| b.to_string());
        cx.spawn(async move |_, cx| {
            repo.update(cx, |repo, _| {
                repo.create_branch(new_branch_name, base_branch)
            })
            .await??;

            Ok(())
        })
        .detach_and_prompt_err("Failed to create branch", window, cx, |e, _, _| {
            Some(e.to_string())
        });
        cx.emit(DismissEvent);
    }

    fn create_remote(
        &self,
        remote_name: String,
        remote_url: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        let Some(repo) = self.repo.clone() else {
            return;
        };

        let receiver = repo.update(cx, |repo, _| repo.create_remote(remote_name, remote_url));

        cx.background_spawn(async move { receiver.await? })
            .detach_and_prompt_err("Failed to create remote", window, cx, |e, _, _cx| {
                Some(e.to_string())
            });
        cx.emit(DismissEvent);
    }

    fn enter_prompt_state(
        &mut self,
        state: PickerState,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        self.enter_prompt_state_with(state, String::new(), window, cx);
    }

    fn enter_prompt_state_with(
        &mut self,
        state: PickerState,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        self.state = state;
        self.matches = Vec::new();
        self.selected_index = 0;
        cx.defer_in(window, move |picker, window, cx| {
            picker.refresh_placeholder(window, cx);
            picker.set_query(&query, window, cx);
            picker.refresh(window, cx);
        });
    }

    fn close_branch_menu(&mut self, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.menu_pages.clear();
        self.create_branch_base = None;
        self.enter_prompt_state(PickerState::List, window, cx);
    }

    fn toggle_expanded(
        &mut self,
        key: SharedString,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        if !self.expanded.remove(&key) {
            self.expanded.insert(key.clone());
        }
        self.restore_selected_key = Some(key);
        cx.defer_in(window, |picker, window, cx| picker.refresh(window, cx));
    }

    fn open_branch_menu(
        &mut self,
        branch: Branch,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        self.open_menu_page(MenuPage::Branch(branch), window, cx);
    }

    fn open_tag_menu(&mut self, name: String, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.remotes = None;
        self.load_remotes(window, cx);
        self.open_menu_page(MenuPage::Tag(name), window, cx);
    }

    fn open_menu_page(
        &mut self,
        page: MenuPage,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        self.menu_pages.push(page);
        self.enter_prompt_state(PickerState::BranchMenu, window, cx);
    }

    /// Goes back to the menu that the open one was opened from, or to the list.
    pub(crate) fn leave_menu_page(&mut self, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        if matches!(self.state, PickerState::BranchMenu) {
            self.menu_pages.pop();
        }
        if self.menu_pages.is_empty() {
            self.close_branch_menu(window, cx);
        } else {
            self.enter_prompt_state(PickerState::BranchMenu, window, cx);
        }
    }

    fn open_menu_for_selected(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> bool {
        if !self.is_tree_mode() || !matches!(self.state, PickerState::List) {
            return false;
        }
        match self.matches.get(self.selected_index).cloned() {
            Some(Entry::Branch { branch, .. }) => self.open_branch_menu(branch, window, cx),
            Some(Entry::Tag { name, .. }) => self.open_tag_menu(name, window, cx),
            _ => return false,
        }
        true
    }

    fn start_new_branch(&mut self, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.create_branch_base = None;
        self.enter_prompt_state(PickerState::CreateBranch, window, cx);
    }

    pub(crate) fn operations(&self) -> Option<BranchOperations> {
        Some(BranchOperations {
            workspace: self.workspace.clone(),
            repository: self.repo.clone()?,
        })
    }

    fn spawn_repo_job(
        &self,
        command: String,
        job: impl FnOnce(&mut Repository) -> futures::channel::oneshot::Receiver<anyhow::Result<()>>
        + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let workspace = self.workspace.clone();
        let had_conflicts = has_conflicts(repo.read(cx));
        window
            .spawn(cx, async move |cx| {
                let result = match repo.update(cx, |repo, _| job(repo)).await {
                    Ok(result) => result,
                    Err(error) => Err(anyhow::Error::from(error)),
                };
                if let Err(error) = result {
                    report_git_failure(&workspace, &repo, had_conflicts, command, error, cx).await;
                }
            })
            .detach();
    }

    fn checkout_and_rebase(&self, branch: Branch, onto: String, window: &mut Window, cx: &mut App) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let workspace = self.workspace.clone();
        let had_conflicts = has_conflicts(repo.read(cx));
        window
            .spawn(cx, async move |cx| {
                let checkout = repo
                    .update(cx, |repo, _| repo.change_branch(branch.name().to_string()))
                    .await;
                let result = match checkout {
                    Ok(Ok(())) => repo
                        .update(cx, |repo, _| repo.rebase_onto(onto.clone()))
                        .await
                        .map_err(anyhow::Error::from)
                        .and_then(|result| result),
                    Ok(Err(error)) => Err(error),
                    Err(error) => Err(anyhow::Error::from(error)),
                };
                if let Err(error) = result {
                    report_git_failure(
                        &workspace,
                        &repo,
                        had_conflicts,
                        format!("checkout {} && git rebase {onto}", branch.name()),
                        error,
                        cx,
                    )
                    .await;
                }
            })
            .detach();
    }

    /// Returns whether the popup should stay open.
    fn run_menu_item(
        &mut self,
        item: BranchMenuItem,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> bool {
        let (Some(page), Some(operations)) = (self.menu_pages.last().cloned(), self.operations())
        else {
            return false;
        };
        let revision = page.revision();
        match (item, page) {
            (BranchMenuItem::CompareWithCurrent, _) => {
                operations.compare_with_current(revision, window, cx);
            }
            (BranchMenuItem::DiffWithWorkingTree, _) => {
                operations.show_working_tree_diff(revision, window, cx);
            }
            (BranchMenuItem::ShowHistory, _) => operations.show_history(revision, window, cx),
            (BranchMenuItem::NewWorktreeFrom, page) => {
                operations.new_worktree(revision, page.is_remote_branch(), window, cx);
            }
            (BranchMenuItem::CopyName, _) => {
                cx.write_to_clipboard(ClipboardItem::new_string(revision.name.to_string()));
            }
            (item, MenuPage::Branch(branch)) => {
                return self.run_branch_menu_item(item, branch, &operations, window, cx);
            }
            (item, MenuPage::Tag(tag) | MenuPage::PushTag(tag)) => {
                return self.run_tag_menu_item(item, tag, &operations, window, cx);
            }
        }
        false
    }

    fn run_branch_menu_item(
        &mut self,
        item: BranchMenuItem,
        target: Branch,
        operations: &BranchOperations,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> bool {
        let target_name = self.unambiguous_name(&target);
        match item {
            BranchMenuItem::Checkout => return self.checkout_branch(target, window, cx),
            BranchMenuItem::CheckoutAndUpdate => {
                operations.checkout_and_update(target, window, cx);
            }
            BranchMenuItem::OpenWorktree => {
                if let Some(path) = self.other_worktree(&target, cx) {
                    operations.open_worktree(path, window, cx);
                }
            }
            BranchMenuItem::NewBranchFrom => {
                self.create_branch_base = Some(target_name.into());
                self.enter_prompt_state(PickerState::CreateBranch, window, cx);
                return true;
            }
            BranchMenuItem::CheckoutAndRebase => {
                if self.has_conflicting_namesake(&target) {
                    return self.checkout_branch(target, window, cx);
                }
                let onto = self
                    .all_branches
                    .iter()
                    .find(|branch| branch.is_head)
                    .map(|branch| self.unambiguous_name(branch))
                    .or_else(|| self.head_commit(cx));
                if let Some(onto) = onto {
                    self.checkout_and_rebase(target, onto, window, cx);
                }
            }
            BranchMenuItem::RebaseCurrentOnto => {
                self.spawn_repo_job(
                    format!("rebase {target_name}"),
                    move |repo| repo.rebase_onto(target_name),
                    window,
                    cx,
                );
            }
            BranchMenuItem::MergeIntoCurrent => {
                self.spawn_repo_job(
                    format!("merge {target_name}"),
                    move |repo| repo.merge_branch(target_name),
                    window,
                    cx,
                );
            }
            BranchMenuItem::PullUsingRebase | BranchMenuItem::PullUsingMerge => {
                let rebase = item == BranchMenuItem::PullUsingRebase;
                operations.pull_into_current(target.name().to_string(), rebase, window, cx);
            }
            BranchMenuItem::Update => {
                if target.is_head {
                    window.defer(cx, |window, cx| {
                        window.dispatch_action(git::Pull.boxed_clone(), cx);
                    });
                } else {
                    operations.update(target, window, cx);
                }
            }
            BranchMenuItem::Push => {
                if target.is_head {
                    window.defer(cx, |window, cx| {
                        window.dispatch_action(git::Push.boxed_clone(), cx);
                    });
                } else {
                    operations.push_branch(target, window, cx);
                }
            }
            BranchMenuItem::TrackedBranch => {
                if let Some(tracked) = self.tracked_branch(&target) {
                    self.open_branch_menu(tracked, window, cx);
                }
                return true;
            }
            BranchMenuItem::Rename => {
                self.enter_prompt_state_with(
                    PickerState::RenameBranch,
                    target.name().to_string(),
                    window,
                    cx,
                );
                return true;
            }
            BranchMenuItem::Delete => {
                self.delete_branch_ref(target, false, window, cx);
                self.close_branch_menu(window, cx);
                return true;
            }
            BranchMenuItem::ToggleFavorite { .. } => {
                self.toggle_favorite(target.name(), cx);
                self.close_branch_menu(window, cx);
                return true;
            }
            BranchMenuItem::CompareWithCurrent
            | BranchMenuItem::DiffWithWorkingTree
            | BranchMenuItem::ShowHistory
            | BranchMenuItem::NewWorktreeFrom
            | BranchMenuItem::CopyName
            | BranchMenuItem::LoadingRemotes
            | BranchMenuItem::PushTag
            | BranchMenuItem::PushTagTo(_) => {}
        }
        false
    }

    fn run_tag_menu_item(
        &mut self,
        item: BranchMenuItem,
        tag: String,
        operations: &BranchOperations,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> bool {
        match item {
            BranchMenuItem::Checkout => self.checkout_tag(&tag, window, cx),
            BranchMenuItem::NewBranchFrom => {
                self.create_branch_base = Some(NamedRevision::tag(&tag).reference);
                self.enter_prompt_state(PickerState::CreateBranch, window, cx);
                return true;
            }
            BranchMenuItem::MergeIntoCurrent => {
                // Git prefers the tag if a branch has the same name.
                self.spawn_repo_job(
                    format!("merge {tag}"),
                    move |repo| repo.merge_branch(tag),
                    window,
                    cx,
                );
            }
            BranchMenuItem::Delete => {
                operations.delete_tag(tag, window, cx);
            }
            BranchMenuItem::PushTag => {
                self.open_menu_page(MenuPage::PushTag(tag), window, cx);
                return true;
            }
            BranchMenuItem::PushTagTo(remote) => operations.push_tag(tag, remote, window, cx),
            _ => {}
        }
        false
    }

    fn checkout_tag(&self, tag: &str, window: &mut Window, cx: &mut App) {
        let revision = NamedRevision::tag(tag).reference.to_string();
        self.spawn_repo_job(
            format!("checkout --detach {tag}"),
            move |repo| repo.checkout_revision(revision),
            window,
            cx,
        );
    }

    /// Returns whether the popup should stay open, to ask for the name of a new branch.
    fn checkout_branch(
        &mut self,
        branch: Branch,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> bool {
        if self.has_conflicting_namesake(&branch) {
            self.create_branch_base = Some(self.unambiguous_name(&branch).into());
            self.enter_prompt_state(PickerState::CreateBranch, window, cx);
            return true;
        }
        let Some(repo) = self.repo.clone() else {
            return false;
        };
        cx.spawn(async move |_, cx| {
            repo.update(cx, |repo, _| repo.change_branch(branch.name().to_string()))
                .await??;

            anyhow::Ok(())
        })
        .detach_and_prompt_err("Failed to change branch", window, cx, |_, _, _| None);
        false
    }

    fn delete_at(
        &self,
        idx: usize,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        let Some(Entry::Branch { branch, .. }) = self.matches.get(idx).cloned() else {
            log::error!("Failed to delete entry: wrong entry to delete");
            return;
        };
        self.delete_branch_ref(branch, force, window, cx);
    }

    fn delete_branch_ref(
        &self,
        branch: Branch,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        if branch.is_remote() {
            if let Some(operations) = self.operations() {
                operations.delete_remote_branch(branch.name().to_string(), window, cx);
            }
            return;
        }

        let workspace = self.workspace.clone();

        cx.spawn_in(window, async move |picker, cx| {
            if branch.is_head {
                return Ok(());
            }

            let branch_name = branch.name().to_string();
            let initial_result = repo
                .update(cx, |repo, _| {
                    repo.delete_branch(false, branch_name.clone(), force)
                })
                .await?;

            let (result, attempted_force) = match initial_result {
                Ok(()) => (Ok(()), force),
                Err(error) => {
                    log::error!("Failed to delete branch: {error}");

                    let force_delete_prompt = (!force)
                        .then(|| force_delete_prompt_for_branch_delete_error(&error, branch.name()))
                        .flatten();

                    if let Some(prompt_message) = force_delete_prompt {
                        let answer = cx.update(|window, cx| {
                            window.prompt(
                                PromptLevel::Warning,
                                &prompt_message,
                                None,
                                &["Force Delete", "Cancel"],
                                cx,
                            )
                        })?;

                        if answer.await != Ok(0) {
                            return Ok(());
                        }

                        let retry = repo
                            .update(cx, |repo, _| repo.delete_branch(false, branch_name, true))
                            .await?;

                        if let Err(error) = &retry {
                            log::error!("Failed to force delete branch: {error}");
                        }
                        (retry, true)
                    } else {
                        (Err(error), force)
                    }
                }
            };

            if let Err(error) = result {
                if let Some(workspace) = workspace.upgrade() {
                    cx.update(|_window, cx| {
                        show_error_toast(
                            workspace,
                            delete_branch_command(branch.name(), attempted_force),
                            error,
                            cx,
                        )
                    })?;
                }

                return Ok(());
            }

            picker.update_in(cx, |picker, _, cx| {
                picker.delegate.matches.retain(|entry| {
                    entry
                        .as_branch()
                        .is_none_or(|entry_branch| entry_branch.ref_name != branch.ref_name)
                });
                picker
                    .delegate
                    .all_branches
                    .retain(|entry_branch| entry_branch.ref_name != branch.ref_name);

                if picker.delegate.matches.is_empty() {
                    picker.delegate.selected_index = 0;
                } else if picker.delegate.selected_index >= picker.delegate.matches.len() {
                    picker.delegate.selected_index = picker.delegate.matches.len() - 1;
                }

                picker.delegate.hovered_delete_index = None;

                cx.notify();
            })?;

            anyhow::Ok(())
        })
        .detach();
    }
}

impl BranchListDelegate {
    fn render_tree_entry(
        &self,
        ix: usize,
        selected: bool,
        entry: &Entry,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<AnyElement> {
        let divider_color = cx.theme().colors().border_variant;
        match entry {
            Entry::Section { section, expanded } => {
                let item = ListItem::new(format!("vcs-menu-section-{ix}"))
                    .inset(true)
                    .spacing(ListItemSpacing::Sparse)
                    .toggle_state(selected)
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .child(
                                Icon::new(if *expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .color(Color::Muted)
                                .size(IconSize::Small),
                            )
                            .child(Label::new(section.label()).color(Color::Muted)),
                    );
                Some(
                    v_flex()
                        .w_full()
                        .when(*section == BranchSection::Local && ix > 0, |this| {
                            this.mt_1().pt_1().border_t_1().border_color(divider_color)
                        })
                        .child(item)
                        .into_any_element(),
                )
            }
            Entry::Folder {
                name,
                depth,
                expanded,
                ..
            } => Some(
                ListItem::new(format!("vcs-menu-folder-{ix}"))
                    .inset(true)
                    .spacing(ListItemSpacing::Sparse)
                    .indent_level(*depth)
                    .indent_step_size(px(14.))
                    .toggle_state(selected)
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .child(
                                Icon::new(if *expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .color(Color::Muted)
                                .size(IconSize::Small),
                            )
                            .child(
                                Icon::new(IconName::Folder)
                                    .color(Color::Muted)
                                    .size(IconSize::Small),
                            )
                            .child(Label::new(name.clone()).single_line()),
                    )
                    .into_any_element(),
            ),
            Entry::Tag {
                name,
                positions,
                depth,
            } => Some(
                ListItem::new(format!("vcs-menu-tag-{ix}"))
                    .inset(true)
                    .spacing(ListItemSpacing::Sparse)
                    .indent_level(*depth)
                    .indent_step_size(px(14.))
                    .toggle_state(selected)
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2p5()
                            .child(
                                Icon::new(IconName::Tag)
                                    .color(Color::Muted)
                                    .size(IconSize::Small),
                            )
                            .child(
                                HighlightedLabel::new(name.clone(), positions.clone())
                                    .single_line()
                                    .truncate(),
                            ),
                    )
                    .into_any_element(),
            ),
            Entry::MenuItem {
                item,
                label,
                is_enabled,
                starts_group,
            } => {
                let color = if !is_enabled {
                    Color::Disabled
                } else if *item == BranchMenuItem::Delete {
                    Color::Error
                } else {
                    Color::Default
                };
                let icon_color = if color == Color::Default {
                    Color::Muted
                } else {
                    color
                };
                let row = ListItem::new(format!("vcs-menu-item-{ix}"))
                    .inset(true)
                    .spacing(ListItemSpacing::Sparse)
                    .toggle_state(selected)
                    .disabled(!is_enabled)
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2p5()
                            .child(
                                Icon::new(item.icon())
                                    .color(icon_color)
                                    .size(IconSize::Small),
                            )
                            .child(Label::new(label.clone()).color(color).single_line()),
                    )
                    .when(item.opens_submenu(), |this| {
                        this.end_slot(
                            Icon::new(IconName::ChevronRight)
                                .color(Color::Muted)
                                .size(IconSize::Small),
                        )
                    });
                Some(
                    v_flex()
                        .w_full()
                        .when(*starts_group, |this| {
                            this.mt_1().pt_1().border_t_1().border_color(divider_color)
                        })
                        .child(row)
                        .into_any_element(),
                )
            }
            Entry::PromptValue { value } => {
                let label = match self.state {
                    PickerState::RenameBranch => format!("Rename to \"{value}\""),
                    _ => format!("Checkout \"{value}\""),
                };
                Some(
                    ListItem::new(format!("vcs-menu-prompt-{ix}"))
                        .inset(true)
                        .spacing(ListItemSpacing::Sparse)
                        .toggle_state(selected)
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2p5()
                                .child(
                                    Icon::new(IconName::Check)
                                        .color(Color::Muted)
                                        .size(IconSize::Small),
                                )
                                .child(Label::new(label).single_line().truncate()),
                        )
                        .into_any_element(),
                )
            }
            Entry::Branch {
                branch,
                positions,
                depth,
                label,
            } if self.is_tree_mode() => {
                Some(self.render_tree_branch(ix, selected, branch, positions, *depth, label, cx))
            }
            _ => None,
        }
    }

    fn render_tree_branch(
        &self,
        ix: usize,
        selected: bool,
        branch: &Branch,
        positions: &[usize],
        depth: usize,
        label: &Option<SharedString>,
        cx: &mut Context<Picker<Self>>,
    ) -> AnyElement {
        let is_favorite = self.favorites.contains(branch.name());
        let (icon, icon_color) = if branch.is_head {
            (IconName::GitCurrentBranch, Color::Warning)
        } else if is_favorite {
            (IconName::StarFilled, Color::Warning)
        } else if branch.is_remote() {
            (
                branch
                    .remote_name()
                    .and_then(|remote_name| self.remote_provider_icons.get(remote_name))
                    .copied()
                    .unwrap_or(IconName::Server),
                Color::Muted,
            )
        } else {
            (IconName::GitBranch, Color::Muted)
        };

        let display = label
            .clone()
            .unwrap_or_else(|| branch.name().to_string().into());
        let name_label = HighlightedLabel::new(display, positions.to_vec())
            .single_line()
            .truncate();

        let tracking_status = branch
            .upstream
            .as_ref()
            .filter(|_| !branch.is_remote())
            .and_then(|upstream| match &upstream.tracking {
                git::repository::UpstreamTracking::Tracked(status) => Some(*status),
                git::repository::UpstreamTracking::Gone => None,
            });
        let upstream_name = (!branch.is_remote())
            .then(|| {
                branch.upstream.as_ref().map(|upstream| {
                    upstream
                        .ref_name
                        .strip_prefix("refs/remotes/")
                        .unwrap_or(upstream.ref_name.as_ref())
                        .to_string()
                })
            })
            .flatten();

        let sync_marker = |icon, count: u32, color| {
            h_flex()
                .child(Icon::new(icon).size(IconSize::XSmall).color(color))
                .child(
                    Label::new(count.to_string())
                        .size(LabelSize::Small)
                        .color(color),
                )
        };

        let menu_branch = branch.clone();
        let accent_background = cx.theme().colors().element_selected;

        ListItem::new(format!("vcs-menu-{ix}"))
            .inset(true)
            .spacing(ListItemSpacing::Sparse)
            .indent_level(depth)
            .indent_step_size(px(14.))
            .toggle_state(selected)
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1p5()
                    .child(Icon::new(icon).color(icon_color).size(IconSize::Small))
                    .child(name_label)
                    .when(branch.is_head, |this| {
                        this.child(
                            div().px_1p5().rounded_md().bg(accent_background).child(
                                Label::new("current")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Accent),
                            ),
                        )
                    })
                    .when_some(tracking_status, |this, status| {
                        this.when(status.behind > 0, |this| {
                            this.child(sync_marker(
                                IconName::GitIncoming,
                                status.behind,
                                Color::Accent,
                            ))
                        })
                        .when(status.ahead > 0, |this| {
                            this.child(sync_marker(
                                IconName::GitOutgoing,
                                status.ahead,
                                Color::Success,
                            ))
                        })
                    })
                    .child(div().flex_1())
                    .when_some(upstream_name, |this, upstream_name| {
                        this.child(
                            Label::new(upstream_name)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .single_line(),
                        )
                    })
                    .child(
                        IconButton::new(("branch-menu", ix), IconName::ChevronRight)
                            .icon_size(IconSize::Small)
                            .icon_color(Color::Muted)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.delegate
                                    .open_branch_menu(menu_branch.clone(), window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

fn remote_provider_icons(
    remote_urls: &HashMap<String, String>,
    cx: &App,
) -> HashMap<String, IconName> {
    let Some(provider_registry) = GitHostingProviderRegistry::try_global(cx) else {
        return HashMap::default();
    };

    remote_urls
        .iter()
        .filter_map(|(remote_name, remote_url)| {
            let (provider, _) = parse_git_remote_url(provider_registry.clone(), remote_url)?;
            Some((
                remote_name.clone(),
                ui::git_hosting_provider_icon(provider.name().as_str()),
            ))
        })
        .collect()
}

impl PickerDelegate for BranchListDelegate {
    type ListItem = AnyElement;

    fn name() -> &'static str {
        "branch picker"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        match self.state {
            PickerState::List if self.is_select_only() => "Select a branch…",
            PickerState::List if self.show_actions => "Search branches and actions",
            PickerState::List | PickerState::NewRemote | PickerState::NewBranch => {
                "Switch or type to create a branch…"
            }
            PickerState::CreateBranch => "Enter a name for the new branch…",
            PickerState::BranchMenu => "Filter actions…",
            PickerState::RenameBranch => "Enter a new name for the branch…",
            PickerState::CheckoutRevision => "Enter a tag, branch or commit to check out…",
            PickerState::CreateRemote(_) => "Enter a name for this remote…",
        }
        .into()
    }

    fn no_matches_text(&self, _window: &mut Window, _cx: &mut App) -> Option<SharedString> {
        match self.state {
            PickerState::CreateRemote(_) => {
                Some(SharedString::new_static("Remote name can't be empty"))
            }
            PickerState::CreateBranch => {
                Some(SharedString::new_static("Branch name can't be empty"))
            }
            _ => None,
        }
    }

    fn render_editor(
        &self,
        editor: &Arc<dyn ErasedEditor>,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Div> {
        let show_header_icons = self.is_tree_mode() && matches!(self.state, PickerState::List);
        let editor = editor.as_any().downcast_ref::<Entity<Editor>>().unwrap();
        let editor_start = matches!(self.editor_position(), PickerEditorPosition::Start);
        let editor_bottom = matches!(self.editor_position(), PickerEditorPosition::End);

        let warning_banner = || {
            self.branch_list_error.as_deref().map(|error| {
                let message = format!("Some branches could not be loaded: {error}");
                div().p_1p5().child(
                    Banner::new()
                        .severity(Severity::Warning)
                        .child(div().min_w_0().flex_1().child(Label::new(message))),
                )
            })
        };

        Some(
            v_flex()
                .w_full()
                .min_w_0()
                .when(editor_bottom, |this| {
                    this.child(Divider::horizontal())
                        .when_some(warning_banner(), |this, banner| this.child(banner))
                })
                .child(
                    h_flex()
                        .h_9()
                        .px_2p5()
                        .flex_none()
                        .overflow_hidden()
                        .child(editor.clone())
                        .when(show_header_icons, |this| {
                            this.gap_1().justify_between().child(
                                h_flex()
                                    .gap_0p5()
                                    .child(
                                        IconButton::new("branch-fetch", IconName::GitFetch)
                                            .icon_size(IconSize::Small)
                                            .tooltip(Tooltip::text("Fetch"))
                                            .on_click(cx.listener(|_, _, window, cx| {
                                                cx.emit(DismissEvent);
                                                window.defer(cx, |window, cx| {
                                                    window.dispatch_action(
                                                        git::Fetch.boxed_clone(),
                                                        cx,
                                                    );
                                                });
                                            })),
                                    )
                                    .child(
                                        IconButton::new("branch-settings", IconName::Settings)
                                            .icon_size(IconSize::Small)
                                            .tooltip(Tooltip::text("Git Settings"))
                                            .on_click(cx.listener(|_, _, window, cx| {
                                                cx.emit(DismissEvent);
                                                window.defer(cx, |window, cx| {
                                                    window.dispatch_action(
                                                        zed_actions::OpenSettingsAt {
                                                            path: "git.disable_git".to_string(),
                                                            target: None,
                                                        }
                                                        .boxed_clone(),
                                                        cx,
                                                    );
                                                });
                                            })),
                                    ),
                            )
                        })
                        .when(self.has_filter_menu, |this| {
                            let branch_filter = self.branch_filter;
                            let focus_handle = self.focus_handle.clone();

                            this.gap_1().justify_between().child(
                                PopoverMenu::new("branch-filter-menu")
                                    .with_handle(self.branch_filter_menu_handle.clone())
                                    .trigger_with_tooltip(
                                        self.branch_filter_trigger(),
                                        self.branch_filter_tooltip(),
                                    )
                                    .menu(move |window, cx| {
                                        Some(branch_filter_menu(
                                            branch_filter,
                                            focus_handle.clone(),
                                            window,
                                            cx,
                                        ))
                                    })
                                    .map(|this| {
                                        if editor_bottom {
                                            this.anchor(gpui::Anchor::BottomRight)
                                                .attach(gpui::Anchor::TopRight)
                                                .offset(gpui::Point {
                                                    x: px(0.0),
                                                    y: px(-1.0),
                                                })
                                        } else {
                                            this.anchor(gpui::Anchor::TopRight)
                                                .attach(gpui::Anchor::BottomRight)
                                                .offset(gpui::Point {
                                                    x: px(1.0),
                                                    y: px(1.0),
                                                })
                                        }
                                    }),
                            )
                        }),
                )
                .when(editor_start, |this| {
                    this.child(Divider::horizontal())
                        .when_some(warning_banner(), |this, banner| this.child(banner))
                }),
        )
    }

    fn editor_position(&self) -> PickerEditorPosition {
        if self.is_select_only() {
            return PickerEditorPosition::Start;
        }

        match self.style {
            BranchListStyle::Modal => PickerEditorPosition::Start,
            BranchListStyle::Popover => PickerEditorPosition::End,
        }
    }

    fn render_header(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Option<AnyElement> {
        if matches!(self.state, PickerState::BranchMenu)
            && let Some(page) = self.menu_pages.last()
        {
            return Some(
                div()
                    .pt_1p5()
                    .mb_neg_0p5()
                    .child(ListSubHeader::new(page.revision().name).inset(true))
                    .into_any_element(),
            );
        }
        if self.branch_filter == BranchFilter::All
            || !self
                .matches
                .first()
                .is_some_and(|entry| entry.as_branch().is_some())
        {
            return None;
        }

        Some(
            div()
                .pt_1p5()
                .mb_neg_0p5()
                .child(ListSubHeader::new(self.branch_filter.label()).inset(true))
                .into_any_element(),
        )
    }

    fn has_another_open_menu(&self, window: &Window, cx: &App) -> bool {
        self.branch_filter_menu_handle.is_deployed()
            || self.branch_filter_menu_handle.is_focused(window, cx)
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

    fn can_select(&self, ix: usize, _window: &mut Window, _cx: &mut Context<Picker<Self>>) -> bool {
        self.matches.get(ix).is_none_or(Entry::is_enabled)
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let all_branches = self.all_branches.clone();
        let branch_selection_context = self.is_select_only().then(|| {
            BranchSelectionContext::new(
                self.branch_selection_behavior.selected_branch().cloned(),
                self.repo.as_ref(),
                cx,
            )
        });

        let branch_filter = self.branch_filter;
        let tree_mode = self.is_tree_mode();
        let tags = self.tags.clone();
        let favorites = self.favorites.clone();
        let expanded = self.expanded.clone();
        cx.spawn_in(window, async move |picker, cx| {
            let branch_matches_filter = |branch: &Branch| match branch_filter {
                BranchFilter::All => true,
                BranchFilter::Local => !branch.is_remote(),
                BranchFilter::Remote => branch.is_remote(),
            };

            let mut matches: Vec<Entry> = if query.is_empty() && tree_mode {
                build_tree(&TreeInput {
                    branches: &all_branches,
                    tags: &tags,
                    favorites: &favorites,
                    expanded: &expanded,
                })
                .into_iter()
                .map(Entry::from_tree_row)
                .collect()
            } else if query.is_empty() {
                let mut matches: Vec<Entry> = all_branches
                    .iter()
                    .filter(|branch| branch_matches_filter(branch))
                    .map(|branch| Entry::Branch {
                        branch: branch.clone(),
                        positions: Vec::new(),
                        depth: 0,
                        label: None,
                    })
                    .collect();

                sort_branch_entries(&mut matches, branch_selection_context.as_ref());

                matches
            } else {
                let branches = all_branches
                    .iter()
                    .filter(|branch| branch_matches_filter(branch))
                    .collect::<Vec<_>>();
                let candidates = branches
                    .iter()
                    .enumerate()
                    .map(|(ix, branch)| StringMatchCandidate::new(ix, branch.name()))
                    .collect::<Vec<StringMatchCandidate>>();
                let mut matches: Vec<Entry> = fuzzy_nucleo::match_strings_async(
                    Arc::new(candidates),
                    &query,
                    fuzzy_nucleo::StringMatchOptions {
                        max_results: fuzzy_nucleo::MaxResults::limit::<10_000>(),
                        ..Default::default()
                    },
                    cx.background_executor().clone(),
                )
                .await
                .into_iter()
                .map(|candidate| Entry::Branch {
                    branch: branches[candidate.candidate_id].clone(),
                    positions: candidate.positions,
                    depth: 0,
                    label: None,
                })
                .collect();

                sort_branch_entries(&mut matches, branch_selection_context.as_ref());

                matches
            };
            let tag_matches: Vec<Entry> = if tree_mode && !query.is_empty() {
                let candidates = tags
                    .iter()
                    .enumerate()
                    .map(|(ix, tag)| StringMatchCandidate::new(ix, tag))
                    .collect::<Vec<StringMatchCandidate>>();
                fuzzy_nucleo::match_strings_async(
                    Arc::new(candidates),
                    &query,
                    fuzzy_nucleo::StringMatchOptions {
                        max_results: fuzzy_nucleo::MaxResults::limit::<1_000>(),
                        ..Default::default()
                    },
                    cx.background_executor().clone(),
                )
                .await
                .into_iter()
                .map(|candidate| Entry::Tag {
                    name: tags[candidate.candidate_id].clone(),
                    positions: candidate.positions,
                    depth: 0,
                })
                .collect()
            } else {
                Vec::new()
            };
            let revision_tag_matches: Vec<Entry> = {
                let lowercase_query = query.to_lowercase();
                tags.iter()
                    .filter(|tag| tag.to_lowercase().contains(&lowercase_query))
                    .map(|tag| Entry::Tag {
                        name: tag.clone(),
                        positions: Vec::new(),
                        depth: 0,
                    })
                    .collect()
            };
            matches.extend(tag_matches);
            picker
                .update(cx, |picker, cx| {
                    match picker.delegate.state {
                        PickerState::BranchMenu => {
                            let Some(page) = picker.delegate.menu_pages.last() else {
                                picker.delegate.matches = Vec::new();
                                return;
                            };
                            let mut entries = picker.delegate.menu_entries(page, cx);
                            if !query.is_empty() {
                                let lowercase_query = query.to_lowercase();
                                entries.retain(|entry| {
                                    entry.name().to_lowercase().contains(&lowercase_query)
                                });
                                for entry in &mut entries {
                                    if let Entry::MenuItem { starts_group, .. } = entry {
                                        *starts_group = false;
                                    }
                                }
                            }
                            // The remotes of a tag arrive while its menu is open.
                            let selected_index = picker.delegate.selected_index;
                            let can_stay = picker.delegate.last_query == query
                                && entries.get(selected_index).is_some_and(Entry::is_enabled);
                            if !can_stay {
                                picker.delegate.selected_index =
                                    entries.iter().position(Entry::is_enabled).unwrap_or(0);
                            }
                            picker.delegate.matches = entries;
                            picker.delegate.last_query = query;
                            return;
                        }
                        PickerState::RenameBranch => {
                            let value = query.trim().to_string();
                            picker.delegate.matches = if value.is_empty() {
                                Vec::new()
                            } else {
                                vec![Entry::PromptValue { value }]
                            };
                            picker.delegate.selected_index = 0;
                            picker.delegate.last_query = query;
                            return;
                        }
                        PickerState::CheckoutRevision => {
                            let value = query.trim().to_string();
                            let mut entries = Vec::new();
                            if !value.is_empty() {
                                entries.push(Entry::PromptValue { value });
                            }
                            entries.extend(revision_tag_matches);
                            picker.delegate.matches = entries;
                            picker.delegate.selected_index = 0;
                            picker.delegate.last_query = query;
                            return;
                        }
                        _ => {}
                    }

                    if matches!(picker.delegate.state, PickerState::CreateBranch) {
                        let query = normalize_branch_name(&query);
                        picker.delegate.matches = if query.is_empty() {
                            Vec::new()
                        } else {
                            vec![Entry::NewBranch {
                                name: query.clone(),
                            }]
                        };
                        picker.delegate.selected_index = 0;
                        picker.delegate.last_query = query;
                        return;
                    }

                    if let PickerState::CreateRemote(url) = &picker.delegate.state {
                        let query = normalize_branch_name(&query);
                        if !query.is_empty() {
                            picker.delegate.matches = vec![Entry::NewRemoteName {
                                name: query.clone(),
                                url: url.clone(),
                            }];
                            picker.delegate.selected_index = 0;
                        } else {
                            picker.delegate.matches = Vec::new();
                            picker.delegate.selected_index = 0;
                        }
                        picker.delegate.last_query = query;
                        return;
                    }

                    if !picker.delegate.is_select_only()
                        && !query.is_empty()
                        && !all_branches.iter().any(|branch| branch.name() == query)
                    {
                        let query = normalize_branch_name(&query);
                        let is_url = query.trim_start_matches("git@").parse::<Url>().is_ok();
                        let entry = if is_url {
                            Entry::NewUrl { url: query }
                        } else {
                            Entry::NewBranch { name: query }
                        };
                        // Only transition to NewBranch/NewRemote states when we only show their list item
                        // Otherwise, stay in List state so footer buttons remain visible
                        picker.delegate.state = if matches.is_empty() {
                            if is_url {
                                PickerState::NewRemote
                            } else {
                                PickerState::NewBranch
                            }
                        } else {
                            PickerState::List
                        };
                        matches.push(entry);
                    } else {
                        picker.delegate.state = PickerState::List;
                    }
                    let delegate = &mut picker.delegate;
                    let mut action_count = 0;
                    if delegate.show_actions && !delegate.is_select_only() {
                        let lowercase_query = query.to_lowercase();
                        let actions = BranchAction::ALL
                            .into_iter()
                            .filter(|action| {
                                lowercase_query.is_empty()
                                    || action.label().to_lowercase().contains(&lowercase_query)
                            })
                            .map(Entry::Action)
                            .collect::<Vec<_>>();
                        action_count = if lowercase_query.is_empty() {
                            actions.len()
                        } else {
                            0
                        };
                        matches.splice(0..0, actions);
                    }
                    delegate.matches = matches;
                    if delegate.matches.is_empty() {
                        delegate.selected_index = 0;
                    } else if let Some(key) = delegate.restore_selected_key.take() {
                        delegate.selected_index = delegate
                            .matches
                            .iter()
                            .position(|entry| entry.key().as_ref() == Some(&key))
                            .unwrap_or(action_count);
                    } else if let Some(ref_name) = delegate.restore_selected_branch.take() {
                        delegate.selected_index = delegate
                            .matches
                            .iter()
                            .position(|entry| {
                                entry.as_branch().is_some_and(|branch| {
                                    branch.ref_name == ref_name
                                        || branch.name() == ref_name.as_ref()
                                })
                            })
                            .unwrap_or(action_count);
                    } else if action_count > 0 && delegate.is_tree_mode() {
                        delegate.selected_index = 0;
                    } else if action_count > 0 {
                        delegate.selected_index =
                            core::cmp::min(action_count, delegate.matches.len() - 1);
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
        let Some(entry) = self.matches.get(self.selected_index()).cloned() else {
            return;
        };

        match &entry {
            Entry::Action(BranchAction::NewBranch) => {
                self.start_new_branch(window, cx);
                return;
            }
            Entry::Action(BranchAction::CheckoutRevision) => {
                self.enter_prompt_state(PickerState::CheckoutRevision, window, cx);
                return;
            }
            Entry::Section { section, .. } => {
                self.toggle_expanded(SharedString::new_static(section.key()), window, cx);
                return;
            }
            Entry::Folder { key, .. } => {
                self.toggle_expanded(key.clone(), window, cx);
                return;
            }
            Entry::Tag { name, .. } => {
                if !matches!(self.state, PickerState::CheckoutRevision) {
                    self.open_tag_menu(name.clone(), window, cx);
                    return;
                }
                self.checkout_tag(name, window, cx);
            }
            Entry::MenuItem {
                item, is_enabled, ..
            } => {
                if !is_enabled || self.run_menu_item(item.clone(), window, cx) {
                    return;
                }
            }
            Entry::PromptValue { value } => match self.state {
                PickerState::RenameBranch => {
                    let Some(MenuPage::Branch(target)) = self.menu_pages.last() else {
                        return;
                    };
                    let (old_name, new_name) = (target.name().to_string(), value.clone());
                    self.spawn_repo_job(
                        format!("branch -m {old_name} {new_name}"),
                        move |repo| repo.rename_branch(old_name, new_name),
                        window,
                        cx,
                    );
                }
                PickerState::CheckoutRevision => {
                    let revision = value.clone();
                    self.spawn_repo_job(
                        format!("checkout --detach {revision}"),
                        move |repo| repo.checkout_revision(revision),
                        window,
                        cx,
                    );
                }
                _ => return,
            },
            Entry::Action(action) => {
                if let Some(workspace_action) = action.workspace_action() {
                    window.defer(cx, move |window, cx| {
                        window.dispatch_action(workspace_action, cx);
                    });
                }
            }
            Entry::Branch { branch, .. } => {
                if let BranchSelectionBehavior::Select { on_select, .. } =
                    &self.branch_selection_behavior
                {
                    on_select(branch.clone(), window, cx);
                    cx.emit(DismissEvent);
                    return;
                }

                let current_branch = self.repo.as_ref().map(|repo| {
                    repo.read_with(cx, |repo, _| {
                        repo.branch.as_ref().map(|branch| branch.ref_name.clone())
                    })
                });

                if current_branch
                    .flatten()
                    .is_some_and(|current_branch| current_branch == branch.ref_name)
                {
                    cx.emit(DismissEvent);
                    return;
                }

                if self.checkout_branch(branch.clone(), window, cx) {
                    return;
                }
            }
            Entry::NewUrl { url } => {
                self.state = PickerState::CreateRemote(url.clone().into());
                self.matches = Vec::new();
                self.selected_index = 0;

                cx.defer_in(window, |picker, window, cx| {
                    picker.refresh_placeholder(window, cx);
                    picker.set_query("", window, cx);
                    cx.notify();
                });

                // returning early to prevent dismissing the modal, so a user can enter
                // a remote name first.
                return;
            }
            Entry::NewRemoteName { name, url } => {
                self.create_remote(name.clone(), url.to_string(), window, cx);
            }
            Entry::NewBranch { name } => {
                let from_branch = if secondary {
                    self.default_branch.clone()
                } else {
                    self.create_branch_base.clone()
                };
                self.create_branch(from_branch, name.into(), window, cx);
            }
        }

        cx.emit(DismissEvent);
    }

    fn select_child(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<String> {
        self.open_menu_for_selected(window, cx);
        None
    }

    fn select_parent(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<String> {
        if matches!(
            self.state,
            PickerState::BranchMenu | PickerState::RenameBranch
        ) {
            self.leave_menu_page(window, cx);
        }
        None
    }

    fn dismissed(&mut self, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.menu_pages.clear();
        self.create_branch_base = None;
        self.state = PickerState::List;
        cx.emit(DismissEvent);
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let entry = &self.matches.get(ix)?;

        if let Some(element) = self.render_tree_entry(ix, selected, entry, cx) {
            return Some(element);
        }

        if let Entry::Action(action) = entry {
            let shortcut = action.shortcut_action().map(|shortcut_action| {
                KeyBinding::for_action_in(shortcut_action.as_ref(), &self.focus_handle, cx)
            });
            let item = ListItem::new(format!("vcs-menu-action-{ix}"))
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(
                    h_flex()
                        .w_full()
                        .gap_2p5()
                        .child(
                            Icon::new(action.icon())
                                .color(Color::Muted)
                                .size(IconSize::Small),
                        )
                        .child(Label::new(action.label()).single_line()),
                )
                .end_slot::<AnyElement>(shortcut.map(|shortcut| shortcut.into_any_element()));
            return Some(
                v_flex()
                    .w_full()
                    .when(action.starts_group(), |this| {
                        this.mt_1()
                            .pt_1()
                            .border_t_1()
                            .border_color(cx.theme().colors().border_variant)
                    })
                    .child(item)
                    .into_any_element(),
            );
        }

        let (commit_time, absolute_time, author_name, subject) = entry
            .as_branch()
            .and_then(|branch| {
                branch.most_recent_commit.as_ref().map(|commit| {
                    let subject = commit.subject.clone();
                    let commit_time = OffsetDateTime::from_unix_timestamp(commit.commit_timestamp)
                        .unwrap_or_else(|_| OffsetDateTime::now_utc());
                    let formatted_time = crate::git_timestamp::format_git_date(
                        commit_time,
                        ProjectSettings::get_global(cx).git.branch_picker.date_style,
                        cx,
                    );
                    let absolute_time = crate::git_timestamp::format_git_timestamp(
                        commit_time,
                        time_format::TimestampFormat::EnhancedAbsolute,
                        cx,
                    );
                    let author = commit.author_name.clone();
                    (
                        Some(formatted_time),
                        Some(absolute_time),
                        Some(author),
                        Some(subject),
                    )
                })
            })
            .unwrap_or_else(|| (None, None, None, None));

        let is_head_branch = entry.as_branch().is_some_and(|branch| branch.is_head);
        let is_checked_branch = entry.as_branch().is_some_and(|branch| {
            if self.is_select_only() {
                self.branch_selection_behavior
                    .selected_branch()
                    .is_some_and(|selected_branch| branch_matches_ref(branch, selected_branch))
            } else {
                branch.is_head
            }
        });

        let entry_icon = match entry {
            Entry::Action(action) => action.icon(),
            Entry::NewUrl { .. } | Entry::NewBranch { .. } | Entry::NewRemoteName { .. } => {
                IconName::Plus
            }
            Entry::Branch { branch, .. } => {
                if is_checked_branch {
                    IconName::Check
                } else if branch.is_remote() {
                    branch
                        .remote_name()
                        .and_then(|remote_name| self.remote_provider_icons.get(remote_name))
                        .copied()
                        .unwrap_or(IconName::Server)
                } else {
                    IconName::GitBranch
                }
            }
            _ => IconName::GitBranch,
        };

        let entry_title = match entry {
            Entry::Action(action) => Label::new(action.label()).single_line().into_any_element(),
            Entry::NewUrl { .. } => Label::new("Create Remote Repository")
                .single_line()
                .truncate()
                .into_any_element(),
            Entry::NewBranch { name } => Label::new(format!("Create Branch: \"{name}\"…"))
                .single_line()
                .truncate()
                .into_any_element(),
            Entry::NewRemoteName { name, .. } => Label::new(format!("Create Remote: \"{name}\""))
                .single_line()
                .truncate()
                .into_any_element(),
            Entry::Branch {
                branch, positions, ..
            } => HighlightedLabel::new(branch.name().to_string(), positions.clone())
                .single_line()
                .truncate()
                .into_any_element(),
            _ => Label::new(entry.name().to_string())
                .single_line()
                .into_any_element(),
        };

        let tracking_label = entry
            .as_branch()
            .filter(|branch| !branch.is_remote())
            .and_then(|branch| branch.upstream.as_ref())
            .and_then(|upstream| match &upstream.tracking {
                git::repository::UpstreamTracking::Tracked(status)
                    if status.ahead > 0 || status.behind > 0 =>
                {
                    let mut parts = Vec::new();
                    if status.behind > 0 {
                        parts.push(format!("↙{}", status.behind));
                    }
                    if status.ahead > 0 {
                        parts.push(format!("↗{}", status.ahead));
                    }
                    Some(parts.join(" "))
                }
                _ => None,
            });

        let focus_handle = self.focus_handle.clone();
        let picker = cx.entity();
        let is_new_items = matches!(
            entry,
            Entry::NewUrl { .. } | Entry::NewBranch { .. } | Entry::NewRemoteName { .. }
        );

        let deleted_branch_icon = |entry_ix: usize, is_remote: bool| {
            let picker = picker.clone();
            let focus_handle = focus_handle.clone();
            let force_delete = !is_remote && self.is_force_delete_hovering_index(entry_ix);

            div()
                .id(("delete-hover", entry_ix))
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered {
                        this.delegate.hovered_delete_index = Some(entry_ix);
                    } else if this.delegate.hovered_delete_index == Some(entry_ix) {
                        this.delegate.hovered_delete_index = None;
                    }
                    cx.notify();
                }))
                .child(
                    IconButton::new(("delete", entry_ix), IconName::Trash)
                        .icon_size(IconSize::Small)
                        .when(force_delete, |this| this.icon_color(Color::Error))
                        .tooltip(move |_, cx| {
                            cx.new(|cx| {
                                DeleteBranchTooltip::new(
                                    picker.clone(),
                                    focus_handle.clone(),
                                    entry_ix,
                                    is_remote,
                                    cx,
                                )
                            })
                            .into()
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.delegate.delete_at(
                                entry_ix,
                                this.delegate.modifiers.alt,
                                window,
                                cx,
                            );
                        })),
                )
        };

        let create_from_default_button = self.default_branch.as_ref().map(|default_branch| {
            let tooltip_label: SharedString = format!("Create New From: {default_branch}").into();
            let focus_handle = self.focus_handle.clone();

            IconButton::new("create_from_default", IconName::GitBranchPlus)
                .icon_size(IconSize::Small)
                .tooltip(move |_, cx| {
                    Tooltip::for_action_in(
                        tooltip_label.clone(),
                        &menu::SecondaryConfirm,
                        &focus_handle,
                        cx,
                    )
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    this.delegate.confirm(true, window, cx);
                }))
                .into_any_element()
        });

        let list_item = ListItem::new(format!("vcs-menu-{ix}"))
            .inset(true)
            .spacing(ListItemSpacing::Sparse)
            .toggle_state(selected)
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2p5()
                    .flex_grow_1()
                    .child(
                        Icon::new(entry_icon)
                            .color(if is_checked_branch {
                                Color::Accent
                            } else {
                                Color::Muted
                            })
                            .size(IconSize::Small),
                    )
                    .child(
                        v_flex()
                            .id("info_container")
                            .w_full()
                            .min_w_0()
                            .child(h_flex().gap_1p5().min_w_0().child(entry_title).when_some(
                                tracking_label,
                                |this, label| {
                                    this.child(
                                        Label::new(label)
                                            .size(LabelSize::XSmall)
                                            .color(Color::Accent),
                                    )
                                },
                            ))
                            .child({
                                let message = match entry {
                                    Entry::NewUrl { url } => format!("Based off {url}"),
                                    Entry::NewRemoteName { url, .. } => {
                                        format!("Based off {url}")
                                    }
                                    Entry::NewBranch { .. } => {
                                        if let Some(current_branch) =
                                            self.repo.as_ref().and_then(|repo| {
                                                repo.read(cx).branch.as_ref().map(|b| b.name())
                                            })
                                        {
                                            format!("Based off {}", current_branch)
                                        } else {
                                            "Based off the current branch".to_string()
                                        }
                                    }
                                    _ => String::new(),
                                };

                                if matches!(entry, Entry::Branch { .. }) {
                                    let show_author_name = ProjectSettings::get_global(cx)
                                        .git
                                        .branch_picker
                                        .show_author_name;
                                    let has_author = show_author_name && author_name.is_some();
                                    let has_commit = commit_time.is_some();
                                    let author_for_meta =
                                        if show_author_name { author_name } else { None };

                                    let dot = || {
                                        Label::new("•")
                                            .alpha(0.5)
                                            .color(Color::Muted)
                                            .size(LabelSize::Small)
                                    };

                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .gap_1p5()
                                        .when_some(author_for_meta, |this, author| {
                                            this.child(
                                                Label::new(author)
                                                    .color(Color::Muted)
                                                    .size(LabelSize::Small),
                                            )
                                        })
                                        .when_some(commit_time, |this, time| {
                                            this.when(has_author, |this| this.child(dot())).child(
                                                Label::new(time)
                                                    .color(Color::Muted)
                                                    .size(LabelSize::Small),
                                            )
                                        })
                                        .when_some(subject, |this, subj| {
                                            this.when(has_commit, |this| this.child(dot())).child(
                                                Label::new(subj.to_string())
                                                    .color(Color::Muted)
                                                    .size(LabelSize::Small)
                                                    .truncate()
                                                    .flex_1(),
                                            )
                                        })
                                        .when(!has_commit, |this| {
                                            this.child(
                                                Label::new("No commits found")
                                                    .color(Color::Muted)
                                                    .size(LabelSize::Small),
                                            )
                                        })
                                        .into_any_element()
                                } else {
                                    Label::new(message)
                                        .size(LabelSize::Small)
                                        .color(Color::Muted)
                                        .truncate()
                                        .into_any_element()
                                }
                            })
                            .when_some(
                                entry.as_branch().map(|b| b.name().to_string()),
                                |this, branch_name| {
                                    let absolute_time = absolute_time.clone();
                                    this.tooltip({
                                        let is_head = is_head_branch;
                                        let is_checked = is_checked_branch;
                                        let is_select_only = self.is_select_only();
                                        Tooltip::element(move |_, _| {
                                            v_flex()
                                                .child(Label::new(branch_name.clone()))
                                                .when(is_select_only && is_checked, |this| {
                                                    this.child(
                                                        Label::new("Selected Branch")
                                                            .size(LabelSize::Small)
                                                            .color(Color::Muted),
                                                    )
                                                })
                                                .when(is_head, |this| {
                                                    this.child(
                                                        Label::new("Current Branch")
                                                            .size(LabelSize::Small)
                                                            .color(Color::Muted),
                                                    )
                                                })
                                                .when_some(absolute_time.clone(), |this, time| {
                                                    this.child(
                                                        Label::new(time)
                                                            .size(LabelSize::Small)
                                                            .color(Color::Muted),
                                                    )
                                                })
                                                .into_any_element()
                                        })
                                    })
                                },
                            ),
                    ),
            )
            .when(
                !self.is_select_only() && !is_new_items && !is_head_branch,
                |this| {
                    let is_remote = entry.as_branch().is_some_and(|branch| branch.is_remote());
                    this.end_slot(deleted_branch_icon(ix, is_remote))
                        .show_end_slot_on_hover()
                },
            )
            .when_some(
                if is_new_items {
                    create_from_default_button
                } else {
                    None
                },
                |this, create_from_default_button| {
                    this.end_slot(create_from_default_button)
                        .show_end_slot_on_hover()
                },
            );

        let section_header = (self.branch_filter == BranchFilter::All)
            .then(|| entry.as_branch())
            .flatten()
            .and_then(|branch| {
                let starts_section = ix == 0
                    || self.matches[ix - 1]
                        .as_branch()
                        .is_none_or(|previous_branch| {
                            previous_branch.is_remote() != branch.is_remote()
                        });
                starts_section.then(|| {
                    if branch.is_remote() {
                        ("Remote Branches", ix != 0)
                    } else {
                        ("Local Branches", false)
                    }
                })
            });

        Some(
            v_flex()
                .w_full()
                .when_some(section_header, |this, (section_header, show_divider)| {
                    this.pt_1p5()
                        .when(show_divider, |this| {
                            this.mt_1()
                                .border_t_1()
                                .border_color(cx.theme().colors().border_variant)
                        })
                        .child(ListSubHeader::new(section_header).inset(true))
                })
                .child(list_item)
                .into_any_element(),
        )
    }

    fn render_footer(&self, _: &mut Window, cx: &mut Context<Picker<Self>>) -> Option<AnyElement> {
        if self.is_select_only()
            || !self.show_footer
            || self.editor_position() == PickerEditorPosition::End
        {
            return None;
        }
        let focus_handle = self.focus_handle.clone();

        let footer_container = || {
            h_flex()
                .w_full()
                .p_1p5()
                .border_t_1()
                .border_color(cx.theme().colors().border_variant)
        };

        match self.state {
            PickerState::List => {
                let selected_entry = self.matches.get(self.selected_index);

                let branch_from_default_button = self
                    .default_branch
                    .as_ref()
                    .filter(|_| matches!(selected_entry, Some(Entry::NewBranch { .. })))
                    .map(|default_branch| {
                        let button_label = format!("Create New From: {default_branch}");

                        Button::new("branch-from-default", button_label)
                            .key_binding(
                                KeyBinding::for_action_in(
                                    &menu::SecondaryConfirm,
                                    &focus_handle,
                                    cx,
                                )
                                .map(|kb| kb.size(rems_from_px(12_f32))),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.delegate.confirm(true, window, cx);
                            }))
                    });

                let selected_branch = selected_entry.and_then(|entry| entry.as_branch());
                let delete_label = if selected_branch.is_some_and(|branch| branch.is_remote()) {
                    "Delete Local Tracking Branch"
                } else {
                    "Delete"
                };

                let delete_and_select_btns = h_flex()
                    .gap_1()
                    .when(
                        !selected_branch.is_some_and(|branch| branch.is_head),
                        |this| {
                            this.child(
                                Button::new("delete-branch", delete_label)
                                    .key_binding(
                                        KeyBinding::for_action_in(
                                            &branch_picker::DeleteBranch,
                                            &focus_handle,
                                            cx,
                                        )
                                        .map(|kb| kb.size(rems_from_px(12_f32))),
                                    )
                                    .on_click(|_, window, cx| {
                                        window.dispatch_action(
                                            branch_picker::DeleteBranch.boxed_clone(),
                                            cx,
                                        );
                                    }),
                            )
                        },
                    )
                    .child(
                        Button::new("switch_branch", "Switch")
                            .key_binding(
                                KeyBinding::for_action_in(&menu::Confirm, &focus_handle, cx)
                                    .map(|kb| kb.size(rems_from_px(12_f32))),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.delegate.confirm(false, window, cx);
                            })),
                    );

                Some(
                    footer_container()
                        .justify_end()
                        .map(|this| match branch_from_default_button {
                            Some(button) => this.child(button).child(
                                Button::new("create", "Create")
                                    .key_binding(
                                        KeyBinding::for_action_in(
                                            &menu::Confirm,
                                            &focus_handle,
                                            cx,
                                        )
                                        .map(|kb| kb.size(rems_from_px(12_f32))),
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.delegate.confirm(false, window, cx);
                                    })),
                            ),
                            None => this.child(delete_and_select_btns),
                        })
                        .into_any_element(),
                )
            }
            PickerState::NewBranch => {
                let branch_from_default_button =
                    self.default_branch.as_ref().map(|default_branch| {
                        let button_label = format!("Create New From: {default_branch}");

                        Button::new("branch-from-default", button_label)
                            .key_binding(
                                KeyBinding::for_action_in(
                                    &menu::SecondaryConfirm,
                                    &focus_handle,
                                    cx,
                                )
                                .map(|kb| kb.size(rems_from_px(12_f32))),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.delegate.confirm(true, window, cx);
                            }))
                    });

                Some(
                    footer_container()
                        .gap_1()
                        .justify_end()
                        .when_some(branch_from_default_button, |this, button| {
                            this.child(button)
                        })
                        .child(
                            Button::new("create-new-branch", "Create")
                                .key_binding(
                                    KeyBinding::for_action_in(&menu::Confirm, &focus_handle, cx)
                                        .map(|kb| kb.size(rems_from_px(12_f32))),
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.delegate.confirm(false, window, cx);
                                })),
                        )
                        .into_any_element(),
                )
            }
            PickerState::CreateRemote(_) => Some(
                footer_container()
                    .justify_end()
                    .child(
                        Button::new("confirm-create-remote", "Confirm")
                            .key_binding(
                                KeyBinding::for_action_in(&menu::Confirm, &focus_handle, cx)
                                    .map(|kb| kb.size(rems_from_px(12_f32))),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.delegate.confirm(false, window, cx);
                            }))
                            .disabled(self.last_query.is_empty()),
                    )
                    .into_any_element(),
            ),
            PickerState::NewRemote
            | PickerState::CreateBranch
            | PickerState::BranchMenu
            | PickerState::RenameBranch
            | PickerState::CheckoutRevision => None,
        }
    }
}

#[cfg(test)]
impl BranchListDelegate {
    pub(crate) fn entry_names(&self) -> Vec<String> {
        self.matches
            .iter()
            .map(|entry| entry.name().to_string())
            .collect()
    }

    pub(crate) fn open_menu_of(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        let branch = self
            .all_branches
            .iter()
            .find(|branch| branch.name() == name)
            .cloned()
            .unwrap_or_else(|| panic!("no branch {name}"));
        self.open_branch_menu(branch, window, cx);
    }

    pub(crate) fn choose(
        &mut self,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        let index = self
            .matches
            .iter()
            .position(|entry| entry.name() == label)
            .unwrap_or_else(|| panic!("no entry {label}"));
        self.selected_index = index;
        self.confirm(false, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use git::repository::{
        CommitSummary, Remote, Upstream, UpstreamTracking, UpstreamTrackingStatus,
    };
    use gpui::{AppContext, TestAppContext, VisualTestContext};
    use project::{FakeFs, Project};
    use rand::{Rng, rngs::StdRng};
    use serde_json::json;
    use settings::SettingsStore;
    use util::path;
    use workspace::MultiWorkspace;

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
    }

    fn create_test_branch(
        name: &str,
        is_head: bool,
        remote_name: Option<&str>,
        timestamp: Option<i64>,
    ) -> Branch {
        create_test_branch_with_upstream(name, is_head, remote_name, timestamp, None)
    }

    fn create_test_branch_with_upstream(
        name: &str,
        is_head: bool,
        remote_name: Option<&str>,
        timestamp: Option<i64>,
        upstream_ref_name: Option<&str>,
    ) -> Branch {
        let ref_name = match remote_name {
            Some(remote_name) => format!("refs/remotes/{remote_name}/{name}"),
            None => format!("refs/heads/{name}"),
        };

        Branch {
            is_head,
            ref_name: ref_name.into(),
            upstream: upstream_ref_name.map(|ref_name| Upstream {
                ref_name: ref_name.into(),
                tracking: UpstreamTracking::Tracked(UpstreamTrackingStatus {
                    ahead: 0,
                    behind: 0,
                }),
            }),
            most_recent_commit: timestamp.map(|ts| CommitSummary {
                sha: "abc123".into(),
                commit_timestamp: ts,
                author_name: "Test Author".into(),
                subject: "Test commit".into(),
                has_parent: true,
            }),
        }
    }

    fn create_test_branches() -> Vec<Branch> {
        vec![
            create_test_branch("main", true, None, Some(1000)),
            create_test_branch("feature-auth", false, None, Some(900)),
            create_test_branch("feature-ui", false, None, Some(800)),
            create_test_branch("develop", false, None, Some(700)),
        ]
    }

    #[test]
    fn test_select_branch_shows_tracked_remotes_and_prioritizes_active_remote_branches() {
        let selected_branch = SharedString::from("origin/main");
        let branches: Arc<[Branch]> = Arc::from([
            create_test_branch_with_upstream(
                "feature",
                true,
                None,
                Some(1200),
                Some("refs/remotes/origin/feature"),
            ),
            create_test_branch_with_upstream(
                "main",
                false,
                None,
                Some(1100),
                Some("refs/remotes/origin/main"),
            ),
            create_test_branch("main", false, Some("origin"), Some(1000)),
            create_test_branch("feature", false, Some("origin"), Some(900)),
            create_test_branch("topic", false, Some("origin"), Some(850)),
            create_test_branch("main", false, Some("fork"), Some(800)),
        ]);

        let checkout_branches = process_branches(&branches, true);
        assert!(
            checkout_branches
                .iter()
                .all(|branch| branch.name() != "origin/main" && branch.name() != "origin/feature"),
            "remote branches tracked by a local branch should be collapsed when checking out"
        );

        let processed_branches = process_branches(&branches, false);
        assert_eq!(
            processed_branches.len(),
            branches.len(),
            "no branches should be filtered out when selecting a branch"
        );
        assert!(
            processed_branches
                .iter()
                .any(|branch| branch.name() == "origin/main"),
            "remote branches should be selectable even when a local branch tracks them"
        );

        let mut entries = processed_branches
            .into_iter()
            .map(|branch| Entry::Branch {
                branch,
                positions: Vec::new(),
                depth: 0,
                label: None,
            })
            .collect::<Vec<_>>();
        let selection_context = BranchSelectionContext {
            selected_branch: Some(selected_branch),
            active_branch_ref_name: Some("refs/heads/feature".into()),
            active_branch_upstream_ref_name: Some("refs/remotes/origin/feature".into()),
            active_branch_remote_name: Some("origin".into()),
        };

        sort_branch_entries(&mut entries, Some(&selection_context));

        let ordered_branch_names = entries.iter().map(Entry::name).collect::<Vec<_>>();
        assert_eq!(ordered_branch_names.first(), Some(&"origin/main"));
        assert!(
            entries
                .windows(2)
                .filter(|entries| {
                    entries[0].as_branch().map(Branch::is_remote)
                        != entries[1].as_branch().map(Branch::is_remote)
                })
                .count()
                <= 1,
            "local and remote branches should each form a contiguous section"
        );
        assert!(
            ordered_branch_names
                .iter()
                .position(|name| *name == "origin/topic")
                < ordered_branch_names
                    .iter()
                    .position(|name| *name == "fork/main"),
            "branches on the active branch's remote should be prioritized within their section"
        );
    }

    async fn init_branch_list_test(
        repository: Option<Entity<Repository>>,
        branches: Vec<Branch>,
        cx: &mut TestAppContext,
    ) -> (Entity<BranchList>, VisualTestContext) {
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;

        let window_handle =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = window_handle
            .read_with(cx, |mw, _| mw.workspace().clone())
            .unwrap();

        let branch_list = window_handle
            .update(cx, |_multi_workspace, window, cx| {
                cx.new(|cx| {
                    let mut delegate = BranchListDelegate::new(
                        workspace.downgrade(),
                        repository,
                        BranchListStyle::Modal,
                        BranchSelectionBehavior::Checkout,
                        cx,
                    );
                    delegate.all_branches = branches;
                    let picker = cx.new(|cx| Picker::uniform_list(delegate, window, cx));
                    let picker_focus_handle = picker.focus_handle(cx);
                    picker.update(cx, |picker, _| {
                        picker.delegate.focus_handle = picker_focus_handle.clone();
                    });

                    let _subscription = cx.subscribe(&picker, |_, _, _, cx| {
                        cx.emit(DismissEvent);
                    });

                    BranchList {
                        picker,
                        picker_focus_handle,
                        _subscriptions: vec![_subscription],
                        _load_default_branch: None,
                        _load_remote_provider_icons: None,
                        embedded: false,
                    }
                })
            })
            .unwrap();

        let cx = VisualTestContext::from_window(window_handle.into(), cx);

        (branch_list, cx)
    }

    async fn init_fake_repository_with_fs(
        cx: &mut TestAppContext,
    ) -> (Arc<FakeFs>, Entity<Project>, Entity<Repository>) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/dir"),
            json!({
                ".git": {},
                "file.txt": "buffer_text".to_string()
            }),
        )
        .await;
        fs.set_head_for_repo(
            path!("/dir/.git").as_ref(),
            &[("file.txt", "test".to_string())],
            "deadbeef",
        );
        fs.set_index_for_repo(
            path!("/dir/.git").as_ref(),
            &[("file.txt", "index_text".to_string())],
        );

        let project = Project::test(fs.clone(), [path!("/dir").as_ref()], cx).await;
        let repository = cx.read(|cx| project.read(cx).active_repository(cx));

        (fs, project, repository.unwrap())
    }

    async fn init_fake_repository(
        cx: &mut TestAppContext,
    ) -> (Entity<Project>, Entity<Repository>) {
        let (_, project, repository) = init_fake_repository_with_fs(cx).await;
        (project, repository)
    }

    #[gpui::test]
    async fn test_update_branch_matches_with_query(cx: &mut TestAppContext) {
        init_test(cx);

        let branches = create_test_branches();
        let (branch_list, mut ctx) = init_branch_list_test(None, branches, cx).await;
        let cx = &mut ctx;

        branch_list
            .update_in(cx, |branch_list, window, cx| {
                let query = "feature".to_string();
                branch_list.picker.update(cx, |picker, cx| {
                    picker.delegate.update_matches(query, window, cx)
                })
            })
            .await;
        cx.run_until_parked();

        branch_list.update(cx, |branch_list, cx| {
            branch_list.picker.update(cx, |picker, _cx| {
                // Should have 2 existing branches + 1 "create new branch" entry = 3 total
                assert_eq!(picker.delegate.matches.len(), 3);
                assert!(
                    picker
                        .delegate
                        .matches
                        .iter()
                        .any(|m| m.name() == "feature-auth")
                );
                assert!(
                    picker
                        .delegate
                        .matches
                        .iter()
                        .any(|m| m.name() == "feature-ui")
                );
                // Verify the last entry is the "create new branch" option
                let last_match = picker.delegate.matches.last().unwrap();
                assert!(last_match.is_new_branch());
            })
        });

        for branch_filter in [BranchFilter::Local, BranchFilter::Remote] {
            branch_list
                .update_in(cx, |branch_list, window, cx| {
                    branch_list.picker.update(cx, |picker, cx| {
                        picker.delegate.branch_filter = branch_filter;
                        picker
                            .delegate
                            .update_matches(String::from("missing-branch"), window, cx)
                    })
                })
                .await;
            cx.run_until_parked();

            branch_list.update_in(cx, |branch_list, window, cx| {
                branch_list.picker.update(cx, |picker, cx| {
                    assert!(
                        picker.delegate.render_header(window, cx).is_none(),
                        "create-only results should not be shown under a branch section header"
                    );
                    assert!(matches!(
                        picker.delegate.matches.as_slice(),
                        [Entry::NewBranch { .. }]
                    ));
                })
            });
        }

        branch_list
            .update_in(cx, |branch_list, window, cx| {
                branch_list.picker.update(cx, |picker, cx| {
                    picker.delegate.branch_filter = BranchFilter::Remote;
                    picker
                        .delegate
                        .update_matches(String::from("feature-ui"), window, cx)
                })
            })
            .await;
        cx.run_until_parked();

        branch_list.update(cx, |branch_list, cx| {
            branch_list.picker.update(cx, |picker, _cx| {
                assert!(
                    picker.delegate.matches.is_empty(),
                    "an exact branch hidden by the active filter should not be offered for creation"
                );
            })
        });

        branch_list
            .update_in(cx, |branch_list, window, cx| {
                branch_list.picker.update(cx, |picker, cx| {
                    picker
                        .delegate
                        .update_matches(String::from("feature-u"), window, cx)
                })
            })
            .await;
        cx.run_until_parked();

        branch_list.update(cx, |branch_list, cx| {
            branch_list.picker.update(cx, |picker, _cx| {
                assert!(matches!(
                    picker.delegate.matches.as_slice(),
                    [Entry::NewBranch { .. }]
                ));
            })
        });
    }

    async fn update_branch_list_matches_with_empty_query(
        branch_list: &Entity<BranchList>,
        cx: &mut VisualTestContext,
    ) {
        branch_list
            .update_in(cx, |branch_list, window, cx| {
                branch_list.picker.update(cx, |picker, cx| {
                    picker.delegate.update_matches(String::new(), window, cx)
                })
            })
            .await;
        cx.run_until_parked();
    }

    /// One line for each entry: `| ` starts a group and `-` marks what is disabled.
    fn describe_menu(entries: Vec<Entry>) -> Vec<String> {
        entries
            .into_iter()
            .map(|entry| match entry {
                Entry::MenuItem {
                    label,
                    is_enabled,
                    starts_group,
                    ..
                } => format!(
                    "{}{}{label}",
                    if starts_group { "| " } else { "" },
                    if is_enabled { "" } else { "-" }
                ),
                other => panic!("not an entry of a menu: {other:?}"),
            })
            .collect()
    }

    fn tracking_branch(name: &str, is_head: bool) -> Branch {
        let mut branch = create_test_branch(name, is_head, None, None);
        branch.upstream = Some(Upstream {
            ref_name: format!("refs/remotes/origin/{name}").into(),
            tracking: UpstreamTracking::Gone,
        });
        branch
    }

    #[test]
    fn test_menu_of_the_current_branch() {
        let context = BranchMenuContext {
            current: Some("main".to_string()),
            is_favorite: true,
            has_tracked_branch: true,
            ..Default::default()
        };
        assert_eq!(
            describe_menu(branch_menu_items(&tracking_branch("main", true), &context)),
            [
                "New Branch from 'main'…",
                "New Worktree from 'main'…",
                "| Show Diff with Working Tree",
                "| Update",
                "Push…",
                "Tracked Branch 'origin/main'",
                "| Rename…",
                "Copy Branch Name",
                "Remove from Favorites",
                "Show History",
            ]
        );
    }

    #[test]
    fn test_menu_of_another_branch() {
        let mut context = BranchMenuContext {
            current: Some("main".to_string()),
            ..Default::default()
        };
        let expected = [
            "Checkout",
            "-Checkout and Update",
            "New Branch from 'work'…",
            "New Worktree from 'work'…",
            "Checkout and Rebase onto 'main'",
            "| Compare with 'main'",
            "Show Diff with Working Tree",
            "Show History",
            "| Rebase 'main' onto 'work'",
            "Merge 'work' into 'main'",
            "| -Update",
            "Push…",
            "| Rename…",
            "Copy Branch Name",
            "Add to Favorites",
            "Delete",
        ];
        let untracked = create_test_branch("work", false, None, None);
        assert_eq!(
            describe_menu(branch_menu_items(&untracked, &context)),
            expected
        );
        context.is_remote_busy = true;
        let tracking = tracking_branch("work", false);
        assert_eq!(
            describe_menu(branch_menu_items(&tracking, &context)),
            expected
        );
        context.is_remote_busy = false;
        context.is_in_other_worktree = true;
        assert_eq!(
            describe_menu(branch_menu_items(&tracking, &context))[..6],
            [
                "Checkout",
                "-Checkout and Update",
                "Open Existing Worktree",
                "New Branch from 'work'…",
                "New Worktree from 'work'…",
                "-Checkout and Rebase onto 'main'",
            ]
        );
    }

    #[test]
    fn test_menu_of_a_remote_branch_without_a_current_one() {
        let context = BranchMenuContext {
            head_commit: Some("0123456789abcdef".to_string()),
            ..Default::default()
        };
        let branch = create_test_branch("work", false, Some("origin"), None);
        assert_eq!(
            describe_menu(branch_menu_items(&branch, &context)),
            [
                "Checkout",
                "New Branch from 'origin/work'…",
                "New Worktree from 'origin/work'…",
                "Checkout and Rebase onto '01234567'",
                "| Compare with 'HEAD'",
                "Show Diff with Working Tree",
                "Show History",
                "| -Rebase 'HEAD' onto 'origin/work'",
                "Merge 'origin/work' into 'HEAD'",
                "Pull into '01234567' Using Rebase",
                "Pull into '01234567' Using Merge",
                "| Copy Branch Name",
                "Add to Favorites",
                "Delete",
            ]
        );
    }

    #[test]
    fn test_menu_of_a_tag() {
        let pushes = |remotes: Option<&[SharedString]>| {
            describe_menu(tag_menu_items("v1", remotes)).split_off(8)
        };
        assert_eq!(pushes(None), ["| -Loading…"]);
        assert!(pushes(Some(&[])).is_empty());
        let remotes = ["a", "b", "c", "d", "e", "f"].map(SharedString::new_static);
        assert_eq!(pushes(Some(&remotes[..2])), ["| Push to a", "Push to b"]);
        assert_eq!(pushes(Some(&remotes)), ["| Push Tag"]);
    }

    #[gpui::test]
    async fn test_tree_rows_and_branch_menu_operations(cx: &mut TestAppContext) {
        init_test(cx);
        let (fs, _project, repository) = init_fake_repository_with_fs(cx).await;
        fs.with_git_state(path!("/dir/.git").as_ref(), true, |state| {
            state.branches.insert("main".to_string());
            state.branches.insert("feat/ui".to_string());
            state.current_branch_name = Some("main".to_string());
            state.tags = vec!["v1.0".to_string()];
        })
        .unwrap();
        cx.run_until_parked();

        let branches = vec![
            create_test_branch("main", true, None, Some(1000)),
            create_test_branch("feat/ui", false, None, Some(900)),
        ];
        let (branch_list, mut ctx) = init_branch_list_test(repository.into(), branches, cx).await;
        let cx = &mut ctx;
        branch_list.update(cx, |branch_list, cx| {
            branch_list.picker.update(cx, |picker, _| {
                picker.delegate.show_actions = true;
                picker.delegate.tags = vec!["v1.0".to_string()];
                picker.delegate.favorites = ["main".to_string()].into_iter().collect();
            })
        });
        update_branch_list_matches_with_empty_query(&branch_list, cx).await;

        let described = branch_list.read_with(cx, |branch_list, cx| {
            branch_list
                .picker
                .read(cx)
                .delegate
                .matches
                .iter()
                .map(|entry| match entry {
                    Entry::Section { section, .. } => format!("section {}", section.label()),
                    Entry::Folder { name, .. } => format!("folder {name}"),
                    Entry::Branch { label, branch, .. } => format!(
                        "branch {}",
                        label
                            .clone()
                            .unwrap_or_else(|| branch.name().to_string().into())
                    ),
                    Entry::Action(_) => "action".to_string(),
                    other => other.name().to_string(),
                })
                .filter(|row| row != "action")
                .collect::<Vec<_>>()
        });
        assert_eq!(
            described,
            vec![
                "section Local",
                "branch main",
                "folder feat",
                "section Remote",
                "section Tags"
            ]
        );

        let open_menu = |cx: &mut VisualTestContext| {
            branch_list.update_in(cx, |branch_list, window, cx| {
                branch_list.picker.update(cx, |picker, cx| {
                    let target = picker
                        .delegate
                        .all_branches
                        .iter()
                        .find(|branch| branch.name() == "feat/ui")
                        .cloned()
                        .unwrap();
                    picker.delegate.open_branch_menu(target, window, cx);
                })
            });
            cx.run_until_parked();
        };
        let confirm_item = |cx: &mut VisualTestContext, label_prefix: &str| {
            let index = branch_list.read_with(cx, |branch_list, cx| {
                branch_list
                    .picker
                    .read(cx)
                    .delegate
                    .matches
                    .iter()
                    .position(|entry| entry.name().starts_with(label_prefix))
            });
            let index =
                index.unwrap_or_else(|| panic!("no menu item starting with {label_prefix}"));
            branch_list.update_in(cx, |branch_list, window, cx| {
                branch_list.picker.update(cx, |picker, cx| {
                    picker.delegate.set_selected_index(index, window, cx);
                    picker.delegate.confirm(false, window, cx);
                })
            });
            cx.run_until_parked();
        };

        open_menu(cx);
        confirm_item(cx, "Merge 'feat/ui' into 'main'");
        open_menu(cx);
        confirm_item(cx, "Rebase 'main' onto 'feat/ui'");
        fs.with_git_state(path!("/dir/.git").as_ref(), false, |state| {
            assert_eq!(state.merged_branches, vec!["feat/ui".to_string()]);
            assert_eq!(state.rebase_bases, vec!["feat/ui".to_string()]);
        })
        .unwrap();

        branch_list.update_in(cx, |branch_list, window, cx| {
            branch_list.picker.update(cx, |picker, cx| {
                picker.delegate.state = PickerState::CheckoutRevision;
                picker.delegate.matches = vec![Entry::Tag {
                    name: "v1.0".to_string(),
                    positions: Vec::new(),
                    depth: 0,
                }];
                picker.delegate.set_selected_index(0, window, cx);
                picker.delegate.confirm(false, window, cx);
            })
        });
        cx.run_until_parked();
        fs.with_git_state(path!("/dir/.git").as_ref(), false, |state| {
            assert_eq!(state.detached_revision.as_deref(), Some("refs/tags/v1.0"));
            assert_eq!(state.current_branch_name, None);
        })
        .unwrap();
    }

    #[gpui::test]
    async fn test_delete_branch(cx: &mut TestAppContext) {
        init_test(cx);
        let (_project, repository) = init_fake_repository(cx).await;

        let branches = create_test_branches();

        let branch_names = branches
            .iter()
            .map(|branch| branch.name().to_string())
            .collect::<Vec<String>>();
        let repo = repository.clone();
        cx.spawn(async move |mut cx| {
            for branch in branch_names {
                repo.update(&mut cx, |repo, _| repo.create_branch(branch, None))
                    .await
                    .unwrap()
                    .unwrap();
            }
        })
        .await;
        cx.run_until_parked();

        let (branch_list, mut ctx) = init_branch_list_test(repository.into(), branches, cx).await;
        let cx = &mut ctx;

        update_branch_list_matches_with_empty_query(&branch_list, cx).await;

        let branch_to_delete = branch_list.update_in(cx, |branch_list, window, cx| {
            branch_list.picker.update(cx, |picker, cx| {
                assert_eq!(picker.delegate.matches.len(), 4);
                let branch_to_delete = picker.delegate.matches.get(1).unwrap().name().to_string();
                picker.delegate.delete_at(1, false, window, cx);
                branch_to_delete
            })
        });
        cx.run_until_parked();

        let expected_branches = ["main", "feature-auth", "feature-ui", "develop"]
            .into_iter()
            .filter(|name| name != &branch_to_delete)
            .collect::<HashSet<_>>();
        let repo_branches = branch_list
            .update(cx, |branch_list, cx| {
                branch_list.picker.update(cx, |picker, cx| {
                    picker
                        .delegate
                        .repo
                        .as_ref()
                        .unwrap()
                        .update(cx, |repo, _cx| repo.branches())
                })
            })
            .await
            .unwrap()
            .unwrap()
            .branches;
        let repo_branches = repo_branches
            .iter()
            .map(|b| b.name())
            .collect::<HashSet<_>>();
        assert_eq!(&repo_branches, &expected_branches);

        branch_list.update(cx, move |branch_list, cx| {
            branch_list.picker.update(cx, move |picker, _cx| {
                assert_eq!(picker.delegate.matches.len(), 3);
                let branches = picker
                    .delegate
                    .matches
                    .iter()
                    .map(|be| be.name())
                    .collect::<HashSet<_>>();
                assert_eq!(branches, expected_branches);
            })
        });
    }

    #[gpui::test]
    async fn test_delete_unmerged_branch_prompts_for_force_delete(cx: &mut TestAppContext) {
        init_test(cx);
        let (fs, _project, repository) = init_fake_repository_with_fs(cx).await;

        let branches = create_test_branches();
        let branch_names = branches
            .iter()
            .map(|branch| branch.name().to_string())
            .collect::<Vec<String>>();
        let repo = repository.clone();
        cx.spawn(async move |mut cx| {
            for branch in branch_names {
                repo.update(&mut cx, |repo, _| repo.create_branch(branch, None))
                    .await
                    .unwrap()
                    .unwrap();
            }
        })
        .await;
        cx.run_until_parked();

        let branch_to_delete = "feature-auth";
        fs.with_git_state(path!("/dir/.git").as_ref(), true, |state| {
            state
                .branches_requiring_force_delete
                .insert(branch_to_delete.to_string());
        })
        .expect("failed to mark test branch as requiring force delete");

        let (branch_list, mut ctx) = init_branch_list_test(repository.into(), branches, cx).await;
        let cx = &mut ctx;
        update_branch_list_matches_with_empty_query(&branch_list, cx).await;

        branch_list.update_in(cx, |branch_list, window, cx| {
            branch_list.picker.update(cx, |picker, cx| {
                let branch_index = picker
                    .delegate
                    .matches
                    .iter()
                    .position(|entry| entry.name() == branch_to_delete)
                    .unwrap();
                picker.delegate.delete_at(branch_index, false, window, cx);
            })
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());

        cx.simulate_prompt_answer("Force Delete");
        cx.run_until_parked();

        let repo_branches = branch_list
            .update(cx, |branch_list, cx| {
                branch_list.picker.update(cx, |picker, cx| {
                    picker
                        .delegate
                        .repo
                        .as_ref()
                        .unwrap()
                        .update(cx, |repo, _cx| repo.branches())
                })
            })
            .await
            .unwrap()
            .unwrap()
            .branches;
        assert!(
            repo_branches
                .iter()
                .all(|branch| branch.name() != branch_to_delete)
        );
    }

    #[gpui::test]
    async fn test_delete_unmerged_branch_cancel_keeps_branch(cx: &mut TestAppContext) {
        init_test(cx);
        let (fs, _project, repository) = init_fake_repository_with_fs(cx).await;

        let branches = create_test_branches();
        let branch_names = branches
            .iter()
            .map(|branch| branch.name().to_string())
            .collect::<Vec<String>>();
        let repo = repository.clone();
        cx.spawn(async move |mut cx| {
            for branch in branch_names {
                repo.update(&mut cx, |repo, _| repo.create_branch(branch, None))
                    .await
                    .unwrap()
                    .unwrap();
            }
        })
        .await;
        cx.run_until_parked();

        let branch_to_delete = "feature-auth";
        fs.with_git_state(path!("/dir/.git").as_ref(), true, |state| {
            state
                .branches_requiring_force_delete
                .insert(branch_to_delete.to_string());
        })
        .expect("failed to mark test branch as requiring force delete");

        let (branch_list, mut ctx) = init_branch_list_test(repository.into(), branches, cx).await;
        let cx = &mut ctx;
        update_branch_list_matches_with_empty_query(&branch_list, cx).await;

        let initial_match_count = branch_list.update(cx, |branch_list, cx| {
            branch_list
                .picker
                .update(cx, |picker, _| picker.delegate.matches.len())
        });

        branch_list.update_in(cx, |branch_list, window, cx| {
            branch_list.picker.update(cx, |picker, cx| {
                let branch_index = picker
                    .delegate
                    .matches
                    .iter()
                    .position(|entry| entry.name() == branch_to_delete)
                    .unwrap();
                picker.delegate.delete_at(branch_index, false, window, cx);
            })
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());

        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());

        let repo_branches = branch_list
            .update(cx, |branch_list, cx| {
                branch_list.picker.update(cx, |picker, cx| {
                    picker
                        .delegate
                        .repo
                        .as_ref()
                        .unwrap()
                        .update(cx, |repo, _cx| repo.branches())
                })
            })
            .await
            .unwrap()
            .unwrap()
            .branches;
        assert!(
            repo_branches
                .iter()
                .any(|branch| branch.name() == branch_to_delete),
            "branch should still exist after cancelling the force-delete prompt"
        );

        let final_match_count = branch_list.update(cx, |branch_list, cx| {
            branch_list
                .picker
                .update(cx, |picker, _| picker.delegate.matches.len())
        });
        assert_eq!(
            initial_match_count, final_match_count,
            "picker matches should be unchanged after cancel"
        );
    }

    #[gpui::test]
    async fn test_force_delete_click_deletes_branch_without_prompt(cx: &mut TestAppContext) {
        init_test(cx);
        let (fs, _project, repository) = init_fake_repository_with_fs(cx).await;

        let branches = create_test_branches();
        let branch_names = branches
            .iter()
            .map(|branch| branch.name().to_string())
            .collect::<Vec<String>>();
        let repo = repository.clone();
        cx.spawn(async move |mut cx| {
            for branch in branch_names {
                repo.update(&mut cx, |repo, _| repo.create_branch(branch, None))
                    .await
                    .unwrap()
                    .unwrap();
            }
        })
        .await;
        cx.run_until_parked();

        let branch_to_delete = "feature-auth";
        fs.with_git_state(path!("/dir/.git").as_ref(), true, |state| {
            state
                .branches_requiring_force_delete
                .insert(branch_to_delete.to_string());
        })
        .expect("failed to mark test branch as requiring force delete");

        let (branch_list, mut ctx) = init_branch_list_test(repository.into(), branches, cx).await;
        let cx = &mut ctx;
        update_branch_list_matches_with_empty_query(&branch_list, cx).await;

        branch_list.update_in(cx, |branch_list, window, cx| {
            branch_list.picker.update(cx, |picker, cx| {
                picker.delegate.modifiers = Modifiers::alt();
                let branch_index = picker
                    .delegate
                    .matches
                    .iter()
                    .position(|entry| entry.name() == branch_to_delete)
                    .unwrap();
                picker.delegate.delete_at(branch_index, true, window, cx);
            })
        });
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());

        let repo_branches = branch_list
            .update(cx, |branch_list, cx| {
                branch_list.picker.update(cx, |picker, cx| {
                    picker
                        .delegate
                        .repo
                        .as_ref()
                        .unwrap()
                        .update(cx, |repo, _cx| repo.branches())
                })
            })
            .await
            .unwrap()
            .unwrap()
            .branches;
        assert!(
            repo_branches
                .iter()
                .all(|branch| branch.name() != branch_to_delete)
        );
    }

    #[gpui::test]
    async fn test_branch_filter_shows_all_local_and_remote_branches(cx: &mut TestAppContext) {
        init_test(cx);

        let branches = vec![
            create_test_branch("main", true, Some("origin"), Some(1000)),
            create_test_branch("feature-auth", false, Some("fork"), Some(900)),
            create_test_branch("feature-ui", false, None, Some(800)),
            create_test_branch("develop", false, None, Some(700)),
        ];

        let (branch_list, mut ctx) = init_branch_list_test(None, branches, cx).await;
        let cx = &mut ctx;

        update_branch_list_matches_with_empty_query(&branch_list, cx).await;

        branch_list.update(cx, |branch_list, cx| {
            branch_list.picker.update(cx, |picker, _cx| {
                assert_eq!(picker.delegate.matches.len(), 4);

                let branches = picker
                    .delegate
                    .matches
                    .iter()
                    .map(|be| be.name())
                    .collect::<HashSet<_>>();
                assert_eq!(
                    branches,
                    ["origin/main", "fork/feature-auth", "feature-ui", "develop"]
                        .into_iter()
                        .collect::<HashSet<_>>()
                );

                // Locals should be listed before remotes.
                let ordered = picker
                    .delegate
                    .matches
                    .iter()
                    .map(|be| be.name())
                    .collect::<Vec<_>>();
                assert_eq!(
                    ordered,
                    vec!["feature-ui", "develop", "origin/main", "fork/feature-auth"]
                );

                // Verify the last entry is NOT the "create new branch" option
                let last_match = picker.delegate.matches.last().unwrap();
                assert!(!last_match.is_new_branch());
                assert!(!last_match.is_new_url());
            })
        });

        branch_list.update(cx, |branch_list, cx| {
            branch_list.picker.update(cx, |picker, _cx| {
                picker.delegate.branch_filter = BranchFilter::Local;
            })
        });

        update_branch_list_matches_with_empty_query(&branch_list, cx).await;

        branch_list.update(cx, |branch_list, cx| {
            branch_list.picker.update(cx, |picker, _cx| {
                assert_eq!(
                    picker
                        .delegate
                        .matches
                        .iter()
                        .map(|entry| entry.name())
                        .collect::<HashSet<_>>(),
                    ["feature-ui", "develop"].into_iter().collect()
                );
                picker.delegate.branch_filter = BranchFilter::Remote;
            })
        });

        update_branch_list_matches_with_empty_query(&branch_list, cx).await;

        branch_list.update(cx, |branch_list, cx| {
            branch_list.picker.update(cx, |picker, _cx| {
                assert_eq!(picker.delegate.matches.len(), 2);
                let branches = picker
                    .delegate
                    .matches
                    .iter()
                    .map(|be| be.name())
                    .collect::<HashSet<_>>();
                assert_eq!(
                    branches,
                    ["origin/main", "fork/feature-auth"]
                        .into_iter()
                        .collect::<HashSet<_>>()
                );

                // Verify the last entry is NOT the "create new branch" option
                let last_match = picker.delegate.matches.last().unwrap();
                assert!(!last_match.is_new_url());
            })
        });

        branch_list
            .update_in(cx, |branch_list, window, cx| {
                branch_list.picker.update(cx, |picker, cx| {
                    picker.delegate.branch_filter = BranchFilter::Remote;
                    picker
                        .delegate
                        .update_matches(String::from("fork"), window, cx)
                })
            })
            .await;
        cx.run_until_parked();

        branch_list.update(cx, |branch_list, cx| {
            branch_list.picker.update(cx, |picker, _cx| {
                // Should have 1 existing branch + 1 "create new branch" entry = 2 total
                assert_eq!(picker.delegate.matches.len(), 2);
                assert!(
                    picker
                        .delegate
                        .matches
                        .iter()
                        .any(|m| m.name() == "fork/feature-auth")
                );
                // Verify the last entry is the "create new branch" option
                let last_match = picker.delegate.matches.last().unwrap();
                assert!(last_match.is_new_branch());
            })
        });
    }

    #[gpui::test]
    async fn test_branch_filter_is_restored_for_new_pickers(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(|cx| cx.set_global(GlobalBranchFilter(BranchFilter::Local)));

        let (branch_list, mut ctx) = init_branch_list_test(None, create_test_branches(), cx).await;
        branch_list.update(&mut ctx, |branch_list, cx| {
            branch_list.picker.update(cx, |picker, _| {
                assert!(picker.delegate.branch_filter == BranchFilter::Local);
            });
        });
    }

    #[test]
    fn test_branch_filter_cycle() {
        assert!(BranchFilter::All.next() == BranchFilter::Local);
        assert!(BranchFilter::Local.next() == BranchFilter::Remote);
        assert!(BranchFilter::Remote.next() == BranchFilter::All);
    }

    #[gpui::test]
    async fn test_select_picker_lists_remote_branch_tracked_by_local_branch(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let (project, repository) = init_fake_repository(cx).await;
        cx.run_until_parked();

        // Local `main` tracks `origin/main`; the two can point to different
        // commits, so both must be offered when picking a diff base.
        let branches = vec![
            create_test_branch_with_upstream(
                "main",
                true,
                None,
                Some(1000),
                Some("refs/remotes/origin/main"),
            ),
            create_test_branch("main", false, Some("origin"), Some(900)),
        ];
        repository.update(cx, |repository, cx| {
            repository.set_branch_list_for_test(branches, cx);
        });

        let window_handle =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = window_handle
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();

        let checkout_list = window_handle
            .update(cx, |_, window, cx| {
                cx.new(|cx| {
                    BranchList::new(
                        workspace.downgrade(),
                        Some(repository.clone()),
                        BranchListStyle::Modal,
                        rems(34.),
                        window,
                        cx,
                    )
                })
            })
            .unwrap();
        let select_list = window_handle
            .update(cx, |_, window, cx| {
                cx.new(|cx| {
                    BranchList::new_select(
                        workspace.downgrade(),
                        Some(repository.clone()),
                        BranchListStyle::Modal,
                        rems(34.),
                        false,
                        Some("main".into()),
                        Arc::new(|_: Branch, _: &mut Window, _: &mut App| {}),
                        window,
                        cx,
                    )
                })
            })
            .unwrap();

        let mut ctx = VisualTestContext::from_window(window_handle.into(), cx);
        let cx = &mut ctx;

        update_branch_list_matches_with_empty_query(&checkout_list, cx).await;
        checkout_list.update(cx, |branch_list, cx| {
            branch_list.picker.update(cx, |picker, _cx| {
                let names = picker
                    .delegate
                    .matches
                    .iter()
                    .map(Entry::name)
                    .collect::<Vec<_>>();
                assert_eq!(
                    names,
                    vec!["main"],
                    "the checkout picker should collapse remote branches tracked by a local branch"
                );
            })
        });

        update_branch_list_matches_with_empty_query(&select_list, cx).await;
        select_list.update(cx, |branch_list, cx| {
            branch_list.picker.update(cx, |picker, _cx| {
                let names = picker
                    .delegate
                    .matches
                    .iter()
                    .map(Entry::name)
                    .collect::<HashSet<_>>();
                assert_eq!(
                    names,
                    ["main", "origin/main"].into_iter().collect::<HashSet<_>>(),
                    "the select picker should offer both a local branch and its remote upstream"
                );
            })
        });
    }

    #[gpui::test]
    async fn test_new_branch_creation_with_query(cx: &mut TestAppContext) {
        const MAIN_BRANCH: &str = "main";
        const FEATURE_BRANCH: &str = "feature";
        const NEW_BRANCH: &str = "new-feature-branch";

        init_test(cx);
        let (_project, repository) = init_fake_repository(cx).await;

        let branches = vec![
            create_test_branch(MAIN_BRANCH, true, None, Some(1000)),
            create_test_branch(FEATURE_BRANCH, false, None, Some(900)),
        ];

        let (branch_list, mut ctx) = init_branch_list_test(repository.into(), branches, cx).await;
        let cx = &mut ctx;

        branch_list
            .update_in(cx, |branch_list, window, cx| {
                branch_list.picker.update(cx, |picker, cx| {
                    // Surrounding the branch with whitespace allows us to then
                    // assert that this whitespace is trimmed away.
                    picker
                        .delegate
                        .update_matches(format!(" {NEW_BRANCH} "), window, cx)
                })
            })
            .await;

        cx.run_until_parked();

        branch_list.update_in(cx, |branch_list, window, cx| {
            branch_list.picker.update(cx, |picker, cx| {
                let last_match = picker.delegate.matches.last().unwrap();
                assert!(last_match.is_new_branch());
                assert_eq!(last_match.name(), NEW_BRANCH);
                // State is NewBranch because no existing branches fuzzy-match the query
                assert!(matches!(picker.delegate.state, PickerState::NewBranch));
                picker.delegate.confirm(false, window, cx);
            })
        });
        cx.run_until_parked();

        let branches = branch_list
            .update(cx, |branch_list, cx| {
                branch_list.picker.update(cx, |picker, cx| {
                    picker
                        .delegate
                        .repo
                        .as_ref()
                        .unwrap()
                        .update(cx, |repo, _cx| repo.branches())
                })
            })
            .await
            .unwrap()
            .unwrap()
            .branches;

        let new_branch = branches
            .into_iter()
            .find(|branch| branch.name() == NEW_BRANCH)
            .expect("new-feature-branch should exist");
        assert_eq!(
            new_branch.ref_name.as_ref(),
            &format!("refs/heads/{NEW_BRANCH}"),
            "branch ref_name should not have duplicate refs/heads/ prefix"
        );
    }

    #[gpui::test]
    async fn test_remote_url_detection_https(cx: &mut TestAppContext) {
        init_test(cx);
        let (_project, repository) = init_fake_repository(cx).await;
        let branches = vec![create_test_branch("main", true, None, Some(1000))];

        let (branch_list, mut ctx) = init_branch_list_test(repository.into(), branches, cx).await;
        let cx = &mut ctx;

        branch_list
            .update_in(cx, |branch_list, window, cx| {
                branch_list.picker.update(cx, |picker, cx| {
                    let query = "https://github.com/user/repo.git".to_string();
                    picker.delegate.update_matches(query, window, cx)
                })
            })
            .await;

        cx.run_until_parked();

        branch_list
            .update_in(cx, |branch_list, window, cx| {
                branch_list.picker.update(cx, |picker, cx| {
                    let last_match = picker.delegate.matches.last().unwrap();
                    assert!(last_match.is_new_url());
                    assert!(matches!(picker.delegate.state, PickerState::NewRemote));
                    picker.delegate.confirm(false, window, cx);
                    assert_eq!(picker.delegate.matches.len(), 0);
                    if let PickerState::CreateRemote(remote_url) = &picker.delegate.state
                        && remote_url.as_ref() == "https://github.com/user/repo.git"
                    {
                    } else {
                        panic!("wrong picker state");
                    }
                    picker
                        .delegate
                        .update_matches("my_new_remote".to_string(), window, cx)
                })
            })
            .await;

        cx.run_until_parked();

        branch_list.update_in(cx, |branch_list, window, cx| {
            branch_list.picker.update(cx, |picker, cx| {
                assert_eq!(picker.delegate.matches.len(), 1);
                assert!(matches!(
                    picker.delegate.matches.first(),
                    Some(Entry::NewRemoteName { name, url })
                        if name == "my_new_remote" && url.as_ref() == "https://github.com/user/repo.git"
                ));
                picker.delegate.confirm(false, window, cx);
            })
        });
        cx.run_until_parked();

        // List remotes
        let remotes = branch_list
            .update(cx, |branch_list, cx| {
                branch_list.picker.update(cx, |picker, cx| {
                    picker
                        .delegate
                        .repo
                        .as_ref()
                        .unwrap()
                        .update(cx, |repo, _cx| repo.get_remotes(None, false))
                })
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            remotes,
            vec![Remote {
                name: SharedString::from("my_new_remote")
            }]
        );
    }

    #[gpui::test]
    async fn test_confirm_remote_url_transitions(cx: &mut TestAppContext) {
        init_test(cx);

        let branches = vec![create_test_branch("main_branch", true, None, Some(1000))];
        let (branch_list, mut ctx) = init_branch_list_test(None, branches, cx).await;
        let cx = &mut ctx;

        branch_list
            .update_in(cx, |branch_list, window, cx| {
                branch_list.picker.update(cx, |picker, cx| {
                    let query = "https://github.com/user/repo.git".to_string();
                    picker.delegate.update_matches(query, window, cx)
                })
            })
            .await;
        cx.run_until_parked();

        // Try to create a new remote but cancel in the middle of the process
        branch_list
            .update_in(cx, |branch_list, window, cx| {
                branch_list.picker.update(cx, |picker, cx| {
                    picker.delegate.selected_index = picker.delegate.matches.len() - 1;
                    picker.delegate.confirm(false, window, cx);

                    assert!(matches!(
                        picker.delegate.state,
                        PickerState::CreateRemote(_)
                    ));
                    if let PickerState::CreateRemote(ref url) = picker.delegate.state {
                        assert_eq!(url.as_ref(), "https://github.com/user/repo.git");
                    }
                    assert_eq!(picker.delegate.matches.len(), 0);
                    picker.delegate.dismissed(window, cx);
                    assert!(matches!(picker.delegate.state, PickerState::List));
                    let query = "main".to_string();
                    picker.delegate.update_matches(query, window, cx)
                })
            })
            .await;
        cx.run_until_parked();

        // Try to search a branch again to see if the state is restored properly
        branch_list.update(cx, |branch_list, cx| {
            branch_list.picker.update(cx, |picker, _cx| {
                // Should have 1 existing branch + 1 "create new branch" entry = 2 total
                assert_eq!(picker.delegate.matches.len(), 2);
                assert!(
                    picker
                        .delegate
                        .matches
                        .iter()
                        .any(|m| m.name() == "main_branch")
                );
                // Verify the last entry is the "create new branch" option
                let last_match = picker.delegate.matches.last().unwrap();
                assert!(last_match.is_new_branch());
            })
        });
    }

    #[gpui::test]
    async fn test_confirm_remote_url_does_not_dismiss(cx: &mut TestAppContext) {
        const REMOTE_URL: &str = "https://github.com/user/repo.git";

        init_test(cx);
        let branches = vec![create_test_branch("main", true, None, Some(1000))];

        let (branch_list, mut ctx) = init_branch_list_test(None, branches, cx).await;
        let cx = &mut ctx;

        let subscription = cx.update(|_, cx| {
            cx.subscribe(&branch_list, |_, _: &DismissEvent, _| {
                panic!("DismissEvent should not be emitted when confirming a remote URL");
            })
        });

        branch_list
            .update_in(cx, |branch_list, window, cx| {
                window.focus(&branch_list.picker_focus_handle, cx);
                assert!(
                    branch_list.picker_focus_handle.is_focused(window),
                    "Branch picker should be focused when selecting an entry"
                );

                branch_list.picker.update(cx, |picker, cx| {
                    picker
                        .delegate
                        .update_matches(REMOTE_URL.to_string(), window, cx)
                })
            })
            .await;

        cx.run_until_parked();

        branch_list.update_in(cx, |branch_list, window, cx| {
            // Re-focus the picker since workspace initialization during run_until_parked
            window.focus(&branch_list.picker_focus_handle, cx);

            branch_list.picker.update(cx, |picker, cx| {
                let last_match = picker.delegate.matches.last().unwrap();
                assert!(last_match.is_new_url());
                assert!(matches!(picker.delegate.state, PickerState::NewRemote));

                picker.delegate.confirm(false, window, cx);

                assert!(
                    matches!(picker.delegate.state, PickerState::CreateRemote(ref url) if url.as_ref() == REMOTE_URL),
                    "State should transition to CreateRemote with the URL"
                );
            });

            assert!(
                branch_list.picker_focus_handle.is_focused(window),
                "Branch list picker should still be focused after confirming remote URL"
            );
        });

        cx.run_until_parked();

        drop(subscription);
    }

    #[gpui::test(iterations = 10)]
    async fn test_empty_query_displays_all_branches(mut rng: StdRng, cx: &mut TestAppContext) {
        init_test(cx);
        let branch_count = rng.random_range(13..540);

        let branches: Vec<Branch> = (0..branch_count)
            .map(|i| create_test_branch(&format!("branch-{:02}", i), i == 0, None, Some(i * 100)))
            .collect();

        let (branch_list, mut ctx) = init_branch_list_test(None, branches, cx).await;
        let cx = &mut ctx;

        update_branch_list_matches_with_empty_query(&branch_list, cx).await;

        branch_list.update(cx, |branch_list, cx| {
            branch_list.picker.update(cx, |picker, _cx| {
                assert_eq!(picker.delegate.matches.len(), branch_count as usize);
            })
        });
    }
}
