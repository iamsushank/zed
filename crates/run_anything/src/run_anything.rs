use std::sync::Arc;

use collections::HashMap;
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, ParentElement,
    Render, SharedString, Styled, Task, TaskExt, WeakEntity, Window, actions,
};
use picker::{ErasedEditor, Picker, PickerDelegate};
use project::{Project, TaskSourceKind};
use run_configurations::config_type_icon;
use serde::{Deserialize, Serialize};
use task::{TaskContext, TaskTemplate, TaskVariables};
use title_bar::{ListedRunConfiguration, debug_labeled_configuration, list_run_configurations};
use ui::{
    Divider, HighlightedLabel, Icon, IconName, KeyBinding, Label, ListItem, ListItemSpacing,
    prelude::*,
};
use util::ResultExt;
use workspace::{ModalView, Workspace};

actions!(
    run_anything,
    [
        /// Opens the Run Anything popup, or closes it.
        Toggle,
        /// Debugs the selected run configuration.
        DebugSelected,
    ]
);

const POPUP_WIDTH_PX: f32 = 670.;
const MAX_HISTORY: usize = 20;
const HISTORY_KEY_PREFIX: &str = "run_anything_history:";
const COMMAND_STARTERS: &[&str] = &[
    "cargo", "go", "npm", "npx", "yarn", "pnpm", "make", "cmake", "python", "python3", "node",
    "deno", "bun", "rustc", "git", "mvn", "gradle", "dotnet", "swift", "zig", "just", "task",
];

pub fn init(cx: &mut App) {
    cx.observe_new(RunAnything::register).detach();
}

pub struct RunAnything {
    picker: Entity<Picker<RunAnythingDelegate>>,
}

impl ModalView for RunAnything {}

impl EventEmitter<DismissEvent> for RunAnything {}

impl Focusable for RunAnything {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for RunAnything {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("RunAnything")
            .on_action(cx.listener(|this, _: &DebugSelected, window, cx| {
                this.picker.update(cx, |picker, cx| {
                    picker.delegate.confirm(true, window, cx);
                });
            }))
            .child(self.picker.clone())
    }
}

impl RunAnything {
    fn register(workspace: &mut Workspace, _: Option<&mut Window>, _: &mut Context<Workspace>) {
        workspace.register_action(|workspace, _: &Toggle, window, cx| {
            Self::toggle(workspace, window, cx)
        });
    }

    pub fn toggle(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
        if workspace.active_modal::<RunAnything>(cx).is_some() {
            workspace.hide_modal(window, cx);
            return;
        }

        if workspace.has_active_modal(window, cx) && !workspace.hide_modal(window, cx) {
            return;
        }

        let Some(previous_focus_handle) = window.focused(cx) else {
            return;
        };

        let weak_workspace = cx.weak_entity();
        let project = workspace.project().clone();
        workspace.toggle_modal(window, cx, move |window, cx| {
            RunAnything::new(weak_workspace, project, previous_focus_handle, window, cx)
        });
    }

    fn new(
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        previous_focus_handle: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let history = load_history(&project, cx);
        let delegate = RunAnythingDelegate {
            run_anything: cx.entity().downgrade(),
            workspace,
            project,
            previous_focus_handle,
            configurations: Vec::new(),
            history,
            entries: Vec::new(),
            selected_index: 0,
            query: String::new(),
            load_task: None,
        };
        let picker = cx.new(|cx| {
            Picker::uniform_list(delegate, window, cx)
                .initial_width(rems_from_px(POPUP_WIDTH_PX))
                .reopenable(false, cx)
                .show_scrollbar(true)
        });
        cx.defer_in(window, {
            let picker = picker.clone();
            move |_, window, cx| {
                picker.update(cx, |picker, cx| {
                    picker.delegate.reload_configurations(window, cx);
                });
            }
        });
        Self { picker }
    }
}

#[derive(Clone, Debug)]
enum Entry {
    Header(&'static str),
    Configuration {
        configuration: ListedRunConfiguration,
        positions: Vec<usize>,
    },
    Recent {
        command: String,
        positions: Vec<usize>,
    },
    RunCommand {
        command: String,
    },
}

struct RunAnythingDelegate {
    run_anything: WeakEntity<RunAnything>,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    previous_focus_handle: FocusHandle,
    configurations: Vec<ListedRunConfiguration>,
    history: Vec<String>,
    entries: Vec<Entry>,
    selected_index: usize,
    query: String,
    load_task: Option<Task<()>>,
}

impl RunAnythingDelegate {
    fn reload_configurations(&mut self, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let project = self.project.clone();
        let load = list_run_configurations(&workspace, &project, window, cx);
        self.load_task = Some(cx.spawn_in(window, async move |picker, cx| {
            let configurations = load.await;
            picker
                .update_in(cx, |picker, window, cx| {
                    picker.delegate.configurations = configurations;
                    picker.delegate.rebuild_entries();
                    picker.refresh(window, cx);
                    cx.notify();
                })
                .log_err();
        }));
    }

    fn rebuild_entries(&mut self) {
        self.entries = build_entries(&self.query, &self.history, &self.configurations);
        self.selected_index = first_selectable_index(&self.entries).unwrap_or(0);
    }

    fn selected_entry(&self) -> Option<&Entry> {
        self.entries.get(self.selected_index)
    }

    fn selected_is_debuggable(&self) -> bool {
        matches!(
            self.selected_entry(),
            Some(Entry::Configuration { configuration, .. }) if configuration.debuggable
        )
    }

    fn run_command(
        &mut self,
        command: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        let command = command.trim().to_string();
        if command.is_empty() {
            return;
        }
        self.history = push_history(&self.project, &command, cx);
        spawn_one_off_command(&self.workspace, &self.project, command, window, cx);
        self.dismiss(cx);
    }

    fn run_configuration(
        &mut self,
        label: SharedString,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        let workspace = self.workspace.clone();
        workspace
            .update(cx, |_, cx| {
                tasks_ui::spawn_tasks_filtered(
                    move |(_, task)| task.label.as_str() == label.as_ref(),
                    None,
                    window,
                    cx,
                )
                .detach_and_log_err(cx);
            })
            .log_err();
        self.dismiss(cx);
    }

    fn debug_configuration(
        &mut self,
        configuration: ListedRunConfiguration,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        if !configuration.debuggable {
            return;
        }
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        debug_labeled_configuration(
            workspace,
            self.project.clone(),
            configuration.label,
            window,
            cx,
        );
        self.dismiss(cx);
    }

    fn dismiss(&self, cx: &mut Context<Picker<Self>>) {
        self.run_anything
            .update(cx, |_, cx| cx.emit(DismissEvent))
            .ok();
    }
}

impl PickerDelegate for RunAnythingDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "run anything"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        "Run a command or configuration".into()
    }

    fn match_count(&self) -> usize {
        self.entries.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        ix: usize,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = ix;
        cx.notify();
    }

    fn can_select(&self, ix: usize, _window: &mut Window, _cx: &mut Context<Picker<Self>>) -> bool {
        self.entries
            .get(ix)
            .is_some_and(|entry| !matches!(entry, Entry::Header(_)))
    }

    fn update_matches(
        &mut self,
        query: String,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        self.query = query;
        self.rebuild_entries();
        cx.notify();
        Task::ready(())
    }

    fn confirm(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(entry) = self.selected_entry().cloned() else {
            let query = self.query.trim().to_string();
            if looks_like_command(&query) {
                self.run_command(query, window, cx);
            }
            return;
        };
        match entry {
            Entry::Header(_) => {}
            Entry::Configuration { configuration, .. } => {
                if secondary {
                    self.debug_configuration(configuration, window, cx);
                } else {
                    self.run_configuration(configuration.label, window, cx);
                }
            }
            Entry::Recent { command, .. } | Entry::RunCommand { command } => {
                if secondary {
                    return;
                }
                self.run_command(command, window, cx);
            }
        }
    }

    fn confirm_input(
        &mut self,
        secondary: bool,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        if secondary {
            return;
        }
        let query = self.query.trim().to_string();
        if looks_like_command(&query) {
            self.run_command(query, window, cx);
        }
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.run_anything
            .update(cx, |_, cx| cx.emit(DismissEvent))
            .ok();
    }

    fn render_editor(
        &self,
        editor: &Arc<dyn ErasedEditor>,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<gpui::Div> {
        Some(
            v_flex()
                .child(
                    h_flex()
                        .h_8()
                        .px_2p5()
                        .child(Label::new("Run Anything").size(LabelSize::Small)),
                )
                .child(Divider::horizontal())
                .child(
                    h_flex()
                        .h_9()
                        .px_2p5()
                        .gap_2()
                        .flex_none()
                        .overflow_hidden()
                        .child(
                            Icon::new(IconName::PlayOutlined)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                        .child(div().flex_1().child(editor.render(window, cx))),
                )
                .child(Divider::horizontal()),
        )
    }

    fn render_footer(
        &self,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<gpui::AnyElement> {
        Some(
            h_flex()
                .w_full()
                .h_8()
                .px_2p5()
                .gap_2()
                .justify_between()
                .border_t_1()
                .border_color(cx.theme().colors().border_variant)
                .child(
                    Label::new("Press ⇧↵ to debug")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    h_flex()
                        .flex_none()
                        .gap_1()
                        .when(self.selected_is_debuggable(), |this| {
                            this.child(KeyBinding::for_action_in(
                                &DebugSelected,
                                &self.previous_focus_handle,
                                cx,
                            ))
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        match self.entries.get(ix)? {
            Entry::Header(title) => Some(
                ListItem::new(ix)
                    .inset(true)
                    .spacing(ListItemSpacing::Sparse)
                    .disabled(true)
                    .child(
                        Label::new(*title)
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            ),
            Entry::Configuration {
                configuration,
                positions,
            } => Some(
                ListItem::new(ix)
                    .inset(true)
                    .toggle_state(selected)
                    .start_slot(
                        config_type_icon(configuration.config_type, IconSize::Small)
                            .into_any_element(),
                    )
                    .child(
                        HighlightedLabel::new(
                            configuration.display_label.clone(),
                            positions.clone(),
                        )
                        .boxed_highlights()
                        .truncate(),
                    ),
            ),
            Entry::Recent { command, positions } => Some(
                ListItem::new(ix)
                    .inset(true)
                    .toggle_state(selected)
                    .start_slot(
                        Icon::new(IconName::RotateCcw)
                            .size(IconSize::Small)
                            .color(Color::Muted)
                            .into_any_element(),
                    )
                    .child(
                        HighlightedLabel::new(command.clone(), positions.clone())
                            .boxed_highlights()
                            .truncate(),
                    ),
            ),
            Entry::RunCommand { command } => Some(
                ListItem::new(ix)
                    .inset(true)
                    .toggle_state(selected)
                    .start_slot(
                        Icon::new(IconName::PlayOutlined)
                            .size(IconSize::Small)
                            .color(Color::Muted)
                            .into_any_element(),
                    )
                    .child(Label::new(format!("Run '{command}'")).truncate()),
            ),
        }
    }
}

fn first_selectable_index(entries: &[Entry]) -> Option<usize> {
    entries
        .iter()
        .position(|entry| !matches!(entry, Entry::Header(_)))
}

fn matches_query(text: &str, query: &str) -> Option<Vec<usize>> {
    let query = query.trim();
    if query.is_empty() {
        return Some(Vec::new());
    }
    let haystack = text.to_lowercase();
    let needle = query.to_lowercase();
    if let Some(start) = haystack.find(&needle) {
        return Some((start..start + needle.len()).collect());
    }
    let mut positions = Vec::new();
    for word in needle.split_whitespace() {
        let start = haystack.find(word)?;
        positions.extend(start..start + word.len());
    }
    positions.sort_unstable();
    positions.dedup();
    Some(positions)
}

pub fn looks_like_command(text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() {
        return false;
    }
    if text.starts_with("./") || text.starts_with("../") || text.contains('/') {
        return true;
    }
    let mut parts = text.split_whitespace();
    let Some(first) = parts.next() else {
        return false;
    };
    if COMMAND_STARTERS
        .iter()
        .any(|starter| first.eq_ignore_ascii_case(starter))
    {
        return true;
    }
    parts.next().is_some()
        && first.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || character == '_'
                || character == '-'
        })
}

fn build_entries(
    query: &str,
    history: &[String],
    configurations: &[ListedRunConfiguration],
) -> Vec<Entry> {
    let mut entries = Vec::new();
    let recent = history
        .iter()
        .filter_map(|command| {
            matches_query(command, query).map(|positions| Entry::Recent {
                command: command.clone(),
                positions,
            })
        })
        .collect::<Vec<_>>();
    if !recent.is_empty() {
        entries.push(Entry::Header("Recent"));
        entries.extend(recent);
    }

    let configuration_entries = configurations
        .iter()
        .filter_map(|configuration| {
            matches_query(&configuration.display_label, query)
                .or_else(|| matches_query(&configuration.label, query))
                .map(|positions| Entry::Configuration {
                    configuration: configuration.clone(),
                    positions,
                })
        })
        .collect::<Vec<_>>();
    if !configuration_entries.is_empty() {
        entries.push(Entry::Header("Run Configurations"));
        entries.extend(configuration_entries);
    }

    let trimmed = query.trim();
    if looks_like_command(trimmed)
        && !history.iter().any(|command| command == trimmed)
        && !configurations.iter().any(|configuration| {
            configuration.label.as_ref() == trimmed
                || configuration.display_label.as_ref() == trimmed
        })
    {
        entries.push(Entry::Header("Command"));
        entries.push(Entry::RunCommand {
            command: trimmed.to_string(),
        });
    }
    entries
}

fn history_key(project: &Project, cx: &App) -> Option<String> {
    let worktree = project.visible_worktrees(cx).find(|worktree| {
        worktree
            .read(cx)
            .root_entry()
            .is_some_and(|entry| entry.is_dir())
    })?;
    Some(format!(
        "{HISTORY_KEY_PREFIX}{}",
        worktree.read(cx).abs_path().display()
    ))
}

fn load_history(project: &Entity<Project>, cx: &App) -> Vec<String> {
    let Some(key) = history_key(project.read(cx), cx) else {
        return Vec::new();
    };
    db::kvp::KeyValueStore::global(cx)
        .read_kvp(&key)
        .log_err()
        .flatten()
        .and_then(|value| serde_json::from_str::<History>(&value).ok())
        .map(|history| history.commands)
        .unwrap_or_default()
        .into_iter()
        .filter(|command| !command.trim().is_empty())
        .take(MAX_HISTORY)
        .collect()
}

fn push_history(project: &Entity<Project>, command: &str, cx: &mut App) -> Vec<String> {
    let Some(key) = history_key(project.read(cx), cx) else {
        return Vec::new();
    };
    let mut commands = load_history(project, cx);
    commands.retain(|existing| existing != command);
    commands.insert(0, command.to_string());
    commands.truncate(MAX_HISTORY);
    if let Ok(value) = serde_json::to_string(&History {
        commands: commands.clone(),
    }) {
        let store = db::kvp::KeyValueStore::global(cx);
        cx.spawn(async move |_| store.write_kvp(key, value).await)
            .detach_and_log_err(cx);
    }
    commands
}

#[derive(Default, Serialize, Deserialize)]
struct History {
    commands: Vec<String>,
}

fn spawn_one_off_command(
    workspace: &WeakEntity<Workspace>,
    project: &Entity<Project>,
    command: String,
    window: &mut Window,
    cx: &mut App,
) {
    let cwd = project.read(cx).visible_worktrees(cx).find_map(|worktree| {
        worktree
            .read(cx)
            .root_entry()
            .is_some_and(|entry| entry.is_dir())
            .then(|| worktree.read(cx).abs_path().to_path_buf())
    });
    let template = TaskTemplate {
        label: command.clone(),
        command,
        cwd: cwd.as_ref().map(|path| path.display().to_string()),
        allow_concurrent_runs: true,
        ..TaskTemplate::default()
    };
    let task_context = TaskContext {
        cwd,
        task_variables: TaskVariables::default(),
        project_env: HashMap::default(),
    };
    workspace
        .update(cx, |workspace, cx| {
            workspace.schedule_task(
                TaskSourceKind::UserInput,
                &template,
                &task_context,
                true,
                window,
                cx,
            );
        })
        .log_err();
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use workspace::{AppState, MultiWorkspace};

    #[test]
    fn looks_like_command_detects_common_invocations() {
        assert!(looks_like_command("go test ./..."));
        assert!(looks_like_command("cargo build"));
        assert!(looks_like_command("npm run dev"));
        assert!(looks_like_command("make"));
        assert!(looks_like_command("./scripts/run.sh"));
        assert!(looks_like_command("echo hello"));
        assert!(!looks_like_command(""));
        assert!(!looks_like_command("My Configuration"));
    }

    #[test]
    fn build_entries_includes_recent_configurations_and_run_command() {
        let configurations = vec![ListedRunConfiguration {
            label: "cargo test".into(),
            display_label: "cargo test".into(),
            config_type: run_configurations::RunConfigurationType::Cargo,
            debuggable: true,
        }];
        let entries = build_entries("cargo", &["cargo build".into()], &configurations);
        assert!(matches!(entries.first(), Some(Entry::Header("Recent"))));
        assert!(entries.iter().any(|entry| matches!(
            entry,
            Entry::Recent { command, .. } if command == "cargo build"
        )));
        assert!(entries.iter().any(|entry| matches!(
            entry,
            Entry::Configuration { configuration, .. } if configuration.label.as_ref() == "cargo test"
        )));
        assert!(entries.iter().any(|entry| matches!(
            entry,
            Entry::RunCommand { command } if command == "cargo"
        )));
    }

    #[test]
    fn history_keeps_the_last_twenty_unique_commands() {
        let mut history = History::default();
        for index in 0..25 {
            let command = format!("cmd {index}");
            history.commands.retain(|existing| existing != &command);
            history.commands.insert(0, command);
            history.commands.truncate(MAX_HISTORY);
        }
        assert_eq!(history.commands.len(), MAX_HISTORY);
        assert_eq!(history.commands.first().map(String::as_str), Some("cmd 24"));
        assert_eq!(history.commands.last().map(String::as_str), Some("cmd 5"));
    }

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
    async fn toggle_opens_and_closes_the_popup(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        app_state
            .fs
            .as_fake()
            .insert_tree("/root", serde_json::json!({ "main.rs": "" }))
            .await;
        let project = Project::test(app_state.fs.clone(), ["/root".as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        cx.dispatch_action(Toggle);
        workspace.read_with(cx, |workspace, cx| {
            assert!(workspace.active_modal::<RunAnything>(cx).is_some());
        });
        cx.dispatch_action(Toggle);
        workspace.read_with(cx, |workspace, cx| {
            assert!(workspace.active_modal::<RunAnything>(cx).is_none());
        });
    }
}
