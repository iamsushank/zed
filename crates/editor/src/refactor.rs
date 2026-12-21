use std::collections::BTreeMap;

use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    KeyDownEvent, Render, WeakEntity, Window, div, prelude::*, px, rems,
};
use lsp::CodeActionKind;
use project::{CodeAction, Project};
use ui::{
    Divider, Icon, IconName, IconSize, Label, LabelSize, ListItem, Tooltip, prelude::*,
};
use workspace::{ModalView, Toast, Workspace, notifications::NotificationId};
use util::ResultExt;

use crate::{
    Editor,
    actions::{
        RefactorChangeSignature, RefactorExtractConstant, RefactorExtractMethod,
        RefactorExtractVariable, RefactorInline, RefactorMove, RefactorThis, Rename,
    },
    code_lens,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RefactoringKind {
    Rename,
    ChangeSignature,
    ExtractVariable,
    ExtractConstant,
    ExtractMethod,
    Inline,
    Move,
}

impl RefactoringKind {
    pub const ALL: [Self; 7] = [
        Self::Rename,
        Self::ChangeSignature,
        Self::ExtractVariable,
        Self::ExtractConstant,
        Self::ExtractMethod,
        Self::Inline,
        Self::Move,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Rename => "Rename…",
            Self::ChangeSignature => "Change Signature…",
            Self::ExtractVariable => "Extract Variable…",
            Self::ExtractConstant => "Extract Constant…",
            Self::ExtractMethod => "Extract Method/Function…",
            Self::Inline => "Inline…",
            Self::Move => "Move…",
        }
    }

    pub fn shortcut_label(self) -> &'static str {
        if cfg!(target_os = "macos") {
            match self {
                Self::Rename => "⇧F6",
                Self::ChangeSignature => "⌘F6",
                Self::ExtractVariable => "⌥⌘V",
                Self::ExtractConstant => "⌥⌘C",
                Self::ExtractMethod => "⌥⌘M",
                Self::Inline => "⌥⌘N",
                Self::Move => "F6",
            }
        } else {
            match self {
                Self::Rename => "Shift+F6",
                Self::ChangeSignature => "Ctrl+F6",
                Self::ExtractVariable => "Ctrl+Alt+V",
                Self::ExtractConstant => "Ctrl+Alt+C",
                Self::ExtractMethod => "Ctrl+Alt+M",
                Self::Inline => "Ctrl+Alt+N",
                Self::Move => "F6",
            }
        }
    }

    pub fn unavailable_reason(self) -> &'static str {
        match self {
            Self::Rename => "Caret should be on a renamable symbol",
            Self::ChangeSignature => "Not offered by the language server at this position",
            Self::ExtractVariable => "No extractable expression at this position",
            Self::ExtractConstant => "No extractable constant at this position",
            Self::ExtractMethod => "Select statements or an expression to extract",
            Self::Inline => "Caret should be on a symbol that can be inlined",
            Self::Move => "Not offered by the language server at this position",
        }
    }

    fn section(self) -> u8 {
        match self {
            Self::Rename | Self::ChangeSignature => 0,
            Self::ExtractVariable | Self::ExtractConstant | Self::ExtractMethod => 1,
            Self::Inline => 2,
            Self::Move => 3,
        }
    }
}

fn kind_is(kind: &str, prefix: &str) -> bool {
    kind == prefix
        || kind
            .strip_prefix(prefix)
            .is_some_and(|suffix| suffix.starts_with('.'))
}

pub fn classify_refactoring_action(
    kind: Option<&CodeActionKind>,
    title: &str,
) -> Option<RefactoringKind> {
    let kind_str = kind.map(CodeActionKind::as_str).unwrap_or("");
    if !kind_is(kind_str, "refactor") {
        return None;
    }

    let lower_title = title.to_lowercase();
    let generic = kind_str == "refactor" || kind_is(kind_str, "refactor.rewrite");
    let extract_prefix = kind_is(kind_str, "refactor.extract");

    if extract_prefix
        || (generic && (lower_title.starts_with("extract") || lower_title.starts_with("introduce")))
    {
        let sub = kind_str
            .strip_prefix("refactor.extract")
            .unwrap_or("")
            .to_lowercase();
        let has_word = |words: &[&str]| {
            words
                .iter()
                .any(|word| sub.contains(word) || lower_title.contains(word))
        };

        if lower_title.contains("type alias")
            || lower_title.contains("typedef")
            || lower_title.contains("extract to interface")
            || lower_title.contains("extract struct")
            || lower_title.contains("extract enum")
            || lower_title.contains("extract trait")
            || lower_title.contains("extract module")
            || lower_title.contains("global method")
        {
            return None;
        }
        if lower_title.contains("global variable") {
            return Some(RefactoringKind::ExtractConstant);
        }
        if has_word(&["function", "method"]) {
            return Some(RefactoringKind::ExtractMethod);
        }
        if lower_title.contains("enclosing scope") {
            return Some(RefactoringKind::ExtractVariable);
        }
        if has_word(&["constant", "static"]) {
            return Some(RefactoringKind::ExtractConstant);
        }
        if has_word(&["variable", "local"])
            || sub.contains("var")
            || lower_title.contains("into variable")
            || lower_title.contains("let")
        {
            return Some(RefactoringKind::ExtractVariable);
        }
        return None;
    }

    if kind_is(kind_str, "refactor.inline") || (generic && lower_title.starts_with("inline")) {
        return Some(RefactoringKind::Inline);
    }

    if kind_is(kind_str, "refactor.move") || (generic && lower_title.starts_with("move")) {
        return Some(RefactoringKind::Move);
    }

    if kind_str.contains("signature")
        || lower_title.contains("change signature")
        || lower_title.contains("reorder parameter")
        || lower_title.contains("reorder argument")
    {
        return Some(RefactoringKind::ChangeSignature);
    }

    None
}

fn action_is_enabled(action: &CodeAction) -> bool {
    match &action.lsp_action {
        project::LspAction::Action(lsp_action) => lsp_action.disabled.is_none(),
        project::LspAction::Command(_) | project::LspAction::CodeLens(_) => true,
    }
}

fn action_is_preferred(action: &CodeAction) -> bool {
    match &action.lsp_action {
        project::LspAction::Action(lsp_action) => lsp_action.is_preferred.unwrap_or(false),
        project::LspAction::Command(_) | project::LspAction::CodeLens(_) => false,
    }
}

#[derive(Clone, Debug)]
pub enum RefactorThisTarget {
    Rename,
    CodeActions(Vec<CodeAction>),
    SingleAction(CodeAction),
}

#[derive(Clone, Debug)]
pub struct RefactorThisEntry {
    pub kind: Option<RefactoringKind>,
    pub label: String,
    pub shortcut: Option<&'static str>,
    pub section: u8,
    pub target: Option<RefactorThisTarget>,
    pub disabled_reason: Option<String>,
    pub preferred: bool,
}

impl RefactorThisEntry {
    pub fn is_enabled(&self) -> bool {
        self.target.is_some()
    }
}

pub fn build_refactor_this_entries(
    actions: &[CodeAction],
    can_rename: bool,
) -> Vec<RefactorThisEntry> {
    let mut mapped: BTreeMap<RefactoringKind, Vec<CodeAction>> = BTreeMap::new();
    let mut disabled_reasons: BTreeMap<RefactoringKind, String> = BTreeMap::new();
    let mut other: Vec<CodeAction> = Vec::new();

    for action in actions {
        let action_kind = action.lsp_action.action_kind();
        let title = action.lsp_action.title();
        let classified = classify_refactoring_action(action_kind.as_ref(), title);

        if !action_is_enabled(action) {
            if let Some(kind) = classified
                && let project::LspAction::Action(lsp_action) = &action.lsp_action
                && let Some(disabled) = &lsp_action.disabled
            {
                disabled_reasons
                    .entry(kind)
                    .or_insert_with(|| disabled.reason.clone());
            }
            continue;
        }

        if let Some(kind) = classified {
            mapped.entry(kind).or_default().push(action.clone());
        } else if action_kind
            .as_ref()
            .is_some_and(|kind| kind_is(kind.as_str(), "refactor"))
        {
            other.push(action.clone());
        }
    }

    let mut entries = Vec::with_capacity(RefactoringKind::ALL.len() + other.len());
    for kind in RefactoringKind::ALL {
        let (target, preferred, disabled_reason) = if kind == RefactoringKind::Rename {
            if can_rename {
                (Some(RefactorThisTarget::Rename), false, None)
            } else {
                (None, false, Some(kind.unavailable_reason().to_string()))
            }
        } else if let Some(mut list) = mapped.remove(&kind) {
            list.sort_by_key(|a| std::cmp::Reverse(action_is_preferred(a)));
            let preferred = list.first().is_some_and(action_is_preferred);
            let target = if list.len() == 1 {
                RefactorThisTarget::SingleAction(list.remove(0))
            } else {
                RefactorThisTarget::CodeActions(list)
            };
            (Some(target), preferred, None)
        } else {
            let reason = disabled_reasons
                .remove(&kind)
                .unwrap_or_else(|| kind.unavailable_reason().to_string());
            (None, false, Some(reason))
        };

        entries.push(RefactorThisEntry {
            kind: Some(kind),
            label: kind.label().to_string(),
            shortcut: Some(kind.shortcut_label()),
            section: kind.section(),
            target,
            disabled_reason,
            preferred,
        });
    }

    for action in other {
        let preferred = action_is_preferred(&action);
        entries.push(RefactorThisEntry {
            kind: None,
            label: action.lsp_action.title().replace('\n', " "),
            shortcut: None,
            section: 4,
            target: Some(RefactorThisTarget::SingleAction(action)),
            disabled_reason: None,
            preferred,
        });
    }

    entries
}

pub struct RefactorThisModal {
    title: String,
    entries: Vec<RefactorThisEntry>,
    selected_index: usize,
    focus_handle: FocusHandle,
    editor: WeakEntity<Editor>,
    buffer: Entity<language::Buffer>,
    project: WeakEntity<Project>,
    workspace: WeakEntity<Workspace>,
}

impl RefactorThisModal {
    pub fn new(
        title: String,
        entries: Vec<RefactorThisEntry>,
        editor: WeakEntity<Editor>,
        buffer: Entity<language::Buffer>,
        project: WeakEntity<Project>,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let selected_index = entries
            .iter()
            .position(RefactorThisEntry::is_enabled)
            .unwrap_or(0);
        Self {
            title,
            entries,
            selected_index,
            focus_handle: cx.focus_handle(),
            editor,
            buffer,
            project,
            workspace,
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_index(self.selected_index, window, cx);
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let len = self.entries.len();
        if len == 0 {
            return;
        }
        for step in 1..=len {
            let ix = (self.selected_index + len - step) % len;
            if self.entries[ix].is_enabled() {
                self.selected_index = ix;
                cx.notify();
                return;
            }
        }
    }

    fn select_next(
        &mut self,
        _: &menu::SelectNext,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let len = self.entries.len();
        if len == 0 {
            return;
        }
        for step in 1..=len {
            let ix = (self.selected_index + step) % len;
            if self.entries[ix].is_enabled() {
                self.selected_index = ix;
                cx.notify();
                return;
            }
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let key = event.keystroke.key.as_str();
        if key.len() == 1
            && let Ok(digit) = key.parse::<usize>()
            && (1..=9).contains(&digit)
        {
            let target_ix = digit - 1;
            if target_ix < self.entries.len() && self.entries[target_ix].is_enabled() {
                cx.stop_propagation();
                self.activate_index(target_ix, window, cx);
            }
        }
    }

    fn activate_index(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.get(ix) else {
            return;
        };
        let Some(target) = entry.target.clone() else {
            return;
        };
        let label = entry.label.clone();

        match target {
            RefactorThisTarget::Rename => {
                cx.emit(DismissEvent);
                self.editor
                    .update(cx, |editor, cx| {
                        if let Some(task) = editor.rename(&Rename, window, cx) {
                            editor.detach_and_notify_err(task, window, cx);
                        }
                    })
                    .log_err();
            }
            RefactorThisTarget::SingleAction(action) => {
                cx.emit(DismissEvent);
                Self::apply_action(
                    action,
                    label,
                    self.editor.clone(),
                    self.buffer.clone(),
                    self.project.clone(),
                    self.workspace.clone(),
                    window,
                    cx,
                );
            }
            RefactorThisTarget::CodeActions(actions) => {
                let sub_entries = actions
                    .into_iter()
                    .map(|action| RefactorThisEntry {
                        kind: None,
                        label: action.lsp_action.title().replace('\n', " "),
                        shortcut: None,
                        section: 0,
                        preferred: action_is_preferred(&action),
                        target: Some(RefactorThisTarget::SingleAction(action)),
                        disabled_reason: None,
                    })
                    .collect();
                self.title = label.trim_end_matches('…').to_string();
                self.entries = sub_entries;
                self.selected_index = 0;
                cx.notify();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_action(
        action: CodeAction,
        title: String,
        editor: WeakEntity<Editor>,
        buffer: Entity<language::Buffer>,
        project: WeakEntity<Project>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let (Some(editor_entity), Some(workspace_entity)) =
            (editor.upgrade(), workspace.upgrade())
        {
            let handled = editor_entity.update(cx, |editor, cx| {
                code_lens::try_handle_client_command(&action, editor, &workspace_entity, window, cx)
            });
            if handled {
                return;
            }
        }

        let Ok(apply_task) = project.update(cx, |project, cx| {
            project.apply_code_action(buffer, action, true, cx)
        }) else {
            return;
        };

        cx.spawn_in(window, async move |_, cx| {
            let transaction = apply_task.await?;
            Editor::open_project_transaction(&editor, workspace, transaction, title, cx).await
        })
        .detach_and_log_err(cx);
    }
}

impl EventEmitter<DismissEvent> for RefactorThisModal {}
impl ModalView for RefactorThisModal {}

impl Focusable for RefactorThisModal {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RefactorThisModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let mut previous_section: Option<u8> = None;

        v_flex()
            .key_context("RefactorThisModal")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_next))
            .on_key_down(cx.listener(Self::on_key_down))
            .elevation_2(cx)
            .w(rems(26.))
            .overflow_hidden()
            .child(
                h_flex()
                    .h(px(30.))
                    .px_3()
                    .gap_2()
                    .border_b_1()
                    .border_color(colors.border_variant)
                    .child(
                        Icon::new(IconName::ToolHammer)
                            .size(IconSize::Small)
                            .color(Color::Accent),
                    )
                    .child(
                        Label::new(self.title.clone())
                            .size(LabelSize::Small)
                            .weight(FontWeight::SEMIBOLD),
                    ),
            )
            .child(
                v_flex()
                    .py_1()
                    .children(self.entries.iter().enumerate().flat_map(|(ix, entry)| {
                        let mut elements = Vec::new();
                        if let Some(prev) = previous_section
                            && prev != entry.section
                        {
                            elements.push(
                                div()
                                    .w_full()
                                    .px_2()
                                    .py(px(3.))
                                    .child(Divider::horizontal())
                                    .into_any_element(),
                            );
                        }
                        previous_section = Some(entry.section);

                        let enabled = entry.is_enabled();
                        let selected = enabled && ix == self.selected_index;
                        let number = (ix < 9).then(|| format!("{}", ix + 1));

                        elements.push(
                            ListItem::new(ix)
                                .inset(true)
                                .toggle_state(selected)
                                .disabled(!enabled)
                                .when_some(entry.disabled_reason.clone(), |this, reason| {
                                    this.tooltip(Tooltip::text(reason))
                                })
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            div()
                                                .w(px(14.))
                                                .flex_none()
                                                .text_size(rems(0.75))
                                                .text_color(colors.text_muted)
                                                .children(number),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .when(entry.preferred, |this| {
                                                    this.font_weight(FontWeight::SEMIBOLD)
                                                })
                                                .when(!enabled, |this| {
                                                    this.text_color(colors.text_disabled)
                                                })
                                                .when(selected, |this| {
                                                    this.text_color(colors.text_accent)
                                                })
                                                .child(entry.label.clone()),
                                        )
                                        .when_some(entry.shortcut, |this, shortcut| {
                                            this.child(
                                                div()
                                                    .flex_none()
                                                    .text_size(rems(0.75))
                                                    .text_color(if enabled {
                                                        colors.text_muted
                                                    } else {
                                                        colors.text_disabled
                                                    })
                                                    .child(shortcut),
                                            )
                                        }),
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    if enabled {
                                        this.activate_index(ix, window, cx);
                                    }
                                }))
                                .into_any_element(),
                        );
                        elements
                    })),
            )
            .child(
                h_flex()
                    .h(px(24.))
                    .px_3()
                    .border_t_1()
                    .border_color(colors.border_variant)
                    .bg(colors.elevated_surface_background)
                    .text_size(rems(0.75))
                    .text_color(colors.text_muted)
                    .child("1–7 or ↵ Refactor · Esc Cancel"),
            )
    }
}

impl Editor {
    fn query_refactor_actions(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(
        Entity<language::Buffer>,
        std::ops::Range<text::Anchor>,
        Entity<Project>,
        gpui::Task<anyhow::Result<Option<Vec<CodeAction>>>>,
    )> {
        if self.read_only(cx) {
            return None;
        }
        let project = self.project()?;
        let display_snapshot = self.display_snapshot(cx);
        let selection = self.selections.newest_adjusted(&display_snapshot);
        let buffer = self.buffer.read(cx);
        let (start_buffer, start) = buffer.text_anchor_for_position(selection.start, cx)?;
        let (end_buffer, end) = buffer.text_anchor_for_position(selection.end, cx)?;
        if start_buffer != end_buffer {
            return None;
        }
        let task = project.update(cx, |project, cx| {
            project.code_actions(
                &start_buffer,
                start..end,
                Some(vec![CodeActionKind::REFACTOR]),
                cx,
            )
        });
        Some((start_buffer, start..end, project.clone(), task))
    }

    pub fn refactor_this(
        &mut self,
        _: &RefactorThis,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace() else {
            return;
        };
        let Some((buffer, range, project, actions_task)) = self.query_refactor_actions(cx) else {
            return;
        };
        let prepare_rename_task = self
            .semantics_provider
            .as_ref()
            .map(|provider| provider.range_for_rename(&buffer, range.start, cx));

        let weak_editor = cx.weak_entity();
        let weak_project = project.downgrade();
        let weak_workspace = workspace.downgrade();

        cx.spawn_in(window, async move |_, cx| {
            let actions = actions_task.await.ok().flatten().unwrap_or_default();
            let can_rename = match prepare_rename_task {
                Some(task) => task.await.ok().flatten().is_some(),
                None => false,
            };
            let entries = build_refactor_this_entries(&actions, can_rename);

            weak_workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace.toggle_modal(window, cx, |_, cx| {
                        RefactorThisModal::new(
                            "Refactor This".to_string(),
                            entries,
                            weak_editor,
                            buffer,
                            weak_project,
                            weak_workspace.clone(),
                            cx,
                        )
                    });
                })
                .ok();
        })
        .detach();
    }

    fn run_specific_refactoring(
        &mut self,
        target_kind: RefactoringKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace() else {
            return;
        };
        let Some((buffer, _range, project, actions_task)) = self.query_refactor_actions(cx) else {
            return;
        };
        let weak_editor = cx.weak_entity();
        let weak_project = project.downgrade();
        let weak_workspace = workspace.downgrade();

        cx.spawn_in(window, async move |_, cx| {
            let actions = actions_task.await.ok().flatten().unwrap_or_default();
            let matching: Vec<CodeAction> = actions
                .into_iter()
                .filter(|action| {
                    action_is_enabled(action)
                        && classify_refactoring_action(
                            action.lsp_action.action_kind().as_ref(),
                            action.lsp_action.title(),
                        ) == Some(target_kind)
                })
                .collect();

            if matching.is_empty() {
                struct RefactorUnavailableToast;
                weak_workspace
                    .update_in(cx, |workspace, _, cx| {
                        workspace.show_toast(
                            Toast::new(
                                NotificationId::unique::<RefactorUnavailableToast>(),
                                format!(
                                    "Cannot perform {}: {}",
                                    target_kind.label().trim_end_matches('…'),
                                    target_kind.unavailable_reason()
                                ),
                            ),
                            cx,
                        );
                    })
                    .ok();
                return;
            }

            if matching.len() == 1 {
                let action = matching.into_iter().next().expect("checked non-empty");
                let title = action.lsp_action.title().to_string();
                let handled = weak_workspace
                    .upgrade()
                    .zip(weak_editor.upgrade())
                    .and_then(|(workspace_entity, editor_entity)| {
                        cx.update(|window, cx| {
                            editor_entity.update(cx, |editor, cx| {
                                code_lens::try_handle_client_command(
                                    &action,
                                    editor,
                                    &workspace_entity,
                                    window,
                                    cx,
                                )
                            })
                        })
                        .ok()
                    })
                    .unwrap_or(false);
                if handled {
                    return;
                }

                let Ok(apply_task) = weak_project.update(cx, |project, cx| {
                    project.apply_code_action(buffer, action, true, cx)
                }) else {
                    return;
                };
                if let Ok(transaction) = apply_task.await {
                    Editor::open_project_transaction(
                        &weak_editor,
                        weak_workspace,
                        transaction,
                        title,
                        cx,
                    )
                    .await
                    .log_err();
                }
                return;
            }

            let entries = matching
                .into_iter()
                .map(|action| RefactorThisEntry {
                    kind: None,
                    label: action.lsp_action.title().replace('\n', " "),
                    shortcut: None,
                    section: 0,
                    preferred: action_is_preferred(&action),
                    target: Some(RefactorThisTarget::SingleAction(action)),
                    disabled_reason: None,
                })
                .collect();
            weak_workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace.toggle_modal(window, cx, |_, cx| {
                        RefactorThisModal::new(
                            target_kind.label().trim_end_matches('…').to_string(),
                            entries,
                            weak_editor,
                            buffer,
                            weak_project,
                            weak_workspace.clone(),
                            cx,
                        )
                    });
                })
                .ok();
        })
        .detach();
    }

    pub fn refactor_change_signature(
        &mut self,
        _: &RefactorChangeSignature,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_specific_refactoring(RefactoringKind::ChangeSignature, window, cx);
    }

    pub fn refactor_extract_variable(
        &mut self,
        _: &RefactorExtractVariable,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_specific_refactoring(RefactoringKind::ExtractVariable, window, cx);
    }

    pub fn refactor_extract_constant(
        &mut self,
        _: &RefactorExtractConstant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_specific_refactoring(RefactoringKind::ExtractConstant, window, cx);
    }

    pub fn refactor_extract_method(
        &mut self,
        _: &RefactorExtractMethod,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_specific_refactoring(RefactoringKind::ExtractMethod, window, cx);
    }

    pub fn refactor_inline(
        &mut self,
        _: &RefactorInline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_specific_refactoring(RefactoringKind::Inline, window, cx);
    }

    pub fn refactor_move(
        &mut self,
        _: &RefactorMove,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_specific_refactoring(RefactoringKind::Move, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_action(title: &str, kind: &'static str, disabled: Option<&str>) -> CodeAction {
        CodeAction {
            server_id: lsp::LanguageServerId(0),
            range: text::Anchor::min_max_range_for_buffer(text::BufferId::new(1).unwrap()),
            lsp_action: project::LspAction::Action(Box::new(lsp::CodeAction {
                title: title.to_string(),
                kind: Some(CodeActionKind::new(kind)),
                disabled: disabled.map(|reason| lsp::CodeActionDisabled {
                    reason: reason.to_string(),
                }),
                ..Default::default()
            })),
            resolved: true,
        }
    }

    #[test]
    fn test_classify_gopls_and_rust_analyzer_kinds() {
        // gopls kinds
        assert_eq!(
            classify_refactoring_action(
                Some(&CodeActionKind::new("refactor.extract.variable")),
                "Extract variable",
            ),
            Some(RefactoringKind::ExtractVariable)
        );
        assert_eq!(
            classify_refactoring_action(
                Some(&CodeActionKind::new("refactor.extract.constant")),
                "Extract constant",
            ),
            Some(RefactoringKind::ExtractConstant)
        );
        assert_eq!(
            classify_refactoring_action(
                Some(&CodeActionKind::new("refactor.extract.function")),
                "Extract function",
            ),
            Some(RefactoringKind::ExtractMethod)
        );
        assert_eq!(
            classify_refactoring_action(
                Some(&CodeActionKind::new("refactor.extract.method")),
                "Extract method",
            ),
            Some(RefactoringKind::ExtractMethod)
        );
        assert_eq!(
            classify_refactoring_action(
                Some(&CodeActionKind::new("refactor.inline.call")),
                "Inline call to foo",
            ),
            Some(RefactoringKind::Inline)
        );
        assert_eq!(
            classify_refactoring_action(
                Some(&CodeActionKind::new("refactor.rewrite.changeQuote")),
                "Use raw string literal",
            ),
            None
        );

        // rust-analyzer kinds (generic refactor.extract with descriptive titles)
        assert_eq!(
            classify_refactoring_action(
                Some(&CodeActionKind::new("refactor.extract")),
                "Extract into variable",
            ),
            Some(RefactoringKind::ExtractVariable)
        );
        assert_eq!(
            classify_refactoring_action(
                Some(&CodeActionKind::new("refactor.extract")),
                "Extract into function",
            ),
            Some(RefactoringKind::ExtractMethod)
        );
        assert_eq!(
            classify_refactoring_action(
                Some(&CodeActionKind::new("refactor.extract")),
                "Extract into constant",
            ),
            Some(RefactoringKind::ExtractConstant)
        );
        assert_eq!(
            classify_refactoring_action(
                Some(&CodeActionKind::new("refactor.inline")),
                "Inline variable",
            ),
            Some(RefactoringKind::Inline)
        );
        assert_eq!(
            classify_refactoring_action(
                Some(&CodeActionKind::new("refactor.extract")),
                "Extract module",
            ),
            None
        );

        // tsserver / generic kinds
        assert_eq!(
            classify_refactoring_action(
                Some(&CodeActionKind::new("refactor.extract.constant")),
                "Extract to constant in enclosing scope",
            ),
            Some(RefactoringKind::ExtractVariable)
        );
        assert_eq!(
            classify_refactoring_action(
                Some(&CodeActionKind::new("refactor.move.newFile")),
                "Move to a new file",
            ),
            Some(RefactoringKind::Move)
        );
        assert_eq!(
            classify_refactoring_action(
                Some(&CodeActionKind::new("refactor.rewrite")),
                "Change signature",
            ),
            Some(RefactoringKind::ChangeSignature)
        );
        assert_eq!(
            classify_refactoring_action(
                Some(&CodeActionKind::new("quickfix")),
                "Extract variable",
            ),
            None
        );
    }

    #[test]
    fn test_build_refactor_this_entries_disables_unavailable() {
        let actions = vec![
            test_action("Extract into variable", "refactor.extract", None),
            test_action("Inline call", "refactor.inline.call", None),
            test_action("Extract into function", "refactor.extract", Some("Cannot extract here")),
            test_action("Convert to match", "refactor.rewrite", None),
        ];

        let entries = build_refactor_this_entries(&actions, true);

        let by_kind = |k: RefactoringKind| entries.iter().find(|e| e.kind == Some(k)).unwrap();
        assert!(by_kind(RefactoringKind::Rename).is_enabled());
        assert!(!by_kind(RefactoringKind::ChangeSignature).is_enabled());
        assert!(by_kind(RefactoringKind::ExtractVariable).is_enabled());
        assert!(!by_kind(RefactoringKind::ExtractConstant).is_enabled());
        assert!(!by_kind(RefactoringKind::ExtractMethod).is_enabled());
        assert_eq!(
            by_kind(RefactoringKind::ExtractMethod)
                .disabled_reason
                .as_deref(),
            Some("Cannot extract here")
        );
        assert!(by_kind(RefactoringKind::Inline).is_enabled());
        assert!(!by_kind(RefactoringKind::Move).is_enabled());

        assert!(entries.iter().any(|e| e.kind.is_none() && e.label == "Convert to match"));
    }
}
