use std::path::PathBuf;
use std::sync::Arc;

use collections::{HashMap, HashSet};
use editor::{Editor, EditorElement, EditorStyle};
use fs::Fs;
use gpui::{
    App, ClipboardItem, Context, DismissEvent, Entity, EntityId, EventEmitter, FocusHandle,
    Focusable, FontStyle, FontWeight, Global, IntoElement, KeyDownEvent, ParentElement,
    PathPromptOptions, Render, ScrollHandle, SharedString, Styled, Subscription, Task, TextStyle,
    WeakEntity, Window, actions, div, px, relative,
};
use menu::{Cancel, Confirm, SelectNext, SelectPrevious};
use project::Project;
use task::{BeforeLaunchTask, TaskTemplate};
use theme::ActiveTheme;
use ui::{
    Button, ButtonCommon, ButtonSize, ButtonStyle, Clickable, Color, ContextMenu, ElevationIndex,
    Icon, IconButton, IconName, IconSize, PopoverMenu, ToggleButtonGroup, ToggleButtonGroupStyle,
    ToggleButtonSimple, Tooltip, h_flex, prelude::*, v_flex,
};
use ui_input::{ErasedEditorEvent, InputField};
use util::ResultExt;
use workspace::{ModalView, OpenOptions, Workspace};

use crate::icons::{config_icon, config_type_icon};
use crate::model::{
    CargoCommand, ConfigurationScope, DebugConfig, GoRunKind, GoTestKind, RunConfiguration,
    RunConfigurationKind, RunConfigurationType, ShellScriptMode, ValidationError, ValidationField,
    join_args, split_args, validate_configurations,
};
use crate::persistence::{
    load_from_inventory, load_npm_scripts, project_debug_file_path, project_root_dir,
    project_tasks_file_path, save_configurations,
};

actions!(
    run_configurations,
    [
        /// Opens the Run/Debug Configurations editor dialog.
        EditConfigurations,
    ]
);

const DIALOG_WIDTH: f32 = 860.;
const DIALOG_BODY_HEIGHT: f32 = 520.;
const DIALOG_TITLE_BAR_HEIGHT: f32 = if cfg!(target_os = "macos") { 40. } else { 32. };
const SIDEBAR_WIDTH: f32 = 258.;
const FORM_LABEL_WIDTH: f32 = 152.;
const ADD_POPUP_WIDTH: f32 = 280.;
const CONTROL_HEIGHT: f32 = 28.;
const CONTROL_RADIUS: f32 = 4.;
const DIALOG_RADIUS: f32 = 10.;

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
    let selected_label = selected_label.or_else(|| selected_configuration(&project, cx));
    let workspace_handle = cx.weak_entity();
    workspace.toggle_modal(window, cx, move |window, cx| {
        EditConfigurationsDialog::new(workspace_handle, project, selected_label, window, cx)
    });
}

/// A runnable target found in the project rather than declared in a tasks file.
#[derive(Clone)]
pub struct DetectedConfiguration {
    pub template: TaskTemplate,
    /// The name the toolbar shows, with the template's variables filled in.
    pub display_label: String,
}

// Resolving the targets needs the task contexts the toolbar has already built, so it shares them
// here instead of the dialog asking the language servers again.
#[derive(Default)]
struct DetectedConfigurations(HashMap<EntityId, Vec<DetectedConfiguration>>);

impl Global for DetectedConfigurations {}

#[derive(Default)]
struct SelectedConfigurations(HashMap<EntityId, SharedString>);

impl Global for SelectedConfigurations {}

pub fn set_detected_configurations(
    project: &Entity<Project>,
    detected: Vec<DetectedConfiguration>,
    cx: &mut App,
) {
    cx.default_global::<DetectedConfigurations>()
        .0
        .insert(project.entity_id(), detected);
}

pub fn set_selected_configuration(
    project: &Entity<Project>,
    selected: Option<SharedString>,
    cx: &mut App,
) {
    let selections = &mut cx.default_global::<SelectedConfigurations>().0;
    match selected {
        Some(label) => {
            selections.insert(project.entity_id(), label);
        }
        None => {
            selections.remove(&project.entity_id());
        }
    }
}

pub fn selected_configuration(project: &Entity<Project>, cx: &App) -> Option<SharedString> {
    cx.try_global::<SelectedConfigurations>()
        .and_then(|selections| selections.0.get(&project.entity_id()))
        .cloned()
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TreeRow {
    Group(RunConfigurationType),
    Config(usize),
}

struct EnvRowEditors {
    key: Entity<InputField>,
    value: Entity<InputField>,
    _subscriptions: Vec<Subscription>,
}

struct FormEditors {
    config_id: usize,
    name: Entity<InputField>,
    cwd: Entity<InputField>,
    env: Entity<InputField>,
    // Go Build
    go_target: Entity<InputField>,
    go_program_args: Entity<InputField>,
    go_tool_args: Entity<InputField>,
    // Go Test
    go_test_target: Entity<InputField>,
    go_test_pattern: Entity<InputField>,
    go_test_extra_args: Entity<InputField>,
    // Cargo
    cargo_custom_subcommand: Entity<InputField>,
    cargo_args: Entity<InputField>,
    // Shell Script
    shell_script: Entity<InputField>,
    shell_interpreter: Entity<InputField>,
    shell_args: Entity<InputField>,
    // npm
    npm_script: Entity<InputField>,
    npm_args: Entity<InputField>,
    // Generic
    generic_command: Entity<InputField>,
    generic_args: Entity<InputField>,
    // Shared env table (shown inside EnvDialog)
    env_rows: Vec<EnvRowEditors>,
    env_files: Entity<InputField>,
    input_file: Entity<InputField>,
    /// One for each step before the launch that is a shell command.
    before_launch_commands: HashMap<usize, (Entity<InputField>, Subscription)>,
    _subscriptions: Vec<Subscription>,
}

/// A row of the form that is hidden until it has a value or is chosen under "Modify options".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FormOption {
    InputFile,
    EnvFiles,
}

impl FormOption {
    fn label(self) -> &'static str {
        match self {
            Self::InputFile => "Redirect input",
            Self::EnvFiles => "Paths to \".env\" files",
        }
    }
}

struct AddPopupState {
    search_input: Entity<InputField>,
    query: String,
    selected_index: usize,
    _subscription: Subscription,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AddPopupRow {
    Group(&'static str),
    Type {
        config_type: RunConfigurationType,
        nested: bool,
    },
}

impl AddPopupState {
    #[cfg(test)]
    fn filtered_types(&self) -> Vec<RunConfigurationType> {
        let query = self.query.trim().to_lowercase();
        RunConfigurationType::CREATABLE
            .iter()
            .copied()
            .filter(|config_type| {
                query.is_empty() || config_type.label().to_lowercase().contains(&query)
            })
            .collect()
    }

    fn rows(&self) -> Vec<AddPopupRow> {
        let query = self.query.trim().to_lowercase();
        let matches = |config_type: RunConfigurationType, group: Option<&str>| {
            query.is_empty()
                || config_type.label().to_lowercase().contains(&query)
                || group.is_some_and(|g| g.to_lowercase().contains(&query))
        };

        let mut rows = Vec::new();
        let go_members: Vec<RunConfigurationType> =
            [RunConfigurationType::GoBuild, RunConfigurationType::GoTest]
                .into_iter()
                .filter(|&t| matches(t, Some("Go")))
                .collect();
        if !go_members.is_empty() {
            rows.push(AddPopupRow::Group("Go"));
            for config_type in go_members {
                rows.push(AddPopupRow::Type {
                    config_type,
                    nested: true,
                });
            }
        }

        let mut standalone: Vec<RunConfigurationType> = [
            RunConfigurationType::Cargo,
            RunConfigurationType::Npm,
            RunConfigurationType::Generic,
            RunConfigurationType::ShellScript,
        ]
        .into_iter()
        .filter(|&t| matches(t, None))
        .collect();
        standalone.sort_by_key(|t| t.label().to_lowercase());
        for config_type in standalone {
            rows.push(AddPopupRow::Type {
                config_type,
                nested: false,
            });
        }
        rows
    }

    fn selectable_types(&self) -> Vec<RunConfigurationType> {
        self.rows()
            .into_iter()
            .filter_map(|row| match row {
                AddPopupRow::Type { config_type, .. } => Some(config_type),
                AddPopupRow::Group(_) => None,
            })
            .collect()
    }
}

pub struct EditConfigurationsDialog {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    fs: Arc<dyn Fs>,
    project_root: Option<PathBuf>,
    project_tasks_path: Option<PathBuf>,
    global_tasks_path: PathBuf,
    original: Vec<RunConfiguration>,
    draft: Vec<RunConfiguration>,
    /// Configurations that are in no file yet, by id, with the label the toolbar knows them by.
    /// One is written only once it has been changed here.
    detected: HashMap<usize, SharedString>,
    next_id: usize,
    selected_id: Option<usize>,
    collapsed_groups: HashSet<RunConfigurationType>,
    validation_errors: HashMap<usize, Vec<ValidationError>>,
    save_error: Option<SharedString>,
    saving: bool,
    save_task: Option<Task<()>>,
    npm_scripts: Option<Vec<String>>,
    npm_load_task: Option<Task<()>>,
    add_popup: Option<AddPopupState>,
    modify_menu_open: bool,
    before_launch_expanded: bool,
    shown_options: HashSet<FormOption>,
    /// The names by which steps before a launch know configurations that are in no file yet.
    names_of_new: HashMap<usize, String>,
    env_dialog_open: bool,
    env_selected_row: Option<usize>,
    system_env: Option<Vec<(String, String)>>,
    suppress_env_sync: bool,
    form_editors: Option<FormEditors>,
    tree_focus_handle: FocusHandle,
    tree_scroll_handle: ScrollHandle,
    on_saved_selection: Option<Box<dyn FnOnce(Option<SharedString>, &mut App) + 'static>>,
    on_launch: Option<Box<dyn FnOnce(SharedString, bool, &mut Window, &mut App) + 'static>>,
    pending_launch: Option<(SharedString, bool)>,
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
        let project_root = project_root_dir(project.read(cx), cx);
        let project_tasks_path = project_tasks_file_path(project.read(cx), cx);
        let global_tasks_path = paths::tasks_file().clone();
        let fs = project.read(cx).fs().clone();

        let mut configs = project
            .read(cx)
            .task_store()
            .read(cx)
            .task_inventory()
            .map(|inventory| load_from_inventory(inventory.read(cx), project.read(cx), cx))
            .unwrap_or_default();

        let mut next_id = configs.iter().map(|c| c.id).max().unwrap_or(0) + 1;
        let mut detected = HashMap::default();
        let found = cx
            .try_global::<DetectedConfigurations>()
            .and_then(|detected| detected.0.get(&project.entity_id()))
            .cloned()
            .unwrap_or_default();
        for DetectedConfiguration {
            mut template,
            display_label,
        } in found
        {
            if configs
                .iter()
                .any(|c| c.name == template.label || c.name == display_label)
            {
                continue;
            }
            let label = SharedString::from(std::mem::replace(&mut template.label, display_label));
            configs.push(RunConfiguration::from_template(
                next_id,
                template,
                ConfigurationScope::Project,
                None,
                None,
            ));
            detected.insert(next_id, label);
            next_id += 1;
        }
        let selected_id = selected_label
            .as_ref()
            .and_then(|selected| {
                detected
                    .iter()
                    .find_map(|(id, label)| (label == selected).then_some(*id))
                    .or_else(|| {
                        configs
                            .iter()
                            .find(|c| c.name == selected.as_ref())
                            .map(|c| c.id)
                    })
            })
            .or_else(|| configs.first().map(|c| c.id));

        let mut dialog = Self {
            workspace,
            project,
            fs,
            project_root,
            project_tasks_path,
            global_tasks_path,
            original: configs.clone(),
            draft: configs,
            detected,
            next_id,
            selected_id,
            collapsed_groups: HashSet::default(),
            validation_errors: HashMap::default(),
            save_error: None,
            saving: false,
            save_task: None,
            npm_scripts: None,
            npm_load_task: None,
            add_popup: None,
            modify_menu_open: false,
            before_launch_expanded: false,
            shown_options: HashSet::default(),
            names_of_new: HashMap::default(),
            env_dialog_open: false,
            env_selected_row: None,
            system_env: None,
            suppress_env_sync: false,
            form_editors: None,
            tree_focus_handle: cx.focus_handle(),
            tree_scroll_handle: ScrollHandle::new(),
            on_saved_selection: None,
            on_launch: None,
            pending_launch: None,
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

    pub fn set_on_launch(
        &mut self,
        callback: impl FnOnce(SharedString, bool, &mut Window, &mut App) + 'static,
    ) {
        self.on_launch = Some(Box::new(callback));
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
            Some(orig) => orig.scope != config.scope || orig.to_template() != config.to_template(),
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
        orig_tasks
            .iter()
            .zip(draft_tasks.iter())
            .any(|(a, b)| a.id != b.id || a.scope != b.scope || a.to_template() != b.to_template())
    }

    fn recompute_validation(&mut self) {
        let mut errors = validate_configurations(&self.draft);
        // A detected target that was left alone is not saved, so it must not block saving.
        errors.retain(|id, _| {
            !self
                .draft
                .iter()
                .any(|config| config.id == *id && self.is_untouched_detected(config))
        });
        self.validation_errors = errors;
    }

    fn is_untouched_detected(&self, config: &RunConfiguration) -> bool {
        self.detected.contains_key(&config.id) && !self.is_config_dirty(config)
    }

    /// The label that selects and launches `config` outside this dialog.
    fn label_of(&self, config: &RunConfiguration) -> SharedString {
        self.detected
            .get(&config.id)
            .filter(|_| self.is_untouched_detected(config))
            .cloned()
            .unwrap_or_else(|| SharedString::from(config.name.clone()))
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

    fn ensure_npm_scripts_loaded(&mut self, cx: &mut Context<Self>) {
        if self.npm_scripts.is_some() || self.npm_load_task.is_some() {
            return;
        }
        let Some(root) = self.project_root.clone() else {
            self.npm_scripts = Some(Vec::new());
            return;
        };
        let fs = self.fs.clone();
        self.npm_load_task = Some(cx.spawn(async move |this, cx| {
            let scripts = cx
                .background_executor()
                .spawn(async move { load_npm_scripts(fs.as_ref(), &root).await })
                .await;
            this.update(cx, |this, cx| {
                this.npm_scripts = Some(scripts);
                this.npm_load_task = None;
                cx.notify();
            })
            .log_err();
        }));
    }

    fn make_env_row_editors(
        index: usize,
        key_text: &str,
        value_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> EnvRowEditors {
        let key = cx.new(|cx| {
            let field = InputField::new(window, cx, "NAME");
            field.set_text(key_text, window, cx);
            field
        });
        let value = cx.new(|cx| {
            let field = InputField::new(window, cx, "value");
            field.set_text(value_text, window, cx);
            field
        });
        let subscriptions = vec![
            subscribe_input_with_window(&key, window, cx, move |this, text, window, cx| {
                if let Some(cfg) = this.selected_config_mut() {
                    if let Some((k, _)) = cfg.env.get_mut(index) {
                        *k = text;
                    }
                }
                this.sync_env_summary_text(window, cx);
                this.recompute_validation();
                if let Some(id) = this.selected_id {
                    this.apply_errors_to_editors(id, cx);
                }
                cx.notify();
            }),
            subscribe_input_with_window(&value, window, cx, move |this, text, window, cx| {
                if let Some(cfg) = this.selected_config_mut() {
                    if let Some((_, v)) = cfg.env.get_mut(index) {
                        *v = text;
                    }
                }
                this.sync_env_summary_text(window, cx);
                cx.notify();
            }),
        ];
        EnvRowEditors {
            key,
            value,
            _subscriptions: subscriptions,
        }
    }

    fn sync_env_summary_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self.selected_config().map(|c| format_env(&c.env)) else {
            return;
        };
        let Some(env_field) = self.form_editors.as_ref().map(|e| e.env.clone()) else {
            return;
        };
        self.suppress_env_sync = true;
        env_field.update(cx, |field, cx| {
            field.set_text(&text, window, cx);
        });
        self.suppress_env_sync = false;
    }

    fn open_env_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.system_env.is_none() {
            let mut vars: Vec<(String, String)> = std::env::vars().collect();
            vars.sort_by(|a, b| a.0.cmp(&b.0));
            self.system_env = Some(vars);
        }
        self.env_selected_row = None;
        self.modify_menu_open = false;
        self.env_dialog_open = true;
        self.rebuild_env_editors(window, cx);
        cx.notify();
    }

    fn close_env_dialog(&mut self, cx: &mut Context<Self>) {
        self.env_dialog_open = false;
        self.env_selected_row = None;
        cx.notify();
    }

    fn paste_env_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let pasted = parse_env(&text);
        if pasted.is_empty() {
            return;
        }
        if let Some(cfg) = self.selected_config_mut() {
            for (k, v) in pasted {
                if let Some((_, existing)) = cfg.env.iter_mut().find(|(ek, _)| ek == &k) {
                    *existing = v;
                } else {
                    cfg.env.push((k, v));
                }
            }
        }
        self.recompute_validation();
        self.rebuild_env_editors(window, cx);
        self.sync_env_summary_text(window, cx);
        cx.notify();
    }

    fn copy_env_rows(&self, only_selected: bool, cx: &mut Context<Self>) {
        let Some(cfg) = self.selected_config() else {
            return;
        };
        let text = if only_selected {
            if let Some(index) = self.env_selected_row {
                cfg.env
                    .get(index)
                    .map(|(k, v)| format!("{k}={v}"))
                    .unwrap_or_default()
            } else {
                cfg.env
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        } else {
            self.system_env
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn rebuild_env_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(env) = self.selected_config().map(|c| c.env.clone()) else {
            return;
        };
        let rows = env
            .iter()
            .enumerate()
            .map(|(index, (key, value))| Self::make_env_row_editors(index, key, value, window, cx))
            .collect();
        if let Some(editors) = &mut self.form_editors {
            editors.env_rows = rows;
        }
        if let Some(id) = self.selected_id {
            self.apply_errors_to_editors(id, cx);
        }
    }

    fn shows_option(&self, option: FormOption) -> bool {
        self.shown_options.contains(&option)
            || self.selected_config().is_some_and(|config| match option {
                FormOption::InputFile => config.input_file.is_some(),
                FormOption::EnvFiles => !config.env_files.is_empty(),
            })
    }

    fn toggle_option(&mut self, option: FormOption, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.form_editors.as_ref().map(|editors| match option {
            FormOption::InputFile => editors.input_file.clone(),
            FormOption::EnvFiles => editors.env_files.clone(),
        });
        let Some(editor) = editor else {
            return;
        };
        if self.shows_option(option) {
            self.shown_options.remove(&option);
            if let Some(config) = self.selected_config_mut() {
                match option {
                    FormOption::InputFile => config.input_file = None,
                    FormOption::EnvFiles => config.env_files.clear(),
                }
            }
            editor.update(cx, |field, cx| field.set_text("", window, cx));
        } else {
            self.shown_options.insert(option);
            window.focus(&editor.focus_handle(cx), cx);
        }
        self.modify_menu_open = false;
        cx.notify();
    }

    fn browse_for_option(
        &mut self,
        option: FormOption,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: option == FormOption::EnvFiles,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let Some(paths) = paths.await?? else {
                return anyhow::Ok(());
            };
            this.update_in(cx, |this, window, cx| {
                this.add_paths_to_option(option, paths, window, cx);
            })
        })
        .detach_and_log_err(cx);
    }

    fn add_paths_to_option(
        &mut self,
        option: FormOption,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = paths.into_iter().map(|path| {
            let relative = self
                .project_root
                .as_ref()
                .and_then(|root| path.strip_prefix(root).ok());
            relative.unwrap_or(&path).to_string_lossy().into_owned()
        });
        let mut all = match (option, self.selected_config()) {
            (FormOption::EnvFiles, Some(config)) => config.env_files.clone(),
            _ => Vec::new(),
        };
        for path in paths {
            if !all.contains(&path) {
                all.push(path);
            }
        }
        let Some(editors) = &self.form_editors else {
            return;
        };
        let editor = match option {
            FormOption::InputFile => &editors.input_file,
            FormOption::EnvFiles => &editors.env_files,
        };
        // The change of the text changes the configuration.
        editor
            .clone()
            .update(cx, |field, cx| field.set_text(&all.join(";"), window, cx));
    }

    /// The name by which steps before a launch know `config`. A rename reaches them on saving.
    fn reference_name<'a>(&'a self, config: &'a RunConfiguration) -> &'a str {
        self.original
            .iter()
            .find(|original| original.id == config.id && !self.detected.contains_key(&config.id))
            .map(|original| original.name.as_str())
            .or_else(|| self.names_of_new.get(&config.id).map(String::as_str))
            .unwrap_or(&config.name)
    }

    /// The configurations that can run before the selected one.
    fn runnable_before_selected(&self) -> Vec<&RunConfiguration> {
        self.draft
            .iter()
            .filter(|config| {
                Some(config.id) != self.selected_id
                    && !config.config_type().is_debug()
                    && !self.is_untouched_detected(config)
            })
            .collect()
    }

    fn draft_with_renamed_references(&self) -> Vec<RunConfiguration> {
        let mut draft = self.draft.clone();
        for step in draft
            .iter_mut()
            .flat_map(|config| config.before_launch.iter_mut())
        {
            if let BeforeLaunchTask::Run(target) = step
                && let Some(config) = self
                    .draft
                    .iter()
                    .find(|config| self.reference_name(config) == target)
            {
                *target = config.name.trim().to_owned();
            }
        }
        draft
    }

    fn add_before_launch_run(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(config) = self.draft.iter().find(|config| config.id == id) else {
            return;
        };
        let name = self.reference_name(config).to_owned();
        self.names_of_new.insert(id, name.clone());
        self.change_before_launch(window, cx, |steps| steps.push(BeforeLaunchTask::Run(name)));
    }

    fn add_before_launch_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.change_before_launch(window, cx, |steps| {
            steps.push(BeforeLaunchTask::Command(String::new()))
        });
        let last = self
            .selected_config()
            .and_then(|config| config.before_launch.len().checked_sub(1));
        if let Some(editors) = &self.form_editors
            && let Some((editor, _)) =
                last.and_then(|last| editors.before_launch_commands.get(&last))
        {
            window.focus(&editor.focus_handle(cx), cx);
        }
    }

    fn change_before_launch(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Vec<BeforeLaunchTask>),
    ) {
        let Some(config) = self.selected_config_mut() else {
            return;
        };
        change(&mut config.before_launch);
        let editors = Self::before_launch_editors(&config.before_launch.clone(), window, cx);
        if let Some(form_editors) = &mut self.form_editors {
            form_editors.before_launch_commands = editors;
        }
        self.before_launch_expanded = true;
        self.refresh_validation_and_notify(cx);
    }

    fn before_launch_editors(
        steps: &[BeforeLaunchTask],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> HashMap<usize, (Entity<InputField>, Subscription)> {
        let mut editors = HashMap::default();
        for (index, step) in steps.iter().enumerate() {
            let BeforeLaunchTask::Command(command) = step else {
                continue;
            };
            let editor = new_input(window, cx, "Shell command, e.g. make generate", 14, command);
            let subscription = subscribe_input(&editor, window, cx, move |this, text, cx| {
                if let Some(BeforeLaunchTask::Command(command)) = this
                    .selected_config_mut()
                    .and_then(|config| config.before_launch.get_mut(index))
                {
                    *command = text;
                }
                this.refresh_validation_and_notify(cx);
            });
            editors.insert(index, (editor, subscription));
        }
        editors
    }

    fn sync_form_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(config) = self.selected_config().cloned() else {
            self.form_editors = None;
            return;
        };

        if matches!(config.kind, RunConfigurationKind::Npm(_)) {
            self.ensure_npm_scripts_loaded(cx);
        }

        if self
            .form_editors
            .as_ref()
            .is_some_and(|editors| editors.config_id == config.id)
        {
            self.apply_errors_to_editors(config.id, cx);
            return;
        }

        self.shown_options.clear();
        self.before_launch_expanded = !config.before_launch.is_empty();
        let env_files = new_input(
            window,
            cx,
            ".env;config/local.env",
            12,
            &config.env_files.join(";"),
        );
        let input_file = new_input(
            window,
            cx,
            "Path from the project root",
            13,
            config.input_file.as_deref().unwrap_or(""),
        );
        let before_launch_commands = Self::before_launch_editors(&config.before_launch, window, cx);

        let name = cx.new(|cx| {
            let field = InputField::new(window, cx, "Configuration name").tab_index(1);
            field.set_text(&config.name, window, cx);
            field
        });
        let cwd = cx.new(|cx| {
            let field = InputField::new(window, cx, "Project root").tab_index(10);
            field.set_text(config.cwd.as_deref().unwrap_or(""), window, cx);
            field
        });
        let env_text = format_env(&config.env);
        let env = cx.new(|cx| {
            let field = InputField::new(window, cx, "VAR=value; VAR1=value1").tab_index(11);
            field.set_text(&env_text, window, cx);
            field
        });

        let (go_target_val, go_prog_args_val, go_tool_args_val) = match &config.kind {
            RunConfigurationKind::GoBuild(go) => (
                go.target.clone(),
                join_args(&go.program_args),
                join_args(&go.go_tool_args),
            ),
            _ => (String::new(), String::new(), String::new()),
        };
        let go_target = new_input(
            window,
            cx,
            "e.g. ./cmd/server or main.go",
            3,
            &go_target_val,
        );
        let go_program_args = new_input(
            window,
            cx,
            "Arguments passed to program",
            4,
            &go_prog_args_val,
        );
        let go_tool_args = new_input(window, cx, "e.g. -race -tags dev", 5, &go_tool_args_val);

        let (go_test_target_val, go_test_pattern_val, go_test_extra_val) = match &config.kind {
            RunConfigurationKind::GoTest(go_test) => (
                go_test.target.clone(),
                go_test.pattern.clone(),
                join_args(&go_test.extra_args),
            ),
            _ => (String::new(), String::new(), String::new()),
        };
        let go_test_target = new_input(window, cx, "e.g. ./... or ./pkg", 3, &go_test_target_val);
        let go_test_pattern = new_input(window, cx, "e.g. ^TestMyFunc$", 4, &go_test_pattern_val);
        let go_test_extra_args = new_input(window, cx, "e.g. -v -count=1", 5, &go_test_extra_val);

        let (cargo_custom_val, cargo_args_val) = match &config.kind {
            RunConfigurationKind::Cargo(cargo) => (
                match &cargo.subcommand {
                    CargoCommand::Custom(custom) => custom.clone(),
                    _ => String::new(),
                },
                join_args(&cargo.arguments),
            ),
            _ => (String::new(), String::new()),
        };
        let cargo_custom_subcommand =
            new_input(window, cx, "e.g. clippy or doc", 3, &cargo_custom_val);
        let cargo_args = new_input(
            window,
            cx,
            "e.g. --release --all-targets",
            4,
            &cargo_args_val,
        );

        let (shell_script_val, shell_interp_val, shell_args_val) = match &config.kind {
            RunConfigurationKind::ShellScript(shell) => (
                shell.script.clone(),
                shell.interpreter.clone(),
                join_args(&shell.arguments),
            ),
            _ => (String::new(), String::new(), String::new()),
        };
        let shell_script = new_input(
            window,
            cx,
            "echo hello or ./script.sh",
            3,
            &shell_script_val,
        );
        let shell_interpreter = new_input(window, cx, "/bin/sh", 4, &shell_interp_val);
        let shell_args = new_input(window, cx, "Script arguments", 5, &shell_args_val);

        let (npm_script_val, npm_args_val) = match &config.kind {
            RunConfigurationKind::Npm(npm) => (npm.script.clone(), join_args(&npm.arguments)),
            _ => (String::new(), String::new()),
        };
        let npm_script = new_input(window, cx, "e.g. dev, build, test", 3, &npm_script_val);
        let npm_args = new_input(window, cx, "e.g. --port 3000", 4, &npm_args_val);

        let (cmd_text, args_text) = match &config.kind {
            RunConfigurationKind::Generic(generic) => {
                (generic.command.clone(), join_args(&generic.arguments))
            }
            _ => (String::new(), String::new()),
        };
        let generic_command = new_input(window, cx, "e.g. make", 3, &cmd_text);
        let generic_args = new_input(window, cx, "e.g. -j4 all", 4, &args_text);

        let env_rows = config
            .env
            .iter()
            .enumerate()
            .map(|(index, (key, value))| Self::make_env_row_editors(index, key, value, window, cx))
            .collect();

        let subscriptions = vec![
            subscribe_input(&name, window, cx, |this, text, cx| {
                if let Some(cfg) = this.selected_config_mut() {
                    cfg.name = text;
                }
                this.refresh_validation_and_notify(cx);
            }),
            subscribe_input(&cwd, window, cx, |this, text, cx| {
                if let Some(cfg) = this.selected_config_mut() {
                    cfg.cwd = if text.trim().is_empty() {
                        None
                    } else {
                        Some(text)
                    };
                }
                cx.notify();
            }),
            subscribe_input(&env, window, cx, |this, text, cx| {
                if this.suppress_env_sync {
                    return;
                }
                let parsed = parse_env(&text);
                if let Some(cfg) = this.selected_config_mut() {
                    cfg.env = parsed;
                }
                this.recompute_validation();
                if let Some(id) = this.selected_id {
                    this.apply_errors_to_editors(id, cx);
                }
                cx.notify();
            }),
            subscribe_input(&env_files, window, cx, |this, text, cx| {
                if let Some(config) = this.selected_config_mut() {
                    config.env_files = text
                        .split(';')
                        .map(str::trim)
                        .filter(|path| !path.is_empty())
                        .map(ToOwned::to_owned)
                        .collect();
                }
                cx.notify();
            }),
            subscribe_input(&input_file, window, cx, |this, text, cx| {
                if let Some(config) = this.selected_config_mut() {
                    let path = text.trim();
                    config.input_file = (!path.is_empty()).then(|| path.to_owned());
                }
                cx.notify();
            }),
            subscribe_input(&go_target, window, cx, |this, text, cx| {
                if let Some(RunConfigurationKind::GoBuild(go)) =
                    this.selected_config_mut().map(|c| &mut c.kind)
                {
                    go.target = text;
                }
                this.refresh_validation_and_notify(cx);
            }),
            subscribe_input(&go_program_args, window, cx, |this, text, cx| {
                if let Some(RunConfigurationKind::GoBuild(go)) =
                    this.selected_config_mut().map(|c| &mut c.kind)
                {
                    go.program_args = split_args(&text);
                }
                cx.notify();
            }),
            subscribe_input(&go_tool_args, window, cx, |this, text, cx| {
                if let Some(RunConfigurationKind::GoBuild(go)) =
                    this.selected_config_mut().map(|c| &mut c.kind)
                {
                    go.go_tool_args = split_args(&text);
                }
                cx.notify();
            }),
            subscribe_input(&go_test_target, window, cx, |this, text, cx| {
                if let Some(RunConfigurationKind::GoTest(go_test)) =
                    this.selected_config_mut().map(|c| &mut c.kind)
                {
                    go_test.target = text;
                }
                this.refresh_validation_and_notify(cx);
            }),
            subscribe_input(&go_test_pattern, window, cx, |this, text, cx| {
                if let Some(RunConfigurationKind::GoTest(go_test)) =
                    this.selected_config_mut().map(|c| &mut c.kind)
                {
                    go_test.pattern = text;
                }
                this.refresh_validation_and_notify(cx);
            }),
            subscribe_input(&go_test_extra_args, window, cx, |this, text, cx| {
                if let Some(RunConfigurationKind::GoTest(go_test)) =
                    this.selected_config_mut().map(|c| &mut c.kind)
                {
                    go_test.extra_args = split_args(&text);
                }
                cx.notify();
            }),
            subscribe_input(&cargo_custom_subcommand, window, cx, |this, text, cx| {
                if let Some(RunConfigurationKind::Cargo(cargo)) =
                    this.selected_config_mut().map(|c| &mut c.kind)
                {
                    cargo.subcommand = CargoCommand::Custom(text);
                }
                this.refresh_validation_and_notify(cx);
            }),
            subscribe_input(&cargo_args, window, cx, |this, text, cx| {
                if let Some(RunConfigurationKind::Cargo(cargo)) =
                    this.selected_config_mut().map(|c| &mut c.kind)
                {
                    cargo.arguments = split_args(&text);
                }
                cx.notify();
            }),
            subscribe_input(&shell_script, window, cx, |this, text, cx| {
                if let Some(RunConfigurationKind::ShellScript(shell)) =
                    this.selected_config_mut().map(|c| &mut c.kind)
                {
                    shell.script = text;
                }
                this.refresh_validation_and_notify(cx);
            }),
            subscribe_input(&shell_interpreter, window, cx, |this, text, cx| {
                if let Some(RunConfigurationKind::ShellScript(shell)) =
                    this.selected_config_mut().map(|c| &mut c.kind)
                {
                    shell.interpreter = text;
                }
                this.refresh_validation_and_notify(cx);
            }),
            subscribe_input(&shell_args, window, cx, |this, text, cx| {
                if let Some(RunConfigurationKind::ShellScript(shell)) =
                    this.selected_config_mut().map(|c| &mut c.kind)
                {
                    shell.arguments = split_args(&text);
                }
                cx.notify();
            }),
            subscribe_input(&npm_script, window, cx, |this, text, cx| {
                if let Some(RunConfigurationKind::Npm(npm)) =
                    this.selected_config_mut().map(|c| &mut c.kind)
                {
                    npm.script = text;
                }
                this.refresh_validation_and_notify(cx);
            }),
            subscribe_input(&npm_args, window, cx, |this, text, cx| {
                if let Some(RunConfigurationKind::Npm(npm)) =
                    this.selected_config_mut().map(|c| &mut c.kind)
                {
                    npm.arguments = split_args(&text);
                }
                cx.notify();
            }),
            subscribe_input(&generic_command, window, cx, |this, text, cx| {
                if let Some(RunConfigurationKind::Generic(generic)) =
                    this.selected_config_mut().map(|c| &mut c.kind)
                {
                    generic.command = text;
                }
                this.refresh_validation_and_notify(cx);
            }),
            subscribe_input(&generic_args, window, cx, |this, text, cx| {
                if let Some(RunConfigurationKind::Generic(generic)) =
                    this.selected_config_mut().map(|c| &mut c.kind)
                {
                    generic.arguments = split_args(&text);
                }
                cx.notify();
            }),
        ];

        self.form_editors = Some(FormEditors {
            config_id: config.id,
            name,
            cwd,
            env,
            go_target,
            go_program_args,
            go_tool_args,
            go_test_target,
            go_test_pattern,
            go_test_extra_args,
            cargo_custom_subcommand,
            cargo_args,
            shell_script,
            shell_interpreter,
            shell_args,
            npm_script,
            npm_args,
            generic_command,
            generic_args,
            env_rows,
            env_files,
            input_file,
            before_launch_commands,
            _subscriptions: subscriptions,
        });
        self.apply_errors_to_editors(config.id, cx);
    }

    fn refresh_validation_and_notify(&mut self, cx: &mut Context<Self>) {
        self.recompute_validation();
        if let Some(id) = self.selected_id {
            self.apply_errors_to_editors(id, cx);
        }
        cx.notify();
    }

    fn apply_errors_to_editors(&self, config_id: usize, cx: &mut Context<Self>) {
        let Some(editors) = &self.form_editors else {
            return;
        };
        if editors.config_id != config_id {
            return;
        }
        let name_err = self.error_for(config_id, &ValidationField::Name);
        let cmd_err = self.error_for(config_id, &ValidationField::Command);
        let target_err = self.error_for(config_id, &ValidationField::Target);
        let script_err = self.error_for(config_id, &ValidationField::Script);
        let subcmd_err = self.error_for(config_id, &ValidationField::Subcommand);

        editors
            .name
            .update(cx, |field, cx| field.set_error(name_err, cx));
        editors
            .go_target
            .update(cx, |field, cx| field.set_error(target_err.clone(), cx));
        editors
            .go_test_target
            .update(cx, |field, cx| field.set_error(target_err, cx));
        editors
            .cargo_custom_subcommand
            .update(cx, |field, cx| field.set_error(subcmd_err, cx));
        editors
            .shell_interpreter
            .update(cx, |field, cx| field.set_error(cmd_err.clone(), cx));
        editors
            .shell_script
            .update(cx, |field, cx| field.set_error(script_err.clone(), cx));
        editors
            .npm_script
            .update(cx, |field, cx| field.set_error(script_err, cx));
        editors
            .generic_command
            .update(cx, |field, cx| field.set_error(cmd_err, cx));

        for (index, row) in editors.env_rows.iter().enumerate() {
            let err = self.error_for(config_id, &ValidationField::EnvKey(index));
            row.key.update(cx, |field, cx| field.set_error(err, cx));
        }
    }

    fn select_config(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_id == Some(id) {
            return;
        }
        self.selected_id = Some(id);
        self.sync_form_editors(window, cx);
        cx.notify();
    }

    fn toggle_add_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.add_popup.is_some() {
            self.add_popup = None;
            self.tree_focus_handle.focus(window, cx);
            cx.notify();
            return;
        }
        let search_input = cx.new(|cx| InputField::new(window, cx, "Search types"));
        let focus_handle = search_input.focus_handle(cx);
        let subscription = subscribe_input(&search_input, window, cx, |this, text, cx| {
            if let Some(popup) = &mut this.add_popup {
                popup.query = text;
                popup.selected_index = 0;
            }
            cx.notify();
        });
        self.add_popup = Some(AddPopupState {
            search_input,
            query: String::new(),
            selected_index: 0,
            _subscription: subscription,
        });
        window.focus(&focus_handle, cx);
        cx.notify();
    }

    fn close_add_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_popup = None;
        self.tree_focus_handle.focus(window, cx);
        cx.notify();
    }

    fn add_configuration(
        &mut self,
        config_type: RunConfigurationType,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add_popup = None;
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
        if let Some(pos) = self
            .draft
            .iter()
            .position(|c| c.id == self.selected_id.unwrap_or(0))
        {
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

    fn sort_configurations(&mut self, cx: &mut Context<Self>) {
        let scope_type = self
            .selected_config()
            .filter(|c| !c.config_type().is_debug())
            .map(|c| c.config_type());

        let types_to_sort: Vec<RunConfigurationType> = match scope_type {
            Some(config_type) => vec![config_type],
            None => {
                let mut seen = Vec::new();
                for config in &self.draft {
                    let config_type = config.config_type();
                    if !config_type.is_debug() && !seen.contains(&config_type) {
                        seen.push(config_type);
                    }
                }
                seen
            }
        };

        let mut changed = false;
        for config_type in types_to_sort {
            let slots: Vec<usize> = self
                .draft
                .iter()
                .enumerate()
                .filter(|(_, c)| c.config_type() == config_type)
                .map(|(i, _)| i)
                .collect();
            if slots.len() < 2 {
                continue;
            }
            let mut sorted: Vec<RunConfiguration> =
                slots.iter().map(|&i| self.draft[i].clone()).collect();
            sorted.sort_by_key(|a| a.name.to_lowercase());
            for (slot, config) in slots.into_iter().zip(sorted) {
                if self.draft[slot].id != config.id {
                    changed = true;
                }
                self.draft[slot] = config;
            }
        }
        if changed {
            cx.notify();
        }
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
            Some(index) => {
                (index as isize + delta).clamp(0, config_ids.len() as isize - 1) as usize
            }
            None => 0,
        };
        self.select_config(config_ids[next_index], window, cx);
    }

    fn open_debug_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self
            .selected_config()
            .and_then(|c| c.source_path.clone())
            .or_else(|| project_debug_file_path(self.project.read(cx), cx))
            .unwrap_or_else(|| paths::debug_scenarios_file().clone());

        self.workspace
            .update(cx, |workspace, cx| {
                workspace
                    .open_abs_path(path, OpenOptions::default(), window, cx)
                    .detach_and_log_err(cx);
            })
            .log_err();
        cx.emit(DismissEvent);
    }

    fn add_env_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cfg) = self.selected_config_mut() else {
            return;
        };
        cfg.env.push((String::new(), String::new()));
        let new_index = cfg.env.len() - 1;
        self.env_selected_row = Some(new_index);
        self.recompute_validation();
        self.rebuild_env_editors(window, cx);
        self.sync_env_summary_text(window, cx);
        if let Some(editors) = &self.form_editors {
            if let Some(last) = editors.env_rows.last() {
                let focus_handle = last.key.focus_handle(cx);
                window.focus(&focus_handle, cx);
            }
        }
        cx.notify();
    }

    fn remove_env_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cfg) = self.selected_config_mut() else {
            return;
        };
        if index < cfg.env.len() {
            cfg.env.remove(index);
        }
        self.env_selected_row = None;
        self.recompute_validation();
        self.rebuild_env_editors(window, cx);
        self.sync_env_summary_text(window, cx);
        cx.notify();
    }

    fn launch(&mut self, debug: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(label) = self
            .selected_config()
            .filter(|c| !c.config_type().is_debug())
            .map(|c| self.label_of(c))
        else {
            return;
        };
        if !self.validation_errors.is_empty() || self.saving {
            return;
        }
        if !self.has_unsaved_changes() {
            self.finish_with_selection(cx);
            if let Some(callback) = self.on_launch.take() {
                callback(label, debug, window, cx);
            }
            cx.emit(DismissEvent);
            return;
        }
        self.pending_launch = Some((label, debug));
        self.apply(true, window, cx);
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
        let original = self
            .original
            .iter()
            .filter(|config| !self.detected.contains_key(&config.id))
            .cloned()
            .collect::<Vec<_>>();
        let untouched_detected = self
            .draft
            .iter()
            .filter(|config| self.is_untouched_detected(config))
            .map(|config| config.id)
            .collect::<HashSet<_>>();
        let updated = self
            .draft_with_renamed_references()
            .into_iter()
            .filter(|config| !untouched_detected.contains(&config.id))
            .collect::<Vec<_>>();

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

            this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match result {
                    Ok(()) => {
                        this.draft = this.draft_with_renamed_references();
                        this.names_of_new.clear();
                        this.detected
                            .retain(|id, _| untouched_detected.contains(id));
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
                            if let Some((label, debug)) = this.pending_launch.take() {
                                if let Some(callback) = this.on_launch.take() {
                                    callback(label, debug, window, cx);
                                }
                            }
                            cx.emit(DismissEvent);
                        } else {
                            cx.notify();
                        }
                    }
                    Err(error) => {
                        this.pending_launch = None;
                        this.save_error = Some(SharedString::from(format!("{error:#}")));
                        cx.notify();
                    }
                }
            })
            .log_err();
        }));
    }

    fn finish_with_selection(&mut self, cx: &mut App) {
        let selected_name = self.selected_config().map(|c| self.label_of(c));
        if let Some(callback) = self.on_saved_selection.take() {
            callback(selected_name, cx);
        }
    }

    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.env_dialog_open {
            self.close_env_dialog(cx);
            return;
        }
        if self.modify_menu_open {
            self.modify_menu_open = false;
            cx.notify();
            return;
        }
        if self.add_popup.is_some() {
            self.close_add_popup(window, cx);
            return;
        }
        cx.emit(DismissEvent);
    }

    fn on_dialog_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.alt
            && !keystroke.modifiers.control
            && !keystroke.modifiers.platform
            && keystroke.key.eq_ignore_ascii_case("m")
            && self
                .selected_config()
                .is_some_and(|c| !c.config_type().is_debug())
        {
            self.modify_menu_open = !self.modify_menu_open;
            cx.notify();
            cx.stop_propagation();
        }
    }

    fn select_next(&mut self, _: &SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(popup) = &mut self.add_popup {
            let count = popup.selectable_types().len();
            if count > 0 {
                popup.selected_index = (popup.selected_index + 1).min(count - 1);
                cx.notify();
            }
            return;
        }
        if self.tree_focus_handle.is_focused(window) {
            self.select_adjacent(1, window, cx);
        }
    }

    fn select_previous(&mut self, _: &SelectPrevious, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(popup) = &mut self.add_popup {
            popup.selected_index = popup.selected_index.saturating_sub(1);
            cx.notify();
            return;
        }
        if self.tree_focus_handle.is_focused(window) {
            self.select_adjacent(-1, window, cx);
        }
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(popup) = &self.add_popup {
            let types = popup.selectable_types();
            if let Some(&picked) = types.get(popup.selected_index) {
                self.add_configuration(picked, window, cx);
            }
            return;
        }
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
        let has_editable_configs = self.draft.iter().any(|c| !c.config_type().is_debug());
        let popup_open = self.add_popup.is_some();

        // Exact order from OpenIDEA EditConfigsDialog.tsx: +, -, copy, folder, sort, up, down.
        h_flex()
            .w_full()
            .px(px(6.))
            .py(px(4.))
            .gap(px(2.))
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                IconButton::new("run-config-add", IconName::Plus)
                    .icon_size(IconSize::Small)
                    .toggle_state(popup_open)
                    .tooltip(Tooltip::text("Add New Configuration"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_add_popup(window, cx);
                    })),
            )
            .child(
                IconButton::new("run-config-remove", IconName::Minus)
                    .icon_size(IconSize::Small)
                    .disabled(!has_editable_selection)
                    .tooltip(Tooltip::text("Remove Configuration"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.remove_selected(window, cx);
                    })),
            )
            .child(
                IconButton::new("run-config-copy", IconName::Copy)
                    .icon_size(IconSize::Custom(rems_from_px(13_f32)))
                    .disabled(!has_editable_selection)
                    .tooltip(Tooltip::text("Copy Configuration"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.duplicate_selected(window, cx);
                    })),
            )
            .child(
                IconButton::new("run-config-new-folder", IconName::Folder)
                    .icon_size(IconSize::Custom(rems_from_px(13_f32)))
                    .disabled(true)
                    .tooltip(Tooltip::text("Folders are not supported in tasks.json")),
            )
            .child(
                IconButton::new("run-config-sort", IconName::SortAlphabetically)
                    .icon_size(IconSize::Custom(rems_from_px(13_f32)))
                    .disabled(!has_editable_configs)
                    .tooltip(Tooltip::text("Sort Configurations"))
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.sort_configurations(cx);
                    })),
            )
            .child(
                IconButton::new("run-config-move-up", IconName::ArrowUp)
                    .icon_size(IconSize::Custom(rems_from_px(13_f32)))
                    .disabled(!has_editable_selection)
                    .tooltip(Tooltip::text("Move Up"))
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.move_selected(-1, cx);
                    })),
            )
            .child(
                IconButton::new("run-config-move-down", IconName::ArrowDown)
                    .icon_size(IconSize::Custom(rems_from_px(13_f32)))
                    .disabled(!has_editable_selection)
                    .tooltip(Tooltip::text("Move Down"))
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.move_selected(1, cx);
                    })),
            )
    }

    fn render_add_popup(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let popup = self.add_popup.as_ref()?;
        let rows = popup.rows();
        let selectable_count = rows
            .iter()
            .filter(|r| matches!(r, AddPopupRow::Type { .. }))
            .count();
        let selected_index = popup.selected_index.min(selectable_count.saturating_sub(1));
        let colors = cx.theme().colors();
        let bg = colors.elevated_surface_background;
        let border = colors.border;
        let separator = colors.border_variant;
        let fg = colors.text;
        let fg_muted = colors.text_placeholder;
        let fg_faint = colors.text_disabled;
        let selected_bg = colors.ghost_element_selected;
        let search_editor = popup.search_input.read(cx).editor().clone();

        let mut selectable_idx = 0usize;
        let row_elements: Vec<_> = rows
            .into_iter()
            .map(|row| match row {
                AddPopupRow::Group(group_label) => h_flex()
                    .w_full()
                    .h(px(24.))
                    .px(px(14.))
                    .items_center()
                    .text_size(px(12.))
                    .text_color(fg_muted)
                    .child(group_label)
                    .into_any_element(),
                AddPopupRow::Type {
                    config_type,
                    nested,
                } => {
                    let is_selected = selectable_idx == selected_index;
                    selectable_idx += 1;
                    h_flex()
                        .id(SharedString::from(format!(
                            "add-type-{}",
                            config_type.label()
                        )))
                        .mx(px(6.))
                        .h(px(24.))
                        .pl(px(if nested { 24. } else { 8. }))
                        .pr(px(8.))
                        .gap(px(6.))
                        .items_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .when(is_selected, |this| this.bg(selected_bg))
                        .hover(move |s| s.bg(selected_bg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.add_configuration(config_type, window, cx);
                        }))
                        .child(config_type_icon(config_type, IconSize::Medium))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .text_color(fg)
                                .child(config_type.label()),
                        )
                        .into_any_element()
                }
            })
            .collect();

        Some(
            v_flex()
                .id("add-configuration-popup")
                .occlude()
                .absolute()
                .top(px(30.))
                .left(px(6.))
                .w(px(ADD_POPUP_WIDTH))
                .pb(px(4.))
                .bg(bg)
                .border_1()
                .border_color(border)
                .rounded(px(DIALOG_RADIUS))
                .shadow(ElevationIndex::ModalSurface.shadow(cx))
                .overflow_hidden()
                .child(
                    div()
                        .px(px(12.))
                        .pt(px(8.))
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(fg)
                        .child("Add New Configuration"),
                )
                .child(
                    h_flex()
                        .px(px(12.))
                        .py(px(4.))
                        .h(px(36.))
                        .gap(px(6.))
                        .items_center()
                        .border_b_1()
                        .border_color(separator)
                        .child(
                            Icon::new(IconName::MagnifyingGlass)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                        .child(div().flex_1().min_w_0().child(render_styled_editor(
                            &search_editor,
                            false,
                            window,
                            cx,
                        ))),
                )
                .child(
                    v_flex()
                        .py(px(2.))
                        .when(selectable_count == 0, |this| {
                            this.child(
                                h_flex()
                                    .h(px(28.))
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(12.))
                                    .text_color(fg_faint)
                                    .child("Nothing found"),
                            )
                        })
                        .children(row_elements),
                ),
        )
    }

    fn render_tree(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.build_tree_rows();
        let colors = cx.theme().colors();
        let selected_bg = colors.element_selected;
        let hover_bg = colors.element_hover;
        let fg = colors.text;
        let fg_muted = colors.text_placeholder;
        let fg_faint = colors.text_disabled;
        let link_color = colors.text_accent;
        let error_color = cx.theme().status().error;
        let row_icon_size = IconSize::Custom(rems_from_px(13_f32));

        v_flex()
            .id("run-config-tree")
            .track_focus(&self.tree_focus_handle)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.tree_scroll_handle)
            .py(px(4.))
            .when(rows.is_empty(), |this| {
                this.child(
                    v_flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap(px(6.))
                        .px(px(12.))
                        .py(px(24.))
                        .text_size(px(13.))
                        .text_color(fg_muted)
                        .child("No run configurations added.")
                        .child(
                            div()
                                .id("empty-add-config-link")
                                .cursor_pointer()
                                .text_color(link_color)
                                .hover(|s| s.underline())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_add_popup(window, cx);
                                }))
                                .child("Add new…"),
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
                        .pl(px(6.))
                        .pr(px(12.))
                        .gap(px(8.))
                        .items_center()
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
                        .child(config_type_icon(config_type, row_icon_size))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(fg)
                                .child(config_type.label()),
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
                    let command = match &config.kind {
                        RunConfigurationKind::Generic(generic) => Some(generic.command.as_str()),
                        _ => None,
                    };
                    let display_name = if config.name.is_empty() {
                        "Unnamed".to_string()
                    } else {
                        config.name.clone()
                    };

                    h_flex()
                        .id(SharedString::from(format!("config-{id}")))
                        .w_full()
                        .h(px(24.))
                        .pl(px(34.))
                        .pr(px(12.))
                        .gap(px(8.))
                        .items_center()
                        .cursor_pointer()
                        .when(is_selected, |this| this.bg(selected_bg))
                        .when(!is_selected, |this| this.hover(move |s| s.bg(hover_bg)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select_config(id, window, cx);
                            this.tree_focus_handle.focus(window, cx);
                        }))
                        .child(config_icon(config.config_type(), command, row_icon_size))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .when(is_dirty, |this| this.font_weight(FontWeight::MEDIUM))
                                .text_color(if has_error {
                                    error_color
                                } else if config.name.is_empty()
                                    || self.is_untouched_detected(config)
                                {
                                    fg_muted
                                } else {
                                    fg
                                })
                                .child(if is_dirty {
                                    format!("{display_name} •")
                                } else {
                                    display_name
                                }),
                        )
                        .when(has_error, |this| {
                            this.child(
                                Icon::new(IconName::XCircleFilled)
                                    .size(IconSize::XSmall)
                                    .color(Color::Error),
                            )
                        })
                        .when(config.scope == ConfigurationScope::Global, |this| {
                            this.child(
                                div()
                                    .flex_none()
                                    .text_size(px(12.))
                                    .text_color(fg_faint)
                                    .child("user"),
                            )
                        })
                        .into_any_element()
                }
            }))
    }

    fn render_input_box(
        &self,
        field: &Entity<InputField>,
        error: Option<SharedString>,
        mono: bool,
        window: &mut Window,
        cx: &App,
    ) -> impl IntoElement {
        let colors = cx.theme().colors();
        let error_color = cx.theme().status().error;
        let editor = field.read(cx).editor().clone();
        let focused = editor.focus_handle(cx).contains_focused(window, cx);
        let has_error = error.is_some();
        let border_color = if has_error {
            error_color
        } else if focused {
            colors.border_focused
        } else {
            colors.border
        };

        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(4.))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .h(px(CONTROL_HEIGHT))
                    .px(px(8.))
                    .items_center()
                    .rounded(px(CONTROL_RADIUS))
                    .bg(colors.element_background)
                    .border_1()
                    .border_color(border_color)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(render_styled_editor(&editor, mono, window, cx)),
                    ),
            )
            .when_some(error, |this, err| {
                this.child(div().text_size(px(12.)).text_color(error_color).child(err))
            })
    }

    fn render_checkbox_control(
        id: &'static str,
        checked: bool,
        disabled: bool,
        label: &'static str,
        cx: &App,
        on_toggle: impl Fn(bool, &mut Window, &mut App) + 'static,
    ) -> impl IntoElement {
        let colors = cx.theme().colors();
        let box_bg = if disabled {
            if checked {
                colors.border_variant
            } else {
                gpui::transparent_black()
            }
        } else if checked {
            colors.border_focused
        } else {
            colors.element_background
        };
        let box_border = if disabled {
            colors.border_variant
        } else if checked {
            colors.border_focused
        } else {
            colors.text_disabled
        };
        let label_color = if disabled {
            colors.text_disabled
        } else {
            colors.text
        };

        h_flex()
            .id(id)
            .gap(px(8.))
            .items_center()
            .whitespace_nowrap()
            .when(!disabled, |this| {
                this.cursor_pointer()
                    .on_click(move |_, window, cx| on_toggle(!checked, window, cx))
            })
            .child(
                h_flex()
                    .size(px(16.))
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded(px(3.))
                    .bg(box_bg)
                    .when(!checked || disabled, |this| {
                        this.border_1().border_color(box_border)
                    })
                    .when(checked, |this| {
                        this.child(
                            Icon::new(IconName::Check)
                                .size(IconSize::Custom(rems_from_px(11_f32)))
                                .color(if disabled {
                                    Color::Disabled
                                } else {
                                    Color::Custom(gpui::white())
                                }),
                        )
                    }),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(label_color)
                    .child(label),
            )
    }

    fn render_form_row(
        &self,
        label: impl Into<SharedString>,
        content: impl IntoElement,
        cx: &App,
    ) -> impl IntoElement {
        h_flex()
            .w_full()
            .items_start()
            .gap(px(12.))
            .child(
                div()
                    .w(px(FORM_LABEL_WIDTH))
                    .flex_none()
                    .pt(px(5.))
                    .text_size(px(13.))
                    .text_color(cx.theme().colors().text_muted)
                    .child(label.into()),
            )
            .child(div().flex_1().min_w_0().child(content))
    }

    fn render_env_field(
        &self,
        config_id: usize,
        editors: &FormEditors,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let env_err = (0..editors.env_rows.len())
            .find_map(|i| self.error_for(config_id, &ValidationField::EnvKey(i)));
        let hint_color = cx.theme().colors().text_disabled;

        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(4.))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_start()
                    .gap(px(6.))
                    .child(div().flex_1().min_w_0().child(self.render_input_box(
                        &editors.env,
                        env_err,
                        true,
                        window,
                        cx,
                    )))
                    .child(
                        div().pt(px(4.)).flex_none().child(
                            IconButton::new("env-open-dialog", IconName::ListFiles)
                                .icon_size(IconSize::Small)
                                .tooltip(Tooltip::text("Edit Environment Variables"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_env_dialog(window, cx);
                                })),
                        ),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(hint_color)
                    .child("Separate variables with semicolon: VAR=value; VAR1=value1"),
            )
    }

    fn render_path_option(
        &self,
        option: FormOption,
        editor: &Entity<InputField>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        h_flex()
            .w_full()
            .min_w_0()
            .gap(px(6.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(self.render_input_box(editor, None, true, window, cx)),
            )
            .child(
                IconButton::new(("browse-option", option as usize), IconName::FolderOpen)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Browse…"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.browse_for_option(option, window, cx);
                    })),
            )
    }

    fn render_before_launch(
        &self,
        config: &RunConfiguration,
        editors: &FormEditors,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let count = config.before_launch.len();
        let error = self.error_for(config.id, &ValidationField::BeforeLaunch);
        let error_color = cx.theme().status().error;
        let muted = cx.theme().colors().text_disabled;
        let mut rows = Vec::new();
        for (index, step) in config.before_launch.iter().enumerate() {
            let content = match step {
                BeforeLaunchTask::Command(_) => {
                    editors
                        .before_launch_commands
                        .get(&index)
                        .map(|(editor, _)| {
                            self.render_input_box(editor, None, true, window, cx)
                                .into_any_element()
                        })
                }
                BeforeLaunchTask::Run(target) => {
                    let target = self
                        .draft
                        .iter()
                        .find(|config| self.reference_name(config) == target)
                        .map_or(target.as_str(), |config| config.name.as_str());
                    Some(
                        Label::new(format!("Run '{target}'"))
                            .truncate()
                            .into_any_element(),
                    )
                }
            };
            rows.push(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(muted)
                            .child(format!("{}.", index + 1)),
                    )
                    .child(div().flex_1().min_w_0().children(content))
                    .child(
                        IconButton::new(("before-launch-up", index), IconName::ArrowUp)
                            .icon_size(IconSize::XSmall)
                            .disabled(index == 0)
                            .tooltip(Tooltip::text("Move Task Up"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.change_before_launch(window, cx, |steps| {
                                    if index > 0 && index < steps.len() {
                                        steps.swap(index - 1, index);
                                    }
                                });
                            })),
                    )
                    .child(
                        IconButton::new(("before-launch-down", index), IconName::ArrowDown)
                            .icon_size(IconSize::XSmall)
                            .disabled(index + 1 == count)
                            .tooltip(Tooltip::text("Move Task Down"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.change_before_launch(window, cx, |steps| {
                                    if index + 1 < steps.len() {
                                        steps.swap(index, index + 1);
                                    }
                                });
                            })),
                    )
                    .child(
                        IconButton::new(("before-launch-remove", index), IconName::Close)
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text("Remove Task"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.change_before_launch(window, cx, |steps| {
                                    if index < steps.len() {
                                        steps.remove(index);
                                    }
                                });
                            })),
                    ),
            );
        }

        let runnable = self
            .runnable_before_selected()
            .into_iter()
            .map(|config| (config.id, SharedString::from(config.name.clone())))
            .collect::<Vec<_>>();
        let dialog = cx.weak_entity();
        v_flex()
            .w_full()
            .pl(px(16.))
            .gap(px(4.))
            .children(rows)
            .when_some(error, |this, error| {
                this.child(
                    div()
                        .text_size(px(12.))
                        .text_color(error_color)
                        .child(error),
                )
            })
            .child(
                PopoverMenu::new("before-launch-add")
                    .trigger(
                        Button::new("before-launch-add-trigger", "Add Task")
                            .size(ButtonSize::Compact)
                            .start_icon(Icon::new(IconName::Plus).size(IconSize::XSmall)),
                    )
                    .menu(move |window, cx| {
                        let dialog = dialog.clone();
                        let runnable = runnable.clone();
                        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                            menu = menu.entry("Run Shell Command", None, {
                                let dialog = dialog.clone();
                                move |window, cx| {
                                    dialog
                                        .update(cx, |dialog, cx| {
                                            dialog.add_before_launch_command(window, cx)
                                        })
                                        .log_err();
                                }
                            });
                            if !runnable.is_empty() {
                                menu = menu.header("Run Another Configuration");
                            }
                            for (id, name) in runnable {
                                let dialog = dialog.clone();
                                menu = menu.entry(name, None, move |window, cx| {
                                    dialog
                                        .update(cx, |dialog, cx| {
                                            dialog.add_before_launch_run(id, window, cx)
                                        })
                                        .log_err();
                                });
                            }
                            menu
                        }))
                    }),
            )
    }

    fn render_modify_options_menu(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if !self.modify_menu_open {
            return None;
        }
        let allow_multiple = self
            .selected_config()
            .is_some_and(|c| c.allow_concurrent_runs);
        let colors = cx.theme().colors();
        let bg = colors.elevated_surface_background;
        let border = colors.border;
        let header_fg = colors.text_placeholder;
        let hover_bg = colors.element_selected;
        let fg = colors.text;
        let options = [FormOption::InputFile, FormOption::EnvFiles].map(|option| {
            let shown = self.shows_option(option);
            h_flex()
                .id(option.label())
                .mx(px(6.))
                .h(px(24.))
                .px(px(8.))
                .gap(px(6.))
                .items_center()
                .rounded(px(4.))
                .cursor_pointer()
                .text_size(px(13.))
                .text_color(fg)
                .hover(move |style| style.bg(hover_bg))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.toggle_option(option, window, cx);
                }))
                .child(div().w(px(14.)).flex_none().when(shown, |this| {
                    this.child(
                        Icon::new(IconName::Check)
                            .size(IconSize::XSmall)
                            .color(Color::Default),
                    )
                }))
                .child(option.label())
        });

        Some(
            v_flex()
                .id("modify-options-menu")
                .occlude()
                .w(px(270.))
                .py(px(6.))
                .bg(bg)
                .border_1()
                .border_color(border)
                .rounded(px(10.))
                .shadow(ElevationIndex::ModalSurface.shadow(cx))
                .child(
                    h_flex()
                        .h(px(24.))
                        .px(px(14.))
                        .items_center()
                        .text_size(px(12.))
                        .text_color(header_fg)
                        .child("Operating System"),
                )
                .child(
                    h_flex()
                        .id("modify-opt-allow-multiple")
                        .mx(px(6.))
                        .h(px(24.))
                        .px(px(8.))
                        .gap(px(6.))
                        .items_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .text_size(px(13.))
                        .text_color(fg)
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            if let Some(cfg) = this.selected_config_mut() {
                                cfg.allow_concurrent_runs = !cfg.allow_concurrent_runs;
                            }
                            this.modify_menu_open = false;
                            cx.notify();
                        }))
                        .child(div().w(px(14.)).flex_none().when(allow_multiple, |this| {
                            this.child(
                                Icon::new(IconName::Check)
                                    .size(IconSize::XSmall)
                                    .color(Color::Default),
                            )
                        }))
                        .child("Allow multiple instances"),
                )
                .children(options)
                .child(
                    h_flex()
                        .h(px(24.))
                        .px(px(14.))
                        .mt(px(4.))
                        .items_center()
                        .text_size(px(12.))
                        .text_color(header_fg)
                        .child("Before Launch"),
                )
                .child(
                    h_flex()
                        .id("modify-opt-before-launch")
                        .mx(px(6.))
                        .h(px(24.))
                        .px(px(8.))
                        .gap(px(6.))
                        .items_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .text_size(px(13.))
                        .text_color(fg)
                        .hover(move |style| style.bg(hover_bg))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.modify_menu_open = false;
                            this.add_before_launch_command(window, cx);
                        }))
                        .child(div().w(px(14.)).flex_none())
                        .child("Add before launch task"),
                ),
        )
    }

    fn render_env_dialog(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if !self.env_dialog_open {
            return None;
        }
        let config_id = self.selected_id?;
        let editors = self.form_editors.as_ref()?;
        let colors = cx.theme().colors();
        let bg = colors.surface_background;
        let border = colors.border;
        let divider = colors.border_variant;
        let fg = colors.text;
        let fg_muted = colors.text_muted;
        let fg_subtle = colors.text_placeholder;
        let selected_bg = colors.element_selected;
        let error_color = cx.theme().status().error;
        let user_keys: HashSet<String> = self
            .selected_config()
            .map(|c| c.env.iter().map(|(k, _)| k.clone()).collect())
            .unwrap_or_default();
        let env_error = (0..editors.env_rows.len())
            .find_map(|i| self.error_for(config_id, &ValidationField::EnvKey(i)));
        let has_selected_row = self.env_selected_row.is_some();
        let has_user_rows = !editors.env_rows.is_empty();
        let system_vars = self.system_env.as_deref().unwrap_or(&[]);

        let close_dialog = cx.weak_entity();
        let ok_dialog = cx.weak_entity();
        let cancel_btn = Self::render_dialog_button(
            "env-dialog-cancel",
            "Cancel",
            None,
            false,
            false,
            cx,
            move |_, cx| {
                close_dialog
                    .update(cx, |this, cx| this.close_env_dialog(cx))
                    .log_err();
            },
        );
        let ok_btn = Self::render_dialog_button(
            "env-dialog-ok",
            "OK",
            None,
            true,
            env_error.is_some(),
            cx,
            move |_, cx| {
                ok_dialog
                    .update(cx, |this, cx| this.close_env_dialog(cx))
                    .log_err();
            },
        );
        let env_footer_buttons = if cfg!(target_os = "macos") {
            h_flex().gap(px(12.)).child(cancel_btn).child(ok_btn)
        } else {
            h_flex().gap(px(12.)).child(ok_btn).child(cancel_btn)
        };

        Some(
            div()
                .id("env-dialog-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::black().opacity(0.25))
                .child(
                    v_flex()
                        .id("env-dialog-window")
                        .w(px(560.))
                        .h(px(460.))
                        .max_w_full()
                        .max_h_full()
                        .bg(bg)
                        .border_1()
                        .border_color(border)
                        .rounded(px(DIALOG_RADIUS))
                        .shadow(ElevationIndex::ModalSurface.shadow(cx))
                        .overflow_hidden()
                        .child(
                            h_flex()
                                .w_full()
                                .h(px(DIALOG_TITLE_BAR_HEIGHT))
                                .px(px(16.))
                                .items_center()
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(fg)
                                .child("Environment Variables"),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_h_0()
                                .px(px(16.))
                                .py(px(8.))
                                .gap(px(8.))
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .text_color(fg_muted)
                                        .child("User environment variables:"),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_h(px(90.))
                                        .border_1()
                                        .border_color(divider)
                                        .rounded(px(4.))
                                        .bg(colors.element_background)
                                        .overflow_hidden()
                                        .child(
                                            h_flex()
                                                .px(px(6.))
                                                .py(px(4.))
                                                .gap(px(2.))
                                                .border_b_1()
                                                .border_color(divider)
                                                .bg(bg)
                                                .child(
                                                    IconButton::new("env-add-row", IconName::Plus)
                                                        .icon_size(IconSize::Small)
                                                        .tooltip(Tooltip::text("Add"))
                                                        .on_click(cx.listener(
                                                            |this, _, window, cx| {
                                                                this.add_env_row(window, cx);
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    IconButton::new(
                                                        "env-remove-selected",
                                                        IconName::Minus,
                                                    )
                                                    .icon_size(IconSize::Small)
                                                    .disabled(!has_selected_row)
                                                    .tooltip(Tooltip::text("Remove"))
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            if let Some(index) =
                                                                this.env_selected_row
                                                            {
                                                                this.remove_env_row(
                                                                    index, window, cx,
                                                                );
                                                            }
                                                        },
                                                    )),
                                                )
                                                .child(
                                                    IconButton::new(
                                                        "env-copy-rows",
                                                        IconName::Copy,
                                                    )
                                                    .icon_size(IconSize::Custom(rems_from_px(
                                                        13_f32,
                                                    )))
                                                    .disabled(!has_user_rows)
                                                    .tooltip(Tooltip::text("Copy"))
                                                    .on_click(cx.listener(
                                                        |this, _, _window, cx| {
                                                            this.copy_env_rows(true, cx);
                                                        },
                                                    )),
                                                )
                                                .child(
                                                    IconButton::new(
                                                        "env-paste-rows",
                                                        IconName::Paste,
                                                    )
                                                    .icon_size(IconSize::Custom(rems_from_px(
                                                        13_f32,
                                                    )))
                                                    .tooltip(Tooltip::text("Paste"))
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.paste_env_rows(window, cx);
                                                        },
                                                    )),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .h(px(24.))
                                                .px(px(8.))
                                                .gap(px(8.))
                                                .items_center()
                                                .border_b_1()
                                                .border_color(divider)
                                                .bg(colors.elevated_surface_background)
                                                .text_size(px(13.))
                                                .text_color(fg_subtle)
                                                .child(div().w(px(180.)).flex_none().child("Name"))
                                                .child(div().flex_1().child("Value")),
                                        )
                                        .child(
                                            v_flex()
                                                .id("env-user-grid")
                                                .flex_1()
                                                .min_h_0()
                                                .overflow_y_scroll()
                                                .children(editors.env_rows.iter().enumerate().map(
                                                    |(index, row)| {
                                                        let selected =
                                                            self.env_selected_row == Some(index);
                                                        h_flex()
                                                            .id(SharedString::from(format!(
                                                                "env-row-{index}"
                                                            )))
                                                            .h(px(24.))
                                                            .px(px(8.))
                                                            .gap(px(8.))
                                                            .items_center()
                                                            .when(selected, |this| {
                                                                this.bg(selected_bg)
                                                            })
                                                            .on_click(cx.listener(
                                                                move |this, _, _window, cx| {
                                                                    this.env_selected_row =
                                                                        Some(index);
                                                                    cx.notify();
                                                                },
                                                            ))
                                                            .child(
                                                                div()
                                                                    .w(px(180.))
                                                                    .flex_none()
                                                                    .min_w_0()
                                                                    .child(render_styled_editor(
                                                                        row.key.read(cx).editor(),
                                                                        true,
                                                                        window,
                                                                        cx,
                                                                    )),
                                                            )
                                                            .child(
                                                                div().flex_1().min_w_0().child(
                                                                    render_styled_editor(
                                                                        row.value.read(cx).editor(),
                                                                        true,
                                                                        window,
                                                                        cx,
                                                                    ),
                                                                ),
                                                            )
                                                    },
                                                )),
                                        ),
                                )
                                .when_some(env_error, |this, err| {
                                    this.child(
                                        div()
                                            .text_size(px(13.))
                                            .text_color(error_color)
                                            .child(err),
                                    )
                                })
                                .child(
                                    div()
                                        .id("env-include-system-wrap")
                                        .tooltip(Tooltip::text(
                                            "tasks.json configurations always inherit system environment variables",
                                        ))
                                        .child(Self::render_checkbox_control(
                                            "env-include-system",
                                            true,
                                            true,
                                            "Include system environment variables",
                                            cx,
                                            |_, _, _| {},
                                        )),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_h(px(90.))
                                        .border_1()
                                        .border_color(divider)
                                        .rounded(px(4.))
                                        .bg(colors.element_background)
                                        .overflow_hidden()
                                        .child(
                                            h_flex()
                                                .px(px(6.))
                                                .py(px(4.))
                                                .border_b_1()
                                                .border_color(divider)
                                                .bg(bg)
                                                .child(
                                                    IconButton::new(
                                                        "env-copy-system",
                                                        IconName::Copy,
                                                    )
                                                    .icon_size(IconSize::Custom(rems_from_px(
                                                        13_f32,
                                                    )))
                                                    .disabled(system_vars.is_empty())
                                                    .tooltip(Tooltip::text("Copy"))
                                                    .on_click(cx.listener(
                                                        |this, _, _window, cx| {
                                                            this.copy_env_rows(false, cx);
                                                        },
                                                    )),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .h(px(24.))
                                                .px(px(8.))
                                                .gap(px(8.))
                                                .items_center()
                                                .border_b_1()
                                                .border_color(divider)
                                                .bg(colors.elevated_surface_background)
                                                .text_size(px(13.))
                                                .text_color(fg_subtle)
                                                .child(div().w(px(180.)).flex_none().child("Name"))
                                                .child(div().flex_1().child("Value")),
                                        )
                                        .child(
                                            v_flex()
                                                .id("env-system-grid")
                                                .flex_1()
                                                .min_h_0()
                                                .overflow_y_scroll()
                                                .children(system_vars.iter().map(|(k, v)| {
                                                    let overridden = user_keys.contains(k);
                                                    h_flex()
                                                        .h(px(24.))
                                                        .px(px(8.))
                                                        .gap(px(8.))
                                                        .items_center()
                                                        .text_size(px(13.))
                                                        .font(
                                                            theme::theme_settings(cx)
                                                                .buffer_font(cx)
                                                                .clone(),
                                                        )
                                                        .text_color(fg_subtle)
                                                        .when(overridden, |this| {
                                                            this.line_through()
                                                        })
                                                        .child(
                                                            div()
                                                                .w(px(180.))
                                                                .flex_none()
                                                                .truncate()
                                                                .child(k.clone()),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .truncate()
                                                                .child(v.clone()),
                                                        )
                                                })),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .px(px(16.))
                                .pt(px(10.))
                                .pb(px(if cfg!(target_os = "macos") { 16. } else { 12. }))
                                .justify_end()
                                .child(env_footer_buttons),
                        ),
                ),
        )
    }

    fn render_kind_fields(
        &self,
        config: &RunConfiguration,
        editors: &FormEditors,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let mut container = v_flex().w_full().gap(px(8.));
        match &config.kind {
            RunConfigurationKind::GoBuild(go) => {
                let current_kind = go.run_kind;
                let dialog = cx.weak_entity();
                container = container
                    .child(
                        self.render_form_row(
                            "Run kind",
                            ToggleButtonGroup::single_row(
                                "go-run-kind",
                                [
                                    go_run_kind_button(GoRunKind::Package, dialog.clone()),
                                    go_run_kind_button(GoRunKind::File, dialog.clone()),
                                    go_run_kind_button(GoRunKind::Directory, dialog),
                                ],
                            )
                            .selected_index(
                                GoRunKind::ALL
                                    .iter()
                                    .position(|kind| *kind == current_kind)
                                    .unwrap_or(0),
                            )
                            .style(ToggleButtonGroupStyle::Outlined)
                            .auto_width(),
                            cx,
                        ),
                    )
                    .child(self.render_form_row(
                        "Package path / file",
                        self.render_input_box(
                            &editors.go_target,
                            self.error_for(config.id, &ValidationField::Target),
                            true,
                            window,
                            cx,
                        ),
                        cx,
                    ))
                    .child(self.render_form_row(
                        "Program arguments",
                        self.render_input_box(&editors.go_program_args, None, true, window, cx),
                        cx,
                    ))
                    .child(self.render_form_row(
                        "Go tool arguments",
                        self.render_input_box(&editors.go_tool_args, None, true, window, cx),
                        cx,
                    ));
            }
            RunConfigurationKind::GoTest(go_test) => {
                let current_kind = go_test.test_kind;
                let dialog = cx.weak_entity();
                container = container
                    .child(
                        self.render_form_row(
                            "Test kind",
                            ToggleButtonGroup::single_row(
                                "go-test-kind",
                                [
                                    go_test_kind_button(GoTestKind::Package, dialog.clone()),
                                    go_test_kind_button(GoTestKind::Directory, dialog.clone()),
                                    go_test_kind_button(GoTestKind::File, dialog.clone()),
                                    go_test_kind_button(GoTestKind::Function, dialog),
                                ],
                            )
                            .selected_index(
                                GoTestKind::ALL
                                    .iter()
                                    .position(|kind| *kind == current_kind)
                                    .unwrap_or(0),
                            )
                            .style(ToggleButtonGroupStyle::Outlined)
                            .auto_width(),
                            cx,
                        ),
                    )
                    .child(self.render_form_row(
                        "Target",
                        self.render_input_box(
                            &editors.go_test_target,
                            self.error_for(config.id, &ValidationField::Target),
                            true,
                            window,
                            cx,
                        ),
                        cx,
                    ))
                    .child(self.render_form_row(
                        "Pattern (-run)",
                        self.render_input_box(&editors.go_test_pattern, None, true, window, cx),
                        cx,
                    ))
                    .child(self.render_form_row(
                        "Extra arguments",
                        self.render_input_box(&editors.go_test_extra_args, None, true, window, cx),
                        cx,
                    ));
            }
            RunConfigurationKind::Cargo(cargo) => {
                let is_custom = matches!(cargo.subcommand, CargoCommand::Custom(_));
                let selected_index = match &cargo.subcommand {
                    CargoCommand::Run => 0,
                    CargoCommand::Test => 1,
                    CargoCommand::Build => 2,
                    CargoCommand::Check => 3,
                    CargoCommand::Custom(_) => 4,
                };
                let dialog = cx.weak_entity();
                container = container
                    .child(
                        self.render_form_row(
                            "Command",
                            ToggleButtonGroup::single_row(
                                "cargo-cmd",
                                [
                                    cargo_command_button("run", CargoCommand::Run, dialog.clone()),
                                    cargo_command_button(
                                        "test",
                                        CargoCommand::Test,
                                        dialog.clone(),
                                    ),
                                    cargo_command_button(
                                        "build",
                                        CargoCommand::Build,
                                        dialog.clone(),
                                    ),
                                    cargo_command_button(
                                        "check",
                                        CargoCommand::Check,
                                        dialog.clone(),
                                    ),
                                    cargo_command_button(
                                        "custom",
                                        CargoCommand::Custom(String::new()),
                                        dialog,
                                    ),
                                ],
                            )
                            .selected_index(selected_index)
                            .style(ToggleButtonGroupStyle::Outlined)
                            .auto_width(),
                            cx,
                        ),
                    )
                    .when(is_custom, |this| {
                        this.child(self.render_form_row(
                            "Custom subcommand",
                            self.render_input_box(
                                &editors.cargo_custom_subcommand,
                                self.error_for(config.id, &ValidationField::Subcommand),
                                true,
                                window,
                                cx,
                            ),
                            cx,
                        ))
                    })
                    .child(self.render_form_row(
                        "Arguments",
                        self.render_input_box(&editors.cargo_args, None, true, window, cx),
                        cx,
                    ));
            }
            RunConfigurationKind::ShellScript(shell) => {
                let current_mode = shell.mode;
                let script_label = match current_mode {
                    ShellScriptMode::Text => "Script text",
                    ShellScriptMode::File => "Script path",
                };
                let dialog = cx.weak_entity();
                container = container
                    .child(
                        self.render_form_row(
                            "Execute",
                            ToggleButtonGroup::single_row(
                                "shell-mode",
                                [
                                    shell_mode_button(ShellScriptMode::Text, dialog.clone()),
                                    shell_mode_button(ShellScriptMode::File, dialog),
                                ],
                            )
                            .selected_index(
                                ShellScriptMode::ALL
                                    .iter()
                                    .position(|mode| *mode == current_mode)
                                    .unwrap_or(0),
                            )
                            .style(ToggleButtonGroupStyle::Outlined)
                            .auto_width(),
                            cx,
                        ),
                    )
                    .child(self.render_form_row(
                        script_label,
                        self.render_input_box(
                            &editors.shell_script,
                            self.error_for(config.id, &ValidationField::Script),
                            true,
                            window,
                            cx,
                        ),
                        cx,
                    ))
                    .child(self.render_form_row(
                        "Interpreter",
                        self.render_input_box(
                            &editors.shell_interpreter,
                            self.error_for(config.id, &ValidationField::Command),
                            true,
                            window,
                            cx,
                        ),
                        cx,
                    ))
                    .child(self.render_form_row(
                        "Arguments",
                        self.render_input_box(&editors.shell_args, None, true, window, cx),
                        cx,
                    ));
            }
            RunConfigurationKind::Npm(_) => {
                let scripts = self.npm_scripts.clone().unwrap_or_default();
                container = container
                    .child(self.render_form_row(
                        "Script",
                        self.render_input_box(
                            &editors.npm_script,
                            self.error_for(config.id, &ValidationField::Script),
                            true,
                            window,
                            cx,
                        ),
                        cx,
                    ))
                    .when(!scripts.is_empty(), |this| {
                        this.child(
                            self.render_form_row(
                                "From package.json",
                                h_flex()
                                    .gap(px(6.))
                                    .flex_wrap()
                                    .children(scripts.into_iter().map(|script| {
                                        let script_for_click = script.clone();
                                        Button::new(
                                            SharedString::from(format!("npm-script-{script}")),
                                            script,
                                        )
                                        .size(ButtonSize::Compact)
                                        .style(ButtonStyle::Outlined)
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                if let Some(RunConfigurationKind::Npm(npm)) =
                                                    this.selected_config_mut().map(|c| &mut c.kind)
                                                {
                                                    npm.script = script_for_click.clone();
                                                }
                                                if let Some(editors) = &this.form_editors {
                                                    editors.npm_script.update(cx, |field, cx| {
                                                        field.set_text(
                                                            &script_for_click,
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                }
                                                this.refresh_validation_and_notify(cx);
                                            }),
                                        )
                                    })),
                                cx,
                            ),
                        )
                    })
                    .child(self.render_form_row(
                        "Arguments",
                        self.render_input_box(&editors.npm_args, None, true, window, cx),
                        cx,
                    ));
            }
            RunConfigurationKind::Generic(_) => {
                container = container
                    .child(self.render_form_row(
                        "Command",
                        self.render_input_box(
                            &editors.generic_command,
                            self.error_for(config.id, &ValidationField::Command),
                            true,
                            window,
                            cx,
                        ),
                        cx,
                    ))
                    .child(self.render_form_row(
                        "Arguments",
                        self.render_input_box(&editors.generic_args, None, true, window, cx),
                        cx,
                    ));
            }
            RunConfigurationKind::Debug(_) => {}
        }
        container
    }

    fn render_debug_summary(
        &self,
        config: &RunConfiguration,
        debug: &DebugConfig,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = cx.theme().colors();
        v_flex()
            .id("run-config-debug-form")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(16.))
            .py(px(12.))
            .gap(px(8.))
            .child(
                h_flex()
                    .gap(px(8.))
                    .pb(px(10.))
                    .mb(px(4.))
                    .border_b_1()
                    .border_color(colors.border_variant)
                    .child(config_type_icon(
                        RunConfigurationType::Debug,
                        IconSize::Medium,
                    ))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text)
                            .child(config.name.clone()),
                    ),
            )
            .child(
                self.render_form_row(
                    "Adapter",
                    div()
                        .pt(px(5.))
                        .text_size(px(13.))
                        .text_color(colors.text)
                        .child(debug.adapter.clone()),
                    cx,
                ),
            )
            .child(
                self.render_form_row(
                    "Request",
                    div()
                        .pt(px(5.))
                        .text_size(px(13.))
                        .text_color(colors.text)
                        .child(debug.request_summary.clone()),
                    cx,
                ),
            )
            .when_some(config.cwd.clone(), |this, cwd| {
                this.child(
                    self.render_form_row(
                        "Working directory",
                        div()
                            .pt(px(5.))
                            .text_size(px(13.))
                            .text_color(colors.text)
                            .child(cwd),
                        cx,
                    ),
                )
            })
            .child(
                self.render_form_row(
                    "",
                    div()
                        .text_size(px(12.))
                        .text_color(colors.text_placeholder)
                        .child("Debug scenarios are configured in debug.json."),
                    cx,
                ),
            )
            .child(self.render_form_row(
                "",
                h_flex().child({
                    let dialog = cx.weak_entity();
                    Self::render_dialog_button(
                        "open-debug-json",
                        "Open debug.json",
                        None,
                        false,
                        false,
                        cx,
                        move |window, cx| {
                            dialog
                                .update(cx, |this, cx| this.open_debug_json(window, cx))
                                .log_err();
                        },
                    )
                }),
                cx,
            ))
    }

    fn render_form(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(config) = self.selected_config() else {
            let link_color = cx.theme().colors().text_accent;
            let muted = cx.theme().colors().text_placeholder;
            return v_flex()
                .flex_1()
                .h_full()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .text_size(px(13.))
                .text_color(muted)
                .child(
                    div()
                        .id("empty-form-add-link")
                        .cursor_pointer()
                        .text_color(link_color)
                        .hover(|s| s.underline())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_add_popup(window, cx);
                        }))
                        .child("Add new run configuration…"),
                )
                .child("or select run configuration to edit")
                .into_any_element();
        };

        if let RunConfigurationKind::Debug(debug) = &config.kind {
            return self
                .render_debug_summary(config, debug, cx)
                .into_any_element();
        }

        let Some(editors) = &self.form_editors else {
            return div().into_any_element();
        };

        let store_as_project = config.scope == ConfigurationScope::Project;
        let allow_multiple = config.allow_concurrent_runs;
        let has_project_dir = self.project_tasks_path.is_some();
        let config_id = config.id;
        let type_label = config.config_type().label();
        let preview = command_line_preview(config);
        let name_error = self.error_for(config_id, &ValidationField::Name);
        let modify_menu = self.render_modify_options_menu(cx);
        let colors = cx.theme().colors();
        let divider = colors.border_variant;
        let fg_strong = colors.text;
        let fg_muted = colors.text_muted;
        let link_color = colors.text_accent;
        let muted_color = colors.text_disabled;
        let preview_bg = colors.background;
        let chip_bg = colors.element_hover;
        let store_dialog = cx.weak_entity();
        let before_launch_expanded = self.before_launch_expanded;
        let kind_fields = self.render_kind_fields(config, editors, window, cx);
        let env_field = self.render_env_field(config_id, editors, window, cx);
        let path_options = [
            (FormOption::EnvFiles, &editors.env_files),
            (FormOption::InputFile, &editors.input_file),
        ]
        .into_iter()
        .filter(|(option, _)| self.shows_option(*option))
        .map(|(option, editor)| {
            let field = self.render_path_option(option, editor, window, cx);
            self.render_form_row(option.label(), field, cx)
                .into_any_element()
        })
        .collect::<Vec<_>>();
        let before_launch =
            before_launch_expanded.then(|| self.render_before_launch(config, editors, window, cx));

        v_flex()
            .id("run-config-form")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(16.))
            .py(px(12.))
            .gap(px(8.))
            // OpenIDEA .formHeader: Name input + Store as project file inline, bottom border.
            .child(
                div()
                    .w_full()
                    .pb(px(10.))
                    .mb(px(4.))
                    .border_b_1()
                    .border_color(divider)
                    .child(
                        self.render_form_row(
                            "Name",
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(16.))
                                .items_start()
                                .child(div().flex_1().min_w(px(160.)).child(self.render_input_box(
                                    &editors.name,
                                    name_error,
                                    false,
                                    window,
                                    cx,
                                )))
                                .child(div().pt(px(6.)).flex_none().child(
                                    Self::render_checkbox_control(
                                        "store-as-project-file",
                                        store_as_project,
                                        !has_project_dir && !store_as_project,
                                        "Store as project file",
                                        cx,
                                        move |shared, _, cx| {
                                            store_dialog
                                                .update(cx, |this, cx| {
                                                    if let Some(cfg) = this.selected_config_mut() {
                                                        cfg.scope = if shared {
                                                            ConfigurationScope::Project
                                                        } else {
                                                            ConfigurationScope::Global
                                                        };
                                                    }
                                                    cx.notify();
                                                })
                                                .log_err();
                                        },
                                    ),
                                )),
                            cx,
                        ),
                    ),
            )
            // OpenIDEA .formSection: bold type title + Modify options link + ⌥M hint.
            .child(
                h_flex()
                    .relative()
                    .w_full()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(fg_strong)
                            .child(type_label),
                    )
                    .child(
                        h_flex()
                            .id("modify-options-trigger")
                            .flex_none()
                            .gap(px(2.))
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(13.))
                            .text_color(link_color)
                            .hover(|s| s.underline())
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.modify_menu_open = !this.modify_menu_open;
                                cx.notify();
                            }))
                            .child("Modify options")
                            .child(
                                Icon::new(IconName::ChevronDown)
                                    .size(IconSize::XSmall)
                                    .color(Color::Accent),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(muted_color)
                            .child(if cfg!(target_os = "macos") {
                                "⌥M"
                            } else {
                                "Alt+M"
                            }),
                    )
                    .when_some(modify_menu, |this, menu| {
                        this.child(div().absolute().top(px(22.)).right_0().child(menu))
                    }),
            )
            .child(kind_fields)
            .child(self.render_form_row(
                "Working directory",
                self.render_input_box(&editors.cwd, None, true, window, cx),
                cx,
            ))
            .child(self.render_form_row("Environment variables", env_field, cx))
            .children(path_options)
            .child(
                v_flex()
                    .w_full()
                    .pt(px(2.))
                    .gap(px(4.))
                    .child(
                        h_flex()
                            .id("before-launch-toggle")
                            .gap(px(4.))
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(13.))
                            .text_color(fg_muted)
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.before_launch_expanded = !this.before_launch_expanded;
                                cx.notify();
                            }))
                            .child(
                                Icon::new(if before_launch_expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                            )
                            .child("Before launch"),
                    )
                    .children(before_launch),
            )
            // Option chips (OpenIDEA .chips / .chip).
            .when(allow_multiple, |this| {
                this.child(
                    h_flex().w_full().flex_wrap().gap(px(6.)).child(
                        h_flex()
                            .px(px(10.))
                            .pr(px(4.))
                            .py(px(2.))
                            .gap(px(4.))
                            .items_center()
                            .rounded_full()
                            .bg(chip_bg)
                            .text_size(px(12.))
                            .text_color(fg_strong)
                            .child("Allow multiple instances")
                            .child(
                                IconButton::new("chip-remove-allow-multiple", IconName::Close)
                                    .icon_size(IconSize::Custom(rems_from_px(10_f32)))
                                    .tooltip(Tooltip::text("Remove 'Allow multiple instances'"))
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        if let Some(cfg) = this.selected_config_mut() {
                                            cfg.allow_concurrent_runs = false;
                                        }
                                        cx.notify();
                                    })),
                            ),
                    ),
                )
            })
            // Command line preview (OpenIDEA .editPreview).
            .child(
                v_flex()
                    .w_full()
                    .mt(px(8.))
                    .px(px(10.))
                    .py(px(8.))
                    .gap(px(4.))
                    .rounded(px(4.))
                    .bg(preview_bg)
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(muted_color)
                            .child("Command line"),
                    )
                    .child(
                        div()
                            .w_full()
                            .font(theme::theme_settings(cx).buffer_font(cx).clone())
                            .text_size(px(12.))
                            .text_color(fg_strong)
                            .child(
                                if preview.is_empty() {
                                    "—"
                                } else {
                                    preview.as_str()
                                }
                                .to_string(),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_dialog_button(
        id: &'static str,
        label: &'static str,
        icon: Option<IconName>,
        primary: bool,
        disabled: bool,
        cx: &App,
        on_click: impl Fn(&mut Window, &mut App) + 'static,
    ) -> impl IntoElement {
        let colors = cx.theme().colors();
        let accent = colors.border_focused;
        let accent_hover = accent.blend(colors.text.opacity(0.14));
        let bg = if disabled {
            gpui::transparent_black()
        } else if primary {
            accent
        } else {
            colors.element_background
        };
        let border = if disabled {
            colors.border_variant
        } else if primary {
            accent
        } else {
            colors.border
        };
        let fg = if disabled {
            colors.text_disabled
        } else if primary {
            gpui::white()
        } else {
            colors.text
        };
        let hover_bg = if primary {
            accent_hover
        } else {
            colors.element_hover
        };

        h_flex()
            .id(id)
            .h(px(CONTROL_HEIGHT))
            .min_w(px(72.))
            .px(px(16.))
            .gap(px(6.))
            .items_center()
            .justify_center()
            .rounded(px(CONTROL_RADIUS))
            .bg(bg)
            .border_1()
            .border_color(border)
            .text_color(fg)
            .text_size(px(13.))
            .whitespace_nowrap()
            .when(!disabled, |this| {
                this.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(move |_, window, cx| on_click(window, cx))
            })
            .when_some(icon, |this, icon_name| {
                this.child(
                    Icon::new(icon_name)
                        .size(IconSize::Small)
                        .color(if disabled {
                            Color::Disabled
                        } else {
                            Color::Custom(fg)
                        }),
                )
            })
            .child(label)
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let dirty = self.has_unsaved_changes();
        let has_errors = !self.validation_errors.is_empty();
        let can_apply = dirty && !has_errors && !self.saving;
        let can_ok = (!dirty || !has_errors) && !self.saving;
        let can_launch = self
            .selected_config()
            .is_some_and(|c| !c.config_type().is_debug())
            && !has_errors
            && !self.saving;
        let footer_bottom_padding = if cfg!(target_os = "macos") { 16. } else { 12. };

        let cancel_dialog = cx.weak_entity();
        let apply_dialog = cx.weak_entity();
        let ok_dialog = cx.weak_entity();
        let run_dialog = cx.weak_entity();
        let debug_dialog = cx.weak_entity();

        let cancel_button = Self::render_dialog_button(
            "run-config-cancel",
            "Cancel",
            None,
            false,
            false,
            cx,
            move |_, cx| {
                cancel_dialog
                    .update(cx, |this, cx| {
                        this.save_task = None;
                        this.pending_launch = None;
                        cx.emit(DismissEvent);
                    })
                    .log_err();
            },
        );
        let apply_button = Self::render_dialog_button(
            "run-config-apply",
            "Apply",
            None,
            false,
            !can_apply,
            cx,
            move |window, cx| {
                apply_dialog
                    .update(cx, |this, cx| this.apply(false, window, cx))
                    .log_err();
            },
        );
        let ok_button = Self::render_dialog_button(
            "run-config-ok",
            "OK",
            None,
            true,
            !can_ok,
            cx,
            move |window, cx| {
                ok_dialog
                    .update(cx, |this, cx| this.apply(true, window, cx))
                    .log_err();
            },
        );

        // OpenIDEA DialogWrapper order: macOS Cancel · Apply · OK; elsewhere OK · Cancel · Apply.
        let right_buttons = if cfg!(target_os = "macos") {
            h_flex()
                .gap(px(12.))
                .flex_none()
                .child(cancel_button)
                .child(apply_button)
                .child(ok_button)
        } else {
            h_flex()
                .gap(px(12.))
                .flex_none()
                .child(ok_button)
                .child(cancel_button)
                .child(apply_button)
        };

        h_flex()
            .w_full()
            .px(px(16.))
            .pt(px(12.))
            .pb(px(footer_bottom_padding))
            .gap(px(12.))
            .justify_between()
            .items_center()
            .child(
                h_flex()
                    .min_w_0()
                    .flex_1()
                    .gap(px(8.))
                    .items_center()
                    .child(Self::render_dialog_button(
                        "run-config-footer-run",
                        "Run",
                        Some(IconName::PlayOutlined),
                        false,
                        !can_launch,
                        cx,
                        move |window, cx| {
                            run_dialog
                                .update(cx, |this, cx| this.launch(false, window, cx))
                                .log_err();
                        },
                    ))
                    .child(Self::render_dialog_button(
                        "run-config-footer-debug",
                        "Debug",
                        Some(IconName::Debug),
                        false,
                        !can_launch,
                        cx,
                        move |window, cx| {
                            debug_dialog
                                .update(cx, |this, cx| this.launch(true, window, cx))
                                .log_err();
                        },
                    ))
                    .when(has_errors, |this| {
                        this.child(
                            h_flex()
                                .gap(px(6.))
                                .items_center()
                                .text_size(px(13.))
                                .text_color(cx.theme().status().error)
                                .child(
                                    Icon::new(IconName::XCircleFilled)
                                        .size(IconSize::Custom(rems_from_px(13_f32)))
                                        .color(Color::Error),
                                )
                                .child("Fix the highlighted fields"),
                        )
                    })
                    .when_some(self.save_error.clone(), |this, error| {
                        this.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(cx.theme().status().error)
                                .child(error),
                        )
                    }),
            )
            .child(right_buttons)
    }
}

impl Render for EditConfigurationsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border_color = cx.theme().colors().border;
        let divider_color = cx.theme().colors().border_variant;
        let bg_color = cx.theme().colors().surface_background;
        let title_color = cx.theme().colors().text;
        let add_popup = self.render_add_popup(window, cx);
        let env_dialog = self.render_env_dialog(window, cx);

        v_flex()
            .id("edit-configurations-dialog")
            .relative()
            .key_context("EditConfigurationsDialog")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::confirm))
            .on_key_down(cx.listener(Self::on_dialog_key_down))
            .w(px(DIALOG_WIDTH))
            .max_w_full()
            .max_h_full()
            .bg(bg_color)
            .border_1()
            .border_color(border_color)
            .rounded(px(DIALOG_RADIUS))
            .shadow(ElevationIndex::ModalSurface.shadow(cx))
            .overflow_hidden()
            .child(
                h_flex()
                    .w_full()
                    .h(px(DIALOG_TITLE_BAR_HEIGHT))
                    .flex_none()
                    .when(cfg!(target_os = "macos"), |this| this.px(px(16.)))
                    .when(!cfg!(target_os = "macos"), |this| {
                        this.pl(px(14.)).pr(px(6.))
                    })
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(title_color)
                            .child("Run/Debug Configurations"),
                    )
                    .when(!cfg!(target_os = "macos"), |this| {
                        this.child(
                            IconButton::new("run-config-close", IconName::Close)
                                .icon_size(IconSize::Small)
                                .tooltip(Tooltip::text("Close"))
                                .on_click(cx.listener(|_, _, _window, cx| {
                                    cx.emit(DismissEvent);
                                })),
                        )
                    }),
            )
            .child(
                h_flex()
                    .relative()
                    .h(px(DIALOG_BODY_HEIGHT))
                    .min_h_0()
                    .w_full()
                    .child(
                        v_flex()
                            .relative()
                            .w(px(SIDEBAR_WIDTH))
                            .h_full()
                            .flex_none()
                            .bg(bg_color)
                            .border_r_1()
                            .border_color(divider_color)
                            .child(self.render_sidebar_toolbar(cx))
                            .child(self.render_tree(cx))
                            .child(
                                div()
                                    .id("edit-config-templates-link")
                                    .flex_none()
                                    .mx(px(12.))
                                    .my(px(8.))
                                    .text_size(px(13.))
                                    .text_color(cx.theme().colors().text_disabled)
                                    .tooltip(Tooltip::text(
                                        "Configuration templates are not supported yet",
                                    ))
                                    .child("Edit configuration templates…"),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .bg(bg_color)
                            .child(self.render_form(window, cx)),
                    )
                    .when_some(add_popup, |this, popup| this.child(popup)),
            )
            .child(self.render_footer(cx))
            .when_some(env_dialog, |this, dialog| this.child(dialog))
    }
}

fn go_run_kind_button(
    run_kind: GoRunKind,
    dialog: WeakEntity<EditConfigurationsDialog>,
) -> ToggleButtonSimple {
    ToggleButtonSimple::new(run_kind.label(), move |_, _, cx| {
        dialog
            .update(cx, |this, cx| {
                if let Some(RunConfigurationKind::GoBuild(go)) =
                    this.selected_config_mut().map(|config| &mut config.kind)
                {
                    go.run_kind = run_kind;
                }
                cx.notify();
            })
            .log_err();
    })
}

fn go_test_kind_button(
    test_kind: GoTestKind,
    dialog: WeakEntity<EditConfigurationsDialog>,
) -> ToggleButtonSimple {
    ToggleButtonSimple::new(test_kind.label(), move |_, _, cx| {
        dialog
            .update(cx, |this, cx| {
                if let Some(RunConfigurationKind::GoTest(go_test)) =
                    this.selected_config_mut().map(|config| &mut config.kind)
                {
                    go_test.test_kind = test_kind;
                }
                cx.notify();
            })
            .log_err();
    })
}

fn cargo_command_button(
    label: &'static str,
    command: CargoCommand,
    dialog: WeakEntity<EditConfigurationsDialog>,
) -> ToggleButtonSimple {
    ToggleButtonSimple::new(label, move |_, window, cx| {
        dialog
            .update(cx, |this, cx| {
                if let Some(RunConfigurationKind::Cargo(cargo)) =
                    this.selected_config_mut().map(|config| &mut config.kind)
                {
                    cargo.subcommand = command.clone();
                }
                if let CargoCommand::Custom(value) = &command {
                    if let Some(editors) = &this.form_editors {
                        editors.cargo_custom_subcommand.update(cx, |field, cx| {
                            field.set_text(value, window, cx);
                        });
                    }
                }
                this.refresh_validation_and_notify(cx);
            })
            .log_err();
    })
}

fn shell_mode_button(
    mode: ShellScriptMode,
    dialog: WeakEntity<EditConfigurationsDialog>,
) -> ToggleButtonSimple {
    ToggleButtonSimple::new(mode.label(), move |_, _, cx| {
        dialog
            .update(cx, |this, cx| {
                if let Some(RunConfigurationKind::ShellScript(shell)) =
                    this.selected_config_mut().map(|config| &mut config.kind)
                {
                    shell.mode = mode;
                }
                this.refresh_validation_and_notify(cx);
            })
            .log_err();
    })
}

fn new_input(
    window: &mut Window,
    cx: &mut Context<EditConfigurationsDialog>,
    placeholder: &'static str,
    tab_index: isize,
    value: &str,
) -> Entity<InputField> {
    cx.new(|cx| {
        let field = InputField::new(window, cx, placeholder).tab_index(tab_index);
        field.set_text(value, window, cx);
        field
    })
}

fn subscribe_input_with_window(
    input: &Entity<InputField>,
    window: &mut Window,
    cx: &mut Context<EditConfigurationsDialog>,
    mut on_change: impl FnMut(
        &mut EditConfigurationsDialog,
        String,
        &mut Window,
        &mut Context<EditConfigurationsDialog>,
    ) + 'static,
) -> Subscription {
    let entity = cx.weak_entity();
    let input_weak = input.downgrade();
    let editor = input.read(cx).editor().clone();
    editor.subscribe(
        Box::new(move |event, window, cx| {
            if !matches!(event, ErasedEditorEvent::BufferEdited) {
                return;
            }
            let Some(text) = input_weak.read_with(cx, |field, cx| field.text(cx)).ok() else {
                return;
            };
            entity
                .update(cx, |this, cx| on_change(this, text, window, cx))
                .log_err();
        }),
        window,
        cx,
    )
}

/// Formats environment variables as semicolon-delimited `KEY=value` pairs (matching OpenIDEA).
fn format_env(env: &[(String, String)]) -> String {
    env.iter()
        .map(|(k, v)| {
            let mut escaped = String::with_capacity(v.len());
            for ch in v.chars() {
                if ch == '\\' || ch == ';' {
                    escaped.push('\\');
                }
                escaped.push(ch);
            }
            format!("{k}={escaped}")
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// Parses semicolon-delimited or newline-delimited `KEY=value` pairs (matching OpenIDEA).
fn parse_env(text: &str) -> Vec<(String, String)> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let multiline = trimmed.contains('\n');
    let entries: Vec<String> = if multiline {
        trimmed.lines().map(ToOwned::to_owned).collect()
    } else {
        let mut out = Vec::new();
        let mut current = String::new();
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                if let Some(&next) = chars.peek() {
                    if next == ';' || next == '\\' {
                        current.push(next);
                        chars.next();
                        continue;
                    }
                }
            }
            if ch == ';' {
                out.push(std::mem::take(&mut current));
            } else {
                current.push(ch);
            }
        }
        out.push(current);
        out
    };

    let mut result = Vec::new();
    for raw in entries {
        let line = if multiline {
            raw.trim()
        } else {
            raw.trim_start()
        };
        if line.is_empty() || (multiline && line.starts_with('#')) {
            continue;
        }
        let line = if multiline {
            line.strip_prefix("export ")
                .map(str::trim_start)
                .unwrap_or(line)
        } else {
            line
        };
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_string();
        let value = if multiline {
            let v = value.trim();
            if (v.starts_with('"') && v.ends_with('"') && v.len() >= 2)
                || (v.starts_with('\'') && v.ends_with('\'') && v.len() >= 2)
            {
                v[1..v.len() - 1].to_string()
            } else {
                v.to_string()
            }
        } else {
            value.to_string()
        };
        result.push((key, value));
    }
    result
}

/// Renders an `InputField`'s underlying editor using OpenIDEA's font tokens:
/// plain fields use the UI font at 13px; mono fields use the buffer/mono font at 13px.
fn render_styled_editor(
    erased: &Arc<dyn ui_input::ErasedEditor>,
    mono: bool,
    window: &mut Window,
    cx: &App,
) -> gpui::AnyElement {
    let Some(editor_entity) = erased.as_any().downcast_ref::<Entity<Editor>>() else {
        return erased.render(window, cx);
    };
    let settings = theme::theme_settings(cx);
    let font = if mono {
        settings.buffer_font(cx)
    } else {
        settings.ui_font(cx)
    };
    let colors = cx.theme().colors();
    let text_style = TextStyle {
        font_family: font.family.clone(),
        font_features: font.features.clone(),
        font_fallbacks: font.fallbacks.clone(),
        font_size: px(13.).into(),
        font_weight: font.weight,
        font_style: FontStyle::Normal,
        line_height: relative(1.2),
        color: colors.text,
        ..Default::default()
    };
    let editor_style = EditorStyle {
        background: colors.ghost_element_background,
        local_player: cx.theme().players().local(),
        syntax: cx.theme().syntax().clone(),
        text: text_style,
        ..Default::default()
    };
    EditorElement::new(editor_entity, editor_style).into_any_element()
}

fn command_line_preview(config: &RunConfiguration) -> String {
    let (command, args) = config.kind.to_command_and_args();
    if command.trim().is_empty() {
        return String::new();
    }
    if args.is_empty() {
        command
    } else {
        format!("{command} {}", join_args(&args))
    }
}

fn subscribe_input(
    input: &Entity<InputField>,
    window: &mut Window,
    cx: &mut Context<EditConfigurationsDialog>,
    mut on_change: impl FnMut(
        &mut EditConfigurationsDialog,
        String,
        &mut Context<EditConfigurationsDialog>,
    ) + 'static,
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

    #[gpui::test]
    async fn preparation_of_a_launch_can_be_edited(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        let tasks = r#"[
  { "label": "App", "command": "app" },
  { "label": "Build", "command": "build" }
]"#;
        app_state
            .fs
            .as_fake()
            .insert_tree("/root", json!({ ".zed": { "tasks.json": tasks } }))
            .await;
        let project = Project::test(app_state.fs.clone(), ["/root".as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        cx.run_until_parked();
        workspace.update_in(cx, |workspace, window, cx| {
            open_edit_configurations(workspace, Some("App".into()), window, cx);
        });
        cx.run_until_parked();
        let dialog = workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_modal::<EditConfigurationsDialog>(cx)
                .unwrap()
        });

        dialog.update_in(cx, |dialog, window, cx| {
            assert!(!dialog.shows_option(FormOption::EnvFiles));
            dialog.toggle_option(FormOption::EnvFiles, window, cx);
            dialog.toggle_option(FormOption::InputFile, window, cx);
            assert!(dialog.shows_option(FormOption::EnvFiles));
            assert!(!dialog.has_unsaved_changes());
            let editors = dialog.form_editors.as_ref().unwrap();
            let (env_files, input_file) = (editors.env_files.clone(), editors.input_file.clone());
            env_files.update(cx, |field, cx| {
                field.set_text(".env; local.env", window, cx)
            });
            input_file.update(cx, |field, cx| field.set_text("in.txt", window, cx));

            let build = dialog
                .draft
                .iter()
                .find(|config| config.name == "Build")
                .unwrap()
                .id;
            dialog.add_before_launch_run(build, window, cx);
            dialog.add_before_launch_command(window, cx);
            assert_eq!(dialog.draft[0].before_launch.len(), 2);
        });
        cx.run_until_parked();
        dialog.update_in(cx, |dialog, window, cx| {
            assert!(
                dialog
                    .validation_errors
                    .values()
                    .flatten()
                    .any(|error| error.field == ValidationField::BeforeLaunch),
                "a step without a command"
            );
            let command = dialog.form_editors.as_ref().unwrap().before_launch_commands[&1]
                .0
                .clone();
            command.update(cx, |field, cx| field.set_text("make x", window, cx));
        });
        cx.run_until_parked();
        dialog.update_in(cx, |dialog, window, cx| {
            // The step follows the new name of its configuration.
            dialog.draft[1].name = "Compile".into();
            dialog.recompute_validation();
            dialog.apply(false, window, cx);
        });
        cx.run_until_parked();

        let saved = app_state
            .fs
            .load(std::path::Path::new("/root/.zed/tasks.json"))
            .await
            .unwrap();
        let saved: serde_json::Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(saved[0]["env_files"], json!([".env", "local.env"]));
        assert_eq!(saved[0]["input_file"], "in.txt");
        assert_eq!(
            saved[0]["before_launch"],
            json!([
                { "kind": "run", "target": "Compile" },
                { "kind": "command", "target": "make x" }
            ])
        );
        assert_eq!(saved[1], json!({ "label": "Compile", "command": "build" }));
        dialog.read_with(cx, |dialog, _| assert!(!dialog.has_unsaved_changes()));
    }

    #[gpui::test]
    async fn edit_configurations_action_selects_toolbar_detected_configuration(
        cx: &mut TestAppContext,
    ) {
        let app_state = init_test(cx);
        cx.update(init);
        app_state
            .fs
            .as_fake()
            .insert_tree(
                "/root",
                json!({
                    ".zed": {
                        "debug.json": r#"[{"label":"Debug dbg-go","adapter":"Delve","request":"launch","program":"."}]"#,
                    }
                }),
            )
            .await;

        let project = Project::test(app_state.fs.clone(), ["/root".as_ref()], cx).await;
        let detected = DetectedConfiguration {
            template: TaskTemplate {
                label: "go run $ZED_CUSTOM_GO_PACKAGE".to_string(),
                command: "go".to_string(),
                args: vec!["run".to_string(), ".".to_string()],
                ..TaskTemplate::default()
            },
            display_label: "go run .".to_string(),
        };
        cx.update(|cx| {
            set_detected_configurations(&project, vec![detected], cx);
            set_selected_configuration(&project, Some("go run $ZED_CUSTOM_GO_PACKAGE".into()), cx);
        });
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        cx.run_until_parked();

        workspace.update_in(cx, |workspace, window, cx| {
            window.focus(&workspace.focus_handle(cx), cx);
            window.dispatch_action(Box::new(EditConfigurations), cx);
        });
        cx.run_until_parked();

        let dialog = workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_modal::<EditConfigurationsDialog>(cx)
                .expect("dialog should be open")
        });
        dialog.read_with(cx, |dialog, _| {
            let selected = dialog
                .selected_config()
                .expect("a configuration is selected");
            assert_eq!(selected.name, "go run .");
            assert_eq!(
                dialog.label_of(selected).as_ref(),
                "go run $ZED_CUSTOM_GO_PACKAGE"
            );
        });
    }

    #[gpui::test]
    async fn detected_configuration_is_listed_and_written_only_once_changed(
        cx: &mut TestAppContext,
    ) {
        let app_state = init_test(cx);
        app_state.fs.as_fake().insert_tree("/root", json!({})).await;
        let tasks_path = std::path::Path::new("/root/.oneide/tasks.json");

        let project = Project::test(app_state.fs.clone(), ["/root".as_ref()], cx).await;
        let detected = DetectedConfiguration {
            template: TaskTemplate {
                label: "go run $ZED_CUSTOM_GO_PACKAGE".to_string(),
                command: "go".to_string(),
                args: vec!["run".to_string(), ".".to_string()],
                ..TaskTemplate::default()
            },
            display_label: "go run .".to_string(),
        };
        cx.update(|cx| set_detected_configurations(&project, vec![detected], cx));
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        cx.run_until_parked();

        workspace.update_in(cx, |workspace, window, cx| {
            open_edit_configurations(
                workspace,
                Some("go run $ZED_CUSTOM_GO_PACKAGE".into()),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        let dialog = workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_modal::<EditConfigurationsDialog>(cx)
                .expect("dialog should be open")
        });

        dialog.update_in(cx, |dialog, window, cx| {
            let selected = dialog
                .selected_config()
                .expect("a configuration is selected");
            assert_eq!(selected.name, "go run .");
            assert_eq!(
                dialog.label_of(selected).as_ref(),
                "go run $ZED_CUSTOM_GO_PACKAGE"
            );
            assert!(!dialog.has_unsaved_changes());
            dialog.apply(false, window, cx);
        });
        cx.run_until_parked();
        assert!(!app_state.fs.is_file(tasks_path).await);

        dialog.update_in(cx, |dialog, window, cx| {
            let editors = dialog.form_editors.as_ref().expect("form editors");
            editors
                .name
                .update(cx, |field, cx| field.set_text("Serve", window, cx));
        });
        cx.run_until_parked();
        dialog.update_in(cx, |dialog, window, cx| dialog.apply(false, window, cx));
        cx.run_until_parked();

        let saved = app_state
            .fs
            .load(tasks_path)
            .await
            .expect("tasks.json created");
        assert!(saved.contains("\"Serve\""), "{saved}");
        dialog.read_with(cx, |dialog, _| {
            assert!(dialog.detected.is_empty());
            assert!(!dialog.has_unsaved_changes());
        });
    }

    #[gpui::test]
    async fn add_popup_filters_and_creates_go_build_configuration(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        app_state.fs.as_fake().insert_tree("/root", json!({})).await;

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
            dialog.toggle_add_popup(window, cx);
            let popup = dialog.add_popup.as_ref().expect("popup should be open");
            popup
                .search_input
                .update(cx, |field, cx| field.set_text("go", window, cx));
        });
        cx.run_until_parked();

        dialog.update_in(cx, |dialog, window, cx| {
            let popup = dialog.add_popup.as_ref().expect("popup still open");
            assert_eq!(
                popup.filtered_types(),
                vec![
                    RunConfigurationType::GoBuild,
                    RunConfigurationType::GoTest,
                    RunConfigurationType::Cargo,
                ]
            );
            dialog.confirm(&Confirm, window, cx);
        });
        cx.run_until_parked();

        dialog.update_in(cx, |dialog, window, cx| {
            assert!(dialog.add_popup.is_none());
            assert_eq!(dialog.draft.len(), 1);
            assert_eq!(dialog.draft[0].config_type(), RunConfigurationType::GoBuild);
            dialog.apply(false, window, cx);
        });
        cx.run_until_parked();

        let saved = app_state
            .fs
            .load(std::path::Path::new("/root/.oneide/tasks.json"))
            .await
            .expect("tasks.json created");
        assert!(saved.contains("\"command\": \"go\""));
        assert!(saved.contains("\"run\""));
    }

    #[gpui::test]
    async fn duplicate_name_triggers_validation_and_blocks_apply(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        app_state
            .fs
            .as_fake()
            .insert_tree(
                "/root",
                json!({
                    ".zed": {
                        "tasks.json": r#"[
                            {"label": "A", "command": "cargo", "args": ["build"]},
                            {"label": "B", "command": "cargo", "args": ["test"]}
                        ]"#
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
            open_edit_configurations(workspace, Some("B".into()), window, cx);
        });
        cx.run_until_parked();

        let dialog = workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_modal::<EditConfigurationsDialog>(cx)
                .expect("dialog should be open")
        });

        dialog.update_in(cx, |dialog, window, cx| {
            let editors = dialog.form_editors.as_ref().expect("form editors");
            editors
                .name
                .update(cx, |field, cx| field.set_text("A", window, cx));
        });
        cx.run_until_parked();

        dialog.update_in(cx, |dialog, window, cx| {
            assert!(!dialog.validation_errors.is_empty());
            dialog.apply(true, window, cx);
        });
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, cx| {
            assert!(
                workspace
                    .active_modal::<EditConfigurationsDialog>(cx)
                    .is_some(),
                "dialog should remain open when validation fails"
            );
        });
    }

    #[gpui::test]
    async fn env_editor_and_npm_scripts_work(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        app_state
            .fs
            .as_fake()
            .insert_tree(
                "/root",
                json!({
                    "package.json": r#"{"name":"app","scripts":{"dev":"vite","build":"tsc"}}"#,
                    ".zed": {
                        "tasks.json": r#"[{"label": "Dev", "command": "npm", "args": ["run", "dev"]}]"#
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

        let (key_input, value_input) = dialog.update_in(cx, |dialog, window, cx| {
            assert_eq!(
                dialog.npm_scripts,
                Some(vec!["build".to_string(), "dev".to_string()])
            );
            dialog.add_env_row(window, cx);
            let row = &dialog.form_editors.as_ref().expect("editors").env_rows[0];
            (row.key.clone(), row.value.clone())
        });
        cx.run_until_parked();

        key_input.update_in(cx, |field, window, cx| {
            field.set_text("NODE_ENV", window, cx);
        });
        value_input.update_in(cx, |field, window, cx| {
            field.set_text("development", window, cx);
        });
        cx.run_until_parked();

        dialog.update_in(cx, |dialog, window, cx| {
            dialog.apply(false, window, cx);
        });
        cx.run_until_parked();

        let saved = app_state
            .fs
            .load(std::path::Path::new("/root/.zed/tasks.json"))
            .await
            .expect("tasks.json readable");
        let parsed: Vec<task::TaskTemplate> =
            settings_json::parse_json_with_comments(&saved).expect("valid tasks.json");
        assert_eq!(parsed.len(), 1);
        assert_eq!(
            parsed[0].env.get("NODE_ENV").map(String::as_str),
            Some("development")
        );
    }
}
