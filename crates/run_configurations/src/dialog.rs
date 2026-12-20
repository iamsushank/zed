use std::path::PathBuf;
use std::sync::Arc;

use collections::{HashMap, HashSet};
use fs::Fs;
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    IntoElement, ParentElement, Render, ScrollHandle, SharedString, Styled, Subscription, Task,
    WeakEntity, Window, actions, div, px,
};
use menu::{Cancel, Confirm, SelectNext, SelectPrevious};
use project::Project;
use theme::ActiveTheme;
use ui::{
    Button, ButtonCommon, ButtonStyle, Checkbox, Clickable, Color, ElevationIndex, Icon, IconButton,
    IconName, IconSize, Label, LabelCommon, LabelSize, Tooltip, ToggleState, h_flex, prelude::*,
    v_flex,
};
use ui_input::{ErasedEditorEvent, InputField};
use util::ResultExt;
use workspace::{ModalView, Workspace};

use crate::icons::config_type_icon;
use crate::model::{
    ConfigurationScope, RunConfiguration, RunConfigurationKind, RunConfigurationType,
    ValidationError, ValidationField, join_args, split_args, validate_configurations,
};
use crate::persistence::{
    load_from_inventory, project_tasks_file_path, save_configurations,
};

actions!(
    run_configurations,
    [
        /// Opens the Run/Debug Configurations editor dialog.
        EditConfigurations,
    ]
);

const DIALOG_WIDTH: f32 = 900.;
const DIALOG_HEIGHT: f32 = 600.;
const SIDEBAR_WIDTH: f32 = 250.;
const FORM_LABEL_WIDTH: f32 = 152.;

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace.register_action(|workspace, _: &EditConfigurations, window, cx| {
            open_edit_configurations(workspace, None, window, cx);
        });
    })
    .detach();
}

pub fn open_edit_configurations(
    workspace: &mut Workspace,
    selected_label: Option<SharedString>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    let workspace_handle = cx.weak_entity();
    workspace.toggle_modal(window, cx, move |window, cx| {
        EditConfigurationsDialog::new(workspace_handle, project, selected_label, window, cx)
    });
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TreeRow {
    Group(RunConfigurationType),
    Config(usize),
}

struct FormEditors {
    config_id: usize,
    name: Entity<InputField>,
    cwd: Entity<InputField>,
    generic_command: Entity<InputField>,
    generic_args: Entity<InputField>,
    _subscriptions: Vec<Subscription>,
}

pub struct EditConfigurationsDialog {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    fs: Arc<dyn Fs>,
    project_tasks_path: Option<PathBuf>,
    global_tasks_path: PathBuf,
    original: Vec<RunConfiguration>,
    draft: Vec<RunConfiguration>,
    next_id: usize,
    selected_id: Option<usize>,
    collapsed_groups: HashSet<RunConfigurationType>,
    validation_errors: HashMap<usize, Vec<ValidationError>>,
    save_error: Option<SharedString>,
    saving: bool,
    save_task: Option<Task<()>>,
    form_editors: Option<FormEditors>,
    tree_focus_handle: FocusHandle,
    tree_scroll_handle: ScrollHandle,
    on_saved_selection: Option<Box<dyn FnOnce(Option<SharedString>, &mut App) + 'static>>,
}

impl EventEmitter<DismissEvent> for EditConfigurationsDialog {}

impl ModalView for EditConfigurationsDialog {}

impl Focusable for EditConfigurationsDialog {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.tree_focus_handle.clone()
    }
}

impl EditConfigurationsDialog {
    pub fn new(
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        selected_label: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let project_tasks_path = project_tasks_file_path(project.read(cx), cx);
        let global_tasks_path = paths::tasks_file().clone();
        let fs = project.read(cx).fs().clone();

        let configs = project
            .read(cx)
            .task_store()
            .read(cx)
            .task_inventory()
            .map(|inventory| load_from_inventory(inventory.read(cx), project.read(cx), cx))
            .unwrap_or_default();

        let next_id = configs.iter().map(|c| c.id).max().unwrap_or(0) + 1;
        let selected_id = selected_label
            .as_deref()
            .and_then(|label| configs.iter().find(|c| c.name == label).map(|c| c.id))
            .or_else(|| configs.first().map(|c| c.id));

        let mut dialog = Self {
            workspace,
            project,
            fs,
            project_tasks_path,
            global_tasks_path,
            original: configs.clone(),
            draft: configs,
            next_id,
            selected_id,
            collapsed_groups: HashSet::default(),
            validation_errors: HashMap::default(),
            save_error: None,
            saving: false,
            save_task: None,
            form_editors: None,
            tree_focus_handle: cx.focus_handle(),
            tree_scroll_handle: ScrollHandle::new(),
            on_saved_selection: None,
        };
        dialog.recompute_validation();
        dialog.sync_form_editors(window, cx);
        dialog
    }

    pub fn set_on_saved_selection(
        &mut self,
        callback: impl FnOnce(Option<SharedString>, &mut App) + 'static,
    ) {
        self.on_saved_selection = Some(Box::new(callback));
    }

    fn selected_config(&self) -> Option<&RunConfiguration> {
        let id = self.selected_id?;
        self.draft.iter().find(|c| c.id == id)
    }

    fn selected_config_mut(&mut self) -> Option<&mut RunConfiguration> {
        let id = self.selected_id?;
        self.draft.iter_mut().find(|c| c.id == id)
    }

    fn is_config_dirty(&self, config: &RunConfiguration) -> bool {
        if config.config_type().is_debug() {
            return false;
        }
        match self.original.iter().find(|orig| orig.id == config.id) {
            Some(orig) => {
                orig.scope != config.scope
                    || orig.to_template() != config.to_template()
            }
            None => true,
        }
    }

    fn has_unsaved_changes(&self) -> bool {
        let orig_tasks: Vec<&RunConfiguration> = self
            .original
            .iter()
            .filter(|c| !c.config_type().is_debug())
            .collect();
        let draft_tasks: Vec<&RunConfiguration> = self
            .draft
            .iter()
            .filter(|c| !c.config_type().is_debug())
            .collect();
        if orig_tasks.len() != draft_tasks.len() {
            return true;
        }
        orig_tasks.iter().zip(draft_tasks.iter()).any(|(a, b)| {
            a.id != b.id || a.scope != b.scope || a.to_template() != b.to_template()
        })
    }

    fn recompute_validation(&mut self) {
        self.validation_errors = validate_configurations(&self.draft);
        if let Some(editors) = &self.form_editors {
            // Error state is applied during render/sync.
            let _ = editors.config_id;
        }
    }

    fn error_for(&self, config_id: usize, field: &ValidationField) -> Option<SharedString> {
        self.validation_errors
            .get(&config_id)?
            .iter()
            .find(|error| &error.field == field)
            .map(|error| SharedString::from(error.message.clone()))
    }

    fn build_tree_rows(&self) -> Vec<TreeRow> {
        let mut present_types: Vec<RunConfigurationType> = Vec::new();
        for config in &self.draft {
            let config_type = config.config_type();
            if !present_types.contains(&config_type) {
                present_types.push(config_type);
            }
        }
        present_types.sort_by_key(|config_type| config_type.sort_order());

        let mut rows = Vec::new();
        for config_type in present_types {
            rows.push(TreeRow::Group(config_type));
            if self.collapsed_groups.contains(&config_type) {
                continue;
            }
            for config in &self.draft {
                if config.config_type() == config_type {
                    rows.push(TreeRow::Config(config.id));
                }
            }
        }
        rows
    }

    fn sync_form_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(config) = self.selected_config().cloned() else {
            self.form_editors = None;
            return;
        };

        if self
            .form_editors
            .as_ref()
            .is_some_and(|editors| editors.config_id == config.id)
        {
            self.apply_errors_to_editors(config.id, cx);
            return;
        }

        let name = cx.new(|cx| {
            let field = InputField::new(window, cx, "Configuration name").tab_index(1);
            field.set_text(&config.name, window, cx);
            field
        });
        let cwd = cx.new(|cx| {
            let field = InputField::new(window, cx, "Project root").tab_index(2);
            field.set_text(config.cwd.as_deref().unwrap_or(""), window, cx);
            field
        });

        let (cmd_text, args_text) = match &config.kind {
            RunConfigurationKind::Generic(generic) => {
                (generic.command.clone(), join_args(&generic.arguments))
            }
            _ => {
                let (cmd, args) = config.kind.to_command_and_args();
                (cmd, join_args(&args))
            }
        };
        let generic_command = cx.new(|cx| {
            let field = InputField::new(window, cx, "e.g. make").tab_index(3);
            field.set_text(&cmd_text, window, cx);
            field
        });
        let generic_args = cx.new(|cx| {
            let field = InputField::new(window, cx, "e.g. -j4 all").tab_index(4);
            field.set_text(&args_text, window, cx);
            field
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(subscribe_input(&name, window, cx, |this, text, cx| {
            if let Some(cfg) = this.selected_config_mut() {
                cfg.name = text;
            }
            this.recompute_validation();
            if let Some(id) = this.selected_id {
                this.apply_errors_to_editors(id, cx);
            }
            cx.notify();
        }));
        subscriptions.push(subscribe_input(&cwd, window, cx, |this, text, cx| {
            if let Some(cfg) = this.selected_config_mut() {
                cfg.cwd = if text.trim().is_empty() {
                    None
                } else {
                    Some(text)
                };
            }
            cx.notify();
        }));
        subscriptions.push(subscribe_input(
            &generic_command,
            window,
            cx,
            |this, text, cx| {
                if let Some(cfg) = this.selected_config_mut() {
                    if let RunConfigurationKind::Generic(generic) = &mut cfg.kind {
                        generic.command = text;
                    }
                }
                this.recompute_validation();
                if let Some(id) = this.selected_id {
                    this.apply_errors_to_editors(id, cx);
                }
                cx.notify();
            },
        ));
        subscriptions.push(subscribe_input(
            &generic_args,
            window,
            cx,
            |this, text, cx| {
                if let Some(cfg) = this.selected_config_mut() {
                    if let RunConfigurationKind::Generic(generic) = &mut cfg.kind {
                        generic.arguments = split_args(&text);
                    }
                }
                cx.notify();
            },
        ));

        self.form_editors = Some(FormEditors {
            config_id: config.id,
            name,
            cwd,
            generic_command,
            generic_args,
            _subscriptions: subscriptions,
        });
        self.apply_errors_to_editors(config.id, cx);
    }

    fn apply_errors_to_editors(&self, config_id: usize, cx: &mut Context<Self>) {
        let Some(editors) = &self.form_editors else {
            return;
        };
        if editors.config_id != config_id {
            return;
        }
        let name_error = self.error_for(config_id, &ValidationField::Name);
        editors
            .name
            .update(cx, |field, cx| field.set_error(name_error, cx));
        let command_error = self.error_for(config_id, &ValidationField::Command);
        editors
            .generic_command
            .update(cx, |field, cx| field.set_error(command_error, cx));
    }

    fn select_config(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_id == Some(id) {
            return;
        }
        self.selected_id = Some(id);
        self.sync_form_editors(window, cx);
        cx.notify();
    }

    fn add_configuration(
        &mut self,
        config_type: RunConfigurationType,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_id;
        self.next_id += 1;
        let name = self.unique_name(config_type.default_name());
        let mut config = RunConfiguration::new(id, config_type, name);
        config.scope = if self.project_tasks_path.is_some() {
            ConfigurationScope::Project
        } else {
            ConfigurationScope::Global
        };
        self.collapsed_groups.remove(&config_type);
        self.draft.push(config);
        self.selected_id = Some(id);
        self.recompute_validation();
        self.sync_form_editors(window, cx);
        if let Some(editors) = &self.form_editors {
            let focus_handle = editors.name.focus_handle(cx);
            window.focus(&focus_handle, cx);
        }
        cx.notify();
    }

    fn unique_name(&self, base: &str) -> String {
        if !self.draft.iter().any(|c| c.name == base) {
            return base.to_string();
        }
        for suffix in 2.. {
            let candidate = format!("{base} ({suffix})");
            if !self.draft.iter().any(|c| c.name == candidate) {
                return candidate;
            }
        }
        base.to_string()
    }

    fn remove_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected_id else {
            return;
        };
        let Some(index) = self.draft.iter().position(|c| c.id == id) else {
            return;
        };
        if self.draft[index].config_type().is_debug() {
            return;
        }
        self.draft.remove(index);
        self.selected_id = self
            .draft
            .get(index)
            .or_else(|| index.checked_sub(1).and_then(|i| self.draft.get(i)))
            .map(|c| c.id);
        self.recompute_validation();
        self.sync_form_editors(window, cx);
        cx.notify();
    }

    fn duplicate_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.selected_config().cloned() else {
            return;
        };
        if source.config_type().is_debug() {
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut copy = source;
        copy.id = id;
        copy.name = self.unique_name(&copy.name);
        copy.original_index = None;
        copy.source_path = None;
        if let Some(pos) = self.draft.iter().position(|c| c.id == self.selected_id.unwrap_or(0)) {
            self.draft.insert(pos + 1, copy);
        } else {
            self.draft.push(copy);
        }
        self.selected_id = Some(id);
        self.recompute_validation();
        self.sync_form_editors(window, cx);
        cx.notify();
    }

    fn move_selected(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(id) = self.selected_id else {
            return;
        };
        let Some(current) = self.draft.iter().find(|c| c.id == id) else {
            return;
        };
        if current.config_type().is_debug() {
            return;
        }
        let config_type = current.config_type();
        let siblings: Vec<usize> = self
            .draft
            .iter()
            .enumerate()
            .filter(|(_, c)| c.config_type() == config_type)
            .map(|(i, _)| i)
            .collect();
        let Some(pos_in_siblings) = siblings.iter().position(|&i| self.draft[i].id == id) else {
            return;
        };
        let target_in_siblings = pos_in_siblings as isize + delta;
        if target_in_siblings < 0 || target_in_siblings >= siblings.len() as isize {
            return;
        }
        let a = siblings[pos_in_siblings];
        let b = siblings[target_in_siblings as usize];
        self.draft.swap(a, b);
        cx.notify();
    }

    fn select_adjacent(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let config_ids: Vec<usize> = self
            .build_tree_rows()
            .into_iter()
            .filter_map(|row| match row {
                TreeRow::Config(id) => Some(id),
                TreeRow::Group(_) => None,
            })
            .collect();
        if config_ids.is_empty() {
            return;
        }
        let next_index = match self
            .selected_id
            .and_then(|id| config_ids.iter().position(|&cid| cid == id))
        {
            Some(index) => (index as isize + delta).clamp(0, config_ids.len() as isize - 1) as usize,
            None => 0,
        };
        self.select_config(config_ids[next_index], window, cx);
    }

    fn apply(&mut self, close_on_success: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.recompute_validation();
        if !self.validation_errors.is_empty() {
            if let Some(first_invalid_id) = self
                .draft
                .iter()
                .find(|c| self.validation_errors.contains_key(&c.id))
                .map(|c| c.id)
            {
                self.selected_id = Some(first_invalid_id);
                self.sync_form_editors(window, cx);
            }
            cx.notify();
            return;
        }

        if !self.has_unsaved_changes() {
            if close_on_success {
                self.finish_with_selection(cx);
                cx.emit(DismissEvent);
            }
            return;
        }

        let fs = self.fs.clone();
        let project_tasks_path = self.project_tasks_path.clone();
        let global_tasks_path = self.global_tasks_path.clone();
        let original = self.original.clone();
        let updated = self.draft.clone();

        self.saving = true;
        self.save_error = None;
        cx.notify();

        self.save_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    save_configurations(
                        fs.as_ref(),
                        project_tasks_path.as_deref(),
                        &global_tasks_path,
                        &original,
                        &updated,
                    )
                    .await
                })
                .await;

            this.update(cx, |this, cx| {
                this.saving = false;
                match result {
                    Ok(()) => {
                        this.original = this
                            .draft
                            .iter()
                            .cloned()
                            .map(|mut config| {
                                if !config.config_type().is_debug() {
                                    config.source_path = match config.scope {
                                        ConfigurationScope::Project => {
                                            this.project_tasks_path.clone()
                                        }
                                        ConfigurationScope::Global => {
                                            Some(this.global_tasks_path.clone())
                                        }
                                    };
                                    config.original_template = config.to_template();
                                }
                                config
                            })
                            .collect();
                        if close_on_success {
                            this.finish_with_selection(cx);
                            cx.emit(DismissEvent);
                        } else {
                            cx.notify();
                        }
                    }
                    Err(error) => {
                        this.save_error = Some(SharedString::from(format!("{error:#}")));
                        cx.notify();
                    }
                }
            })
            .log_err();
        }));
    }

    fn finish_with_selection(&mut self, cx: &mut App) {
        let selected_name = self
            .selected_config()
            .map(|c| SharedString::from(c.name.clone()));
        if let Some(callback) = self.on_saved_selection.take() {
            callback(selected_name, cx);
        }
    }

    fn cancel(&mut self, _: &Cancel, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn select_next(&mut self, _: &SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        if self.tree_focus_handle.is_focused(window) {
            self.select_adjacent(1, window, cx);
        }
    }

    fn select_previous(
        &mut self,
        _: &SelectPrevious,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tree_focus_handle.is_focused(window) {
            self.select_adjacent(-1, window, cx);
        }
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.tree_focus_handle.is_focused(window) {
            if let Some(editors) = &self.form_editors {
                let focus_handle = editors.name.focus_handle(cx);
                window.focus(&focus_handle, cx);
            }
        }
    }

    fn render_sidebar_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_editable_selection = self
            .selected_config()
            .is_some_and(|c| !c.config_type().is_debug());

        h_flex()
            .w_full()
            .px_1p5()
            .py_1()
            .gap_0p5()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                IconButton::new("run-config-add", IconName::Plus)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Add New Configuration"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.add_configuration(RunConfigurationType::Generic, window, cx);
                    })),
            )
            .child(
                IconButton::new("run-config-remove", IconName::SquareMinus)
                    .icon_size(IconSize::Small)
                    .disabled(!has_editable_selection)
                    .tooltip(Tooltip::text("Remove Configuration"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.remove_selected(window, cx);
                    })),
            )
            .child(
                IconButton::new("run-config-copy", IconName::Copy)
                    .icon_size(IconSize::Small)
                    .disabled(!has_editable_selection)
                    .tooltip(Tooltip::text("Copy Configuration"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.duplicate_selected(window, cx);
                    })),
            )
            .child(
                IconButton::new("run-config-move-up", IconName::ArrowUp)
                    .icon_size(IconSize::Small)
                    .disabled(!has_editable_selection)
                    .tooltip(Tooltip::text("Move Up"))
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.move_selected(-1, cx);
                    })),
            )
            .child(
                IconButton::new("run-config-move-down", IconName::ArrowDown)
                    .icon_size(IconSize::Small)
                    .disabled(!has_editable_selection)
                    .tooltip(Tooltip::text("Move Down"))
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.move_selected(1, cx);
                    })),
            )
    }

    fn render_tree(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.build_tree_rows();
        let selected_bg = cx.theme().colors().element_selected;
        let hover_bg = cx.theme().colors().ghost_element_hover;

        v_flex()
            .id("run-config-tree")
            .track_focus(&self.tree_focus_handle)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.tree_scroll_handle)
            .py_1()
            .when(rows.is_empty(), |this| {
                this.child(
                    div().px_3().py_2().child(
                        Label::new("No configurations yet. Click + to add one.")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
                )
            })
            .children(rows.into_iter().map(|row| match row {
                TreeRow::Group(config_type) => {
                    let collapsed = self.collapsed_groups.contains(&config_type);
                    let chevron = if collapsed {
                        IconName::ChevronRight
                    } else {
                        IconName::ChevronDown
                    };
                    h_flex()
                        .id(SharedString::from(format!("group-{}", config_type.label())))
                        .w_full()
                        .h(px(24.))
                        .px_2()
                        .gap_1()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, _window, cx| {
                            if this.collapsed_groups.contains(&config_type) {
                                this.collapsed_groups.remove(&config_type);
                            } else {
                                this.collapsed_groups.insert(config_type);
                            }
                            cx.notify();
                        }))
                        .child(
                            Icon::new(chevron)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .child(config_type_icon(config_type, IconSize::Small))
                        .child(
                            Label::new(config_type.label())
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                        .into_any_element()
                }
                TreeRow::Config(id) => {
                    let Some(config) = self.draft.iter().find(|c| c.id == id) else {
                        return div().into_any_element();
                    };
                    let is_selected = self.selected_id == Some(id);
                    let is_dirty = self.is_config_dirty(config);
                    let has_error = self.validation_errors.contains_key(&id);
                    let display_name = if is_dirty {
                        format!("{} *", config.name)
                    } else {
                        config.name.clone()
                    };
                    let mut label = Label::new(display_name)
                        .size(LabelSize::Small)
                        .color(if has_error {
                            Color::Error
                        } else if is_selected {
                            Color::Selected
                        } else {
                            Color::Default
                        });
                    if is_dirty {
                        label = label.weight(FontWeight::BOLD);
                    }

                    h_flex()
                        .id(SharedString::from(format!("config-{id}")))
                        .w_full()
                        .h(px(24.))
                        .pl_6()
                        .pr_2()
                        .gap_1p5()
                        .cursor_pointer()
                        .when(is_selected, |this| this.bg(selected_bg))
                        .when(!is_selected, |this| this.hover(move |s| s.bg(hover_bg)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select_config(id, window, cx);
                            this.tree_focus_handle.focus(window, cx);
                        }))
                        .child(config_type_icon(config.config_type(), IconSize::Small))
                        .child(div().min_w_0().flex_1().child(label))
                        .when(config.scope == ConfigurationScope::Global, |this| {
                            this.child(
                                Label::new("Global")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                        })
                        .into_any_element()
                }
            }))
    }

    fn render_form_row(
        &self,
        label: impl Into<SharedString>,
        content: impl IntoElement,
    ) -> impl IntoElement {
        h_flex()
            .w_full()
            .items_start()
            .gap_3()
            .child(
                div()
                    .w(px(FORM_LABEL_WIDTH))
                    .flex_none()
                    .pt_1p5()
                    .child(Label::new(label).size(LabelSize::Small).color(Color::Muted)),
            )
            .child(div().flex_1().min_w_0().child(content))
    }

    fn render_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(config) = self.selected_config() else {
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(
                    Label::new("Select a configuration or click + to create one.")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element();
        };
        let Some(editors) = &self.form_editors else {
            return div().into_any_element();
        };

        let store_as_project = config.scope == ConfigurationScope::Project;
        let allow_multiple = config.allow_concurrent_runs;
        let has_project_dir = self.project_tasks_path.is_some();

        v_flex()
            .id("run-config-form")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .pb_2()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(config_type_icon(config.config_type(), IconSize::Medium))
                    .child(
                        Label::new(config.config_type().label())
                            .size(LabelSize::Default)
                            .weight(FontWeight::SEMIBOLD),
                    ),
            )
            .child(self.render_form_row("Name:", editors.name.clone()))
            .child(
                self.render_form_row(
                    "",
                    h_flex()
                        .gap_4()
                        .child(
                            Checkbox::new(
                                "store-as-project-file",
                                if store_as_project {
                                    ToggleState::Selected
                                } else {
                                    ToggleState::Unselected
                                },
                            )
                            .label("Store as project file")
                            .disabled(!has_project_dir && !store_as_project)
                            .on_click(cx.listener(|this, state, _window, cx| {
                                if let Some(cfg) = this.selected_config_mut() {
                                    cfg.scope = if matches!(state, ToggleState::Selected) {
                                        ConfigurationScope::Project
                                    } else {
                                        ConfigurationScope::Global
                                    };
                                }
                                cx.notify();
                            })),
                        )
                        .child(
                            Checkbox::new(
                                "allow-multiple-instances",
                                if allow_multiple {
                                    ToggleState::Selected
                                } else {
                                    ToggleState::Unselected
                                },
                            )
                            .label("Allow multiple instances")
                            .on_click(cx.listener(|this, state, _window, cx| {
                                if let Some(cfg) = this.selected_config_mut() {
                                    cfg.allow_concurrent_runs =
                                        matches!(state, ToggleState::Selected);
                                }
                                cx.notify();
                            })),
                        ),
                ),
            )
            .child(self.render_form_row("Command:", editors.generic_command.clone()))
            .child(self.render_form_row("Arguments:", editors.generic_args.clone()))
            .child(self.render_form_row("Working directory:", editors.cwd.clone()))
            .into_any_element()
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let dirty = self.has_unsaved_changes();
        let has_errors = !self.validation_errors.is_empty();
        let can_apply = dirty && !has_errors && !self.saving;
        let can_ok = (!dirty || !has_errors) && !self.saving;

        h_flex()
            .w_full()
            .px_4()
            .py_2p5()
            .border_t_1()
            .border_color(cx.theme().colors().border_variant)
            .justify_between()
            .items_center()
            .child(div().min_w_0().flex_1().when_some(
                self.save_error.clone(),
                |this, error| {
                    this.child(
                        Label::new(error)
                            .size(LabelSize::Small)
                            .color(Color::Error),
                    )
                },
            ))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("run-config-cancel", "Cancel")
                            .style(ButtonStyle::Outlined)
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.save_task = None;
                                cx.emit(DismissEvent);
                            })),
                    )
                    .child(
                        Button::new("run-config-apply", "Apply")
                            .style(ButtonStyle::Outlined)
                            .disabled(!can_apply)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.apply(false, window, cx);
                            })),
                    )
                    .child(
                        Button::new("run-config-ok", "OK")
                            .style(ButtonStyle::Filled)
                            .disabled(!can_ok)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.apply(true, window, cx);
                            })),
                    ),
            )
    }
}

impl Render for EditConfigurationsDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border_color = cx.theme().colors().border;
        let bg_color = cx.theme().colors().elevated_surface_background;
        let sidebar_bg = cx.theme().colors().panel_background;

        v_flex()
            .id("edit-configurations-dialog")
            .key_context("EditConfigurationsDialog")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::confirm))
            .w(px(DIALOG_WIDTH))
            .h(px(DIALOG_HEIGHT))
            .max_w_full()
            .max_h_full()
            .bg(bg_color)
            .border_1()
            .border_color(border_color)
            .rounded_lg()
            .shadow(ElevationIndex::ModalSurface.shadow(cx))
            .overflow_hidden()
            .child(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_2p5()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .justify_between()
                    .child(
                        Label::new("Run/Debug Configurations")
                            .size(LabelSize::Default)
                            .weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        IconButton::new("run-config-close", IconName::Close)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Close"))
                            .on_click(cx.listener(|_, _, _window, cx| {
                                cx.emit(DismissEvent);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        v_flex()
                            .w(px(SIDEBAR_WIDTH))
                            .h_full()
                            .flex_none()
                            .bg(sidebar_bg)
                            .border_r_1()
                            .border_color(cx.theme().colors().border_variant)
                            .child(self.render_sidebar_toolbar(cx))
                            .child(self.render_tree(cx)),
                    )
                    .child(div().flex_1().h_full().min_w_0().child(self.render_form(cx))),
            )
            .child(self.render_footer(cx))
    }
}

fn subscribe_input(
    input: &Entity<InputField>,
    window: &mut Window,
    cx: &mut Context<EditConfigurationsDialog>,
    mut on_change: impl FnMut(&mut EditConfigurationsDialog, String, &mut Context<EditConfigurationsDialog>)
        + 'static,
) -> Subscription {
    let entity = cx.weak_entity();
    let input_weak = input.downgrade();
    let editor = input.read(cx).editor().clone();
    editor.subscribe(
        Box::new(move |event, _window, cx| {
            if !matches!(event, ErasedEditorEvent::BufferEdited) {
                return;
            }
            let Some(text) = input_weak.read_with(cx, |field, cx| field.text(cx)).ok() else {
                return;
            };
            entity
                .update(cx, |this, cx| on_change(this, text, cx))
                .log_err();
        }),
        window,
        cx,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use serde_json::json;
    use workspace::{AppState, MultiWorkspace};

    fn init_test(cx: &mut TestAppContext) -> Arc<AppState> {
        cx.update(|cx| {
            let state = AppState::test(cx);
            AppState::set_global(state.clone(), cx);
            theme::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            super::init(cx);
            state
        })
    }

    #[gpui::test]
    async fn open_dialog_edit_name_and_apply_writes_file(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        let initial = r#"[
  // Keep me
  {
    "label": "Run App",
    "command": "make",
    "args": ["run"]
  }
]
"#;
        app_state
            .fs
            .as_fake()
            .insert_tree(
                "/root",
                json!({
                    ".zed": {
                        "tasks.json": initial
                    }
                }),
            )
            .await;

        let project = Project::test(app_state.fs.clone(), ["/root".as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        cx.run_until_parked();

        workspace.update_in(cx, |workspace, window, cx| {
            open_edit_configurations(workspace, None, window, cx);
        });
        cx.run_until_parked();

        let dialog = workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_modal::<EditConfigurationsDialog>(cx)
                .expect("dialog should be open")
        });

        dialog.update_in(cx, |dialog, window, cx| {
            assert_eq!(dialog.draft.len(), 1);
            assert_eq!(dialog.draft[0].name, "Run App");
            assert!(!dialog.has_unsaved_changes());

            let editors = dialog.form_editors.as_ref().expect("form editors");
            editors
                .name
                .update(cx, |field, cx| field.set_text("Start Server", window, cx));
        });
        cx.run_until_parked();

        dialog.update_in(cx, |dialog, window, cx| {
            assert_eq!(dialog.draft[0].name, "Start Server");
            assert!(dialog.has_unsaved_changes());
            dialog.apply(false, window, cx);
        });
        cx.run_until_parked();

        let saved = app_state
            .fs
            .load(std::path::Path::new("/root/.zed/tasks.json"))
            .await
            .expect("tasks.json readable");
        assert!(saved.contains("// Keep me"));
        assert!(saved.contains("\"Start Server\""));
        dialog.read_with(cx, |dialog, _| {
            assert!(!dialog.has_unsaved_changes());
        });
    }
}
