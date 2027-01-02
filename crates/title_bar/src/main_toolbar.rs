use std::{sync::Arc, time::Duration};

use gpui::{
    AnyElement, App, Context, Entity, Focusable, FontWeight, IntoElement, ParentElement, Rems,
    SharedString, Styled, StyledImage as _, Task, TaskExt, Window, canvas, img, linear_color_stop,
    linear_gradient,
};
use platform_title_bar::TitleBarSettings;
use project::{Project, TaskSourceKind};
use run_configurations::{
    ChooserAction, ChooserEntry, ChooserState, DetectedConfiguration, RunConfigChooser,
    RunConfigurationKind, RunConfigurationType, config_icon,
};
use settings::Settings as _;
use task::SharedTaskContext;
use terminal_view::terminal_panel::TerminalPanel;
use theme::ActiveTheme;
use ui::{
    ButtonLike, ContextMenu, ContextMenuEntry, DocumentationSide, PopoverMenu, TintColor, Tooltip,
    prelude::*,
};
use util::ResultExt;

use crate::TitleBar;
use workspace::{
    Workspace,
    tasks::{RunExecutor, run_executor_unavailable, run_executors_for},
    welcome::ProjectGlow,
};

const MAX_RUN_CONFIGURATION_LABEL_LENGTH: usize = 32;
const MAX_RECENT_RUN_CONFIGURATIONS: usize = 5;
const TOOLBAR_BUTTON_SIZE: Rems = spec_rems(30.);
const TOOLBAR_BUTTON_RADIUS: f32 = 6.;
const TOOLBAR_ICON_SIZE: Rems = spec_rems(20.);
const TOOLBAR_WIDGET_MAX_WIDTH: Rems = spec_rems(260.);
const TASK_POLL_INTERVAL: Duration = Duration::from_millis(400);
const TASK_POLL_MINIMUM_TICKS: usize = 6;
const RUN_CONFIG_SELECTION_KEY_PREFIX: &str = "run_configuration_selection:";
const RUN_CONFIG_PINNED_KEY_PREFIX: &str = "run_configuration_pinned:";
const RUN_CONFIG_RECENT_KEY_PREFIX: &str = "run_configuration_recent:";

pub(crate) fn toolbar_chevron() -> Icon {
    Icon::new(IconName::ChevronDown)
        .size(IconSize::Medium)
        .color(Color::Placeholder)
}

/// Run and Debug are drawn in the colors of their files, which an icon name cannot carry.
fn launch_button(
    id: &'static str,
    drawing: &'static str,
    enabled: bool,
    cx: &gpui::App,
) -> gpui::Stateful<gpui::Div> {
    let suffix = if cx.theme().appearance().is_light() {
        ""
    } else {
        "_dark"
    };
    let hover = cx.theme().colors().ghost_element_hover;
    h_flex()
        .id(id)
        .debug_selector(move || id.into())
        .flex_none()
        .justify_center()
        .size(TOOLBAR_BUTTON_SIZE)
        .rounded(px(TOOLBAR_BUTTON_RADIUS))
        .role(gpui::Role::Button)
        .when(enabled, |this| {
            this.cursor_pointer().hover(move |style| style.bg(hover))
        })
        .child(
            img(format!("icons/toolbar/{drawing}{suffix}.svg"))
                .size(TOOLBAR_ICON_SIZE)
                .when(!enabled, |this| this.grayscale(true).opacity(0.4)),
        )
}

fn render_project_avatar(
    name: &str,
    glow: Option<ProjectGlow>,
    cx: &gpui::App,
) -> impl IntoElement {
    let (start, end) = workspace::welcome::project_colors(name);
    h_flex()
        .relative()
        .flex_none()
        .justify_center()
        .size(spec_rems(20.))
        .rounded(px(4.))
        .bg(linear_gradient(
            135.,
            linear_color_stop(start, 0.0),
            linear_color_stop(end, 1.0),
        ))
        .font_buffer(cx)
        .text_size(spec_rems(13.))
        .text_color(gpui::white())
        .child(workspace::welcome::project_initials(name))
        .when_some(glow, |this, glow| {
            this.child(
                canvas(
                    move |bounds, _, _| glow.set(Some((bounds.center().x, start))),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
        })
}

impl TitleBar {
    pub(crate) fn project_trigger(
        &self,
        display_name: &str,
        is_project_selected: bool,
        cx: &mut Context<Self>,
    ) -> ButtonLike {
        let show_badge = TitleBarSettings::get_global(cx).main_toolbar && is_project_selected;
        let show_chevron = self.worktree_count(cx) > 1 || show_badge;
        let label_color = if is_project_selected {
            Color::Strong
        } else {
            Color::Muted
        };

        let glow = self
            .workspace
            .upgrade()
            .map(|workspace| workspace.read(cx).project_glow());

        ButtonLike::new("project_name_trigger")
            .tab_index(0isize)
            .selected_style(ButtonStyle::Tinted(TintColor::Accent))
            .when(show_badge, |this| this.height(TOOLBAR_BUTTON_SIZE.into()))
            .child(
                h_flex()
                    .pl(spec_rems(6.))
                    .pr(spec_rems(2.))
                    .gap(spec_rems(6.))
                    .when(show_badge, |this| {
                        this.child(render_project_avatar(display_name, glow, cx))
                    })
                    .child(
                        h_flex()
                            .gap(spec_rems(2.))
                            .child(Label::new(display_name.to_string()).color(label_color))
                            .when(show_chevron, |this| this.child(toolbar_chevron())),
                    ),
            )
    }

    fn run_configuration_key(&self, prefix: &str, cx: &gpui::App) -> Option<String> {
        let worktree = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .find(|worktree| worktree.read(cx).root_entry().is_some_and(|e| e.is_dir()))?;
        let root_path = worktree.read(cx).abs_path();
        Some(format!("{prefix}{}", root_path.display()))
    }

    fn load_saved_run_configuration(&self, cx: &gpui::App) -> Option<SharedString> {
        let key = self.run_configuration_key(RUN_CONFIG_SELECTION_KEY_PREFIX, cx)?;
        db::kvp::KeyValueStore::global(cx)
            .read_kvp(&key)
            .log_err()
            .flatten()
            .filter(|value| !value.is_empty())
            .map(SharedString::from)
    }

    fn load_saved_label_list(&self, prefix: &str, cx: &gpui::App) -> Vec<SharedString> {
        let Some(key) = self.run_configuration_key(prefix, cx) else {
            return Vec::new();
        };
        db::kvp::KeyValueStore::global(cx)
            .read_kvp(&key)
            .log_err()
            .flatten()
            .map(|raw| {
                raw.lines()
                    .filter(|line| !line.is_empty())
                    .map(|line| SharedString::from(line.to_string()))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn persist_run_configuration(&self, label: &SharedString, cx: &mut gpui::App) {
        let Some(key) = self.run_configuration_key(RUN_CONFIG_SELECTION_KEY_PREFIX, cx) else {
            return;
        };
        let value = label.to_string();
        let kvp = db::kvp::KeyValueStore::global(cx);
        cx.spawn(async move |_| kvp.write_kvp(key, value).await)
            .detach_and_log_err(cx);
    }

    fn persist_label_list(&self, prefix: &str, labels: &[SharedString], cx: &mut gpui::App) {
        let Some(key) = self.run_configuration_key(prefix, cx) else {
            return;
        };
        let value = labels
            .iter()
            .map(|label| label.replace('\n', " "))
            .collect::<Vec<_>>()
            .join("\n");
        let kvp = db::kvp::KeyValueStore::global(cx);
        cx.spawn(async move |_| kvp.write_kvp(key, value).await)
            .detach_and_log_err(cx);
    }

    fn record_recent_configuration(&mut self, label: &SharedString, cx: &mut gpui::App) {
        self.recent_run_configurations.retain(|item| item != label);
        self.recent_run_configurations.insert(0, label.clone());
        self.recent_run_configurations
            .truncate(MAX_RECENT_RUN_CONFIGURATIONS);
        self.persist_label_list(
            RUN_CONFIG_RECENT_KEY_PREFIX,
            &self.recent_run_configurations,
            cx,
        );
    }

    fn toggle_pinned_configuration(&mut self, label: &SharedString, cx: &mut gpui::App) {
        if let Some(pos) = self
            .pinned_run_configurations
            .iter()
            .position(|item| item == label)
        {
            self.pinned_run_configurations.remove(pos);
        } else {
            self.pinned_run_configurations.push(label.clone());
        }
        self.persist_label_list(
            RUN_CONFIG_PINNED_KEY_PREFIX,
            &self.pinned_run_configurations,
            cx,
        );
    }

    fn select_run_configuration(&mut self, label: SharedString, cx: &mut Context<Self>) {
        self.current_run_configuration = Some(label.clone());
        run_configurations::set_selected_configuration(&self.project, Some(label.clone()), cx);
        self.persist_run_configuration(&label, cx);
        cx.notify();
    }

    pub(crate) fn refresh_run_configurations(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !TitleBarSettings::get_global(cx).main_toolbar {
            return;
        }
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let Some(inventory) = self
            .project
            .read(cx)
            .task_store()
            .read(cx)
            .task_inventory()
            .cloned()
        else {
            return;
        };
        let task_contexts = workspace.update(cx, |workspace, cx| {
            tasks_ui::task_contexts(workspace, window, cx)
        });

        self.run_configuration_refresh = cx.spawn_in(window, async move |this, cx| {
            let task_contexts = Arc::new(task_contexts.await);
            let worktree_id = task_contexts.worktree();
            let resolved = this.update(cx, |_, cx| {
                inventory.update(cx, |inventory, cx| {
                    let debug_scenarios = inventory.file_based_debug_scenarios(worktree_id);
                    let tasks = inventory.used_and_current_resolved_tasks(task_contexts, cx);
                    (tasks, debug_scenarios)
                })
            })?;
            let (used, current) = resolved.0.await;
            let debug_scenarios = resolved.1;

            this.update(cx, |this, cx| {
                let mut labels: Vec<SharedString> = Vec::new();
                let mut display_labels = collections::HashMap::default();
                let mut config_types = collections::HashMap::default();
                let mut commands = collections::HashMap::default();
                let mut debuggable = collections::HashMap::default();
                let mut executors = collections::HashMap::default();
                let is_file_based = |source: &TaskSourceKind| {
                    matches!(
                        source,
                        TaskSourceKind::Worktree { .. } | TaskSourceKind::AbsPath { .. }
                    )
                };
                // Saving a detected target keeps its shown name, so the file's entry replaces it.
                let saved_labels = used
                    .iter()
                    .chain(current.iter())
                    .filter(|(source, _)| is_file_based(source))
                    .map(|(_, task)| task.original_task().label.as_str())
                    .collect::<collections::HashSet<_>>();
                let mut detected = Vec::new();
                for (source, task) in used.iter().chain(current.iter()) {
                    let template = task.original_task();
                    let label = SharedString::from(template.label.clone());
                    if !is_file_based(source) && saved_labels.contains(task.display_label()) {
                        continue;
                    }
                    if !labels.contains(&label) {
                        if !is_file_based(source) {
                            detected.push(DetectedConfiguration {
                                template: template.clone(),
                                display_label: task.display_label().to_string(),
                            });
                        }
                        let kind = RunConfigurationKind::from_template(template);
                        display_labels.insert(
                            label.clone(),
                            SharedString::from(task.display_label().to_string()),
                        );
                        config_types.insert(label.clone(), kind.config_type());
                        commands
                            .insert(label.clone(), SharedString::from(template.command.clone()));
                        debuggable.insert(label.clone(), debug_adapter_for_task(&kind).is_some());
                        executors.insert(label.clone(), run_executors_for(&task.resolved, cx));
                        labels.push(label);
                    }
                }
                for (_, scenario) in debug_scenarios {
                    let label = scenario.label;
                    if !labels.contains(&label) {
                        display_labels.insert(label.clone(), label.clone());
                        config_types.insert(label.clone(), RunConfigurationType::Debug);
                        debuggable.insert(label.clone(), true);
                        labels.push(label);
                    }
                }
                if this.pinned_run_configurations.is_empty() {
                    this.pinned_run_configurations =
                        this.load_saved_label_list(RUN_CONFIG_PINNED_KEY_PREFIX, cx);
                }
                if this.recent_run_configurations.is_empty() {
                    this.recent_run_configurations =
                        this.load_saved_label_list(RUN_CONFIG_RECENT_KEY_PREFIX, cx);
                }
                let current_is_valid = this
                    .current_run_configuration
                    .as_ref()
                    .is_some_and(|label| labels.contains(label));
                if !current_is_valid {
                    let saved = this.load_saved_run_configuration(cx);
                    this.current_run_configuration = saved
                        .filter(|label| labels.contains(label))
                        .or_else(|| labels.first().cloned());
                }
                let build_task = used
                    .iter()
                    .chain(current.iter())
                    .map(|(_, task)| task.original_task())
                    .find(|template| template.tags.iter().any(|tag| tag == "build"))
                    .or_else(|| {
                        used.iter()
                            .chain(current.iter())
                            .map(|(_, task)| task.original_task())
                            .find(|template| template.label.to_lowercase().contains("build"))
                    });
                this.build_task_label = build_task.map(|template| template.label.clone().into());
                run_configurations::set_detected_configurations(&this.project, detected, cx);
                run_configurations::set_selected_configuration(
                    &this.project,
                    this.current_run_configuration.clone(),
                    cx,
                );
                this.run_configurations = labels;
                this.run_configuration_display_labels = display_labels;
                this.run_configuration_types = config_types;
                this.run_configuration_commands = commands;
                this.run_configuration_debuggable = debuggable;
                this.run_configuration_executors = executors;
                cx.notify();
            })
        });
    }

    fn running_task_labels(&self, cx: &gpui::App) -> Vec<SharedString> {
        let Some(panel) = self
            .workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).panel::<TerminalPanel>(cx))
        else {
            return Vec::new();
        };
        panel
            .read(cx)
            .running_task_terminals(cx)
            .into_iter()
            .filter_map(|terminal| {
                terminal
                    .read(cx)
                    .task()
                    .map(|task| SharedString::from(task.spawned_task.full_label.clone()))
            })
            .collect()
    }

    pub(crate) fn has_running_task(&self, cx: &gpui::App) -> bool {
        !self.running_task_labels(cx).is_empty()
    }

    fn is_configuration_running(
        &self,
        label: &SharedString,
        running_labels: &[SharedString],
    ) -> bool {
        let display_label = self.run_configuration_display_labels.get(label);
        running_labels.iter().any(|running| {
            running == label || display_label.is_some_and(|display| running == display)
        })
    }

    fn run_configuration_by_label(
        &mut self,
        label: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        self.record_recent_configuration(&label, cx);
        run_labeled_configuration(workspace, label, window, cx);
        self.poll_running_state(window, cx);
    }

    pub(crate) fn run_current_configuration(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(label) = self.current_run_configuration.clone() else {
            return;
        };
        self.run_configuration_by_label(label, window, cx);
    }

    fn build_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let Some(label) = self.build_task_label.clone() else {
            let action = zed_actions::Spawn::ViaModal {
                reveal_target: None,
            };
            self.dispatch_from_workspace(Box::new(action), window, cx);
            return;
        };

        workspace.update(cx, |_, cx| {
            tasks_ui::spawn_tasks_filtered(
                move |(_, task)| task.label.as_str() == label.as_ref(),
                None,
                window,
                cx,
            )
            .detach_and_log_err(cx);
        });
        self.poll_running_state(window, cx);
    }

    fn active_file_icon(&self, cx: &gpui::App) -> Option<SharedString> {
        let workspace = self.workspace.upgrade()?;
        let project_path = workspace.read(cx).active_item(cx)?.project_path(cx)?;
        file_icons::FileIcons::get_icon(project_path.path.as_std_path(), cx)
    }

    fn open_edit_configurations_dialog(
        &self,
        selected: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title_bar = cx.weak_entity();
        let launch_title_bar = cx.weak_entity();
        self.workspace
            .update(cx, |workspace, cx| {
                run_configurations::open_edit_configurations(workspace, selected, window, cx);
                if let Some(dialog) =
                    workspace.active_modal::<run_configurations::EditConfigurationsDialog>(cx)
                {
                    dialog.update(cx, |dialog, _| {
                        dialog.set_on_saved_selection(move |chosen, cx| {
                            if let Some(chosen) = chosen {
                                title_bar
                                    .update(cx, |tb, cx| tb.select_run_configuration(chosen, cx))
                                    .log_err();
                            }
                        });
                        dialog.set_on_launch(move |label, debug, window, cx| {
                            launch_title_bar
                                .update(cx, |tb, cx| {
                                    tb.select_run_configuration(label.clone(), cx);
                                    if debug {
                                        tb.debug_configuration_by_label(label, window, cx);
                                    } else {
                                        tb.run_configuration_by_label(label, window, cx);
                                    }
                                })
                                .log_err();
                        });
                    });
                }
            })
            .log_err();
    }

    fn render_more_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let title_bar = cx.weak_entity();
        let current = self.current_run_configuration.clone();
        let current_display = current.as_ref().map(|label| {
            self.run_configuration_display_labels
                .get(label)
                .unwrap_or(label)
                .clone()
        });
        let current_debuggable = current.as_ref().is_some_and(|label| {
            self.run_configuration_debuggable
                .get(label)
                .copied()
                .unwrap_or(false)
        });
        let has_running_task = self.has_running_task(cx);
        let hover_bg = cx.theme().colors().ghost_element_hover;
        let executors = current
            .as_ref()
            .and_then(|label| self.run_configuration_executors.get(label))
            .cloned()
            .unwrap_or_default();
        let executors_unavailable = run_executor_unavailable(self.project.read(cx), cx);

        PopoverMenu::new("main-toolbar-more-menu")
            .menu(move |window, cx| {
                let title_bar = title_bar.clone();
                let current = current.clone();
                let current_display = current_display.clone();
                let executors = executors.clone();
                let executors_unavailable = executors_unavailable.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    if let (Some(label), Some(display)) = (current.clone(), current_display.clone())
                    {
                        let run_tb = title_bar.clone();
                        let run_label = label.clone();
                        menu = menu.entry(format!("Run '{display}'"), None, move |window, cx| {
                            run_tb
                                .update(cx, |tb, cx| {
                                    tb.run_configuration_by_label(run_label.clone(), window, cx)
                                })
                                .log_err();
                        });
                        if current_debuggable {
                            let debug_tb = title_bar.clone();
                            let debug_label = label.clone();
                            menu = menu.entry(
                                format!("Debug '{display}'"),
                                None,
                                move |window, cx| {
                                    debug_tb
                                        .update(cx, |tb, cx| {
                                            tb.debug_configuration_by_label(
                                                debug_label.clone(),
                                                window,
                                                cx,
                                            )
                                        })
                                        .log_err();
                                },
                            );
                        }
                        for executor in executors {
                            let title_bar = title_bar.clone();
                            let label = label.clone();
                            let mut entry = ContextMenuEntry::new((executor.label)(&display))
                                .handler(move |window, cx| {
                                    title_bar
                                        .update(cx, |title_bar, cx| {
                                            title_bar.run_configuration_with_executor(
                                                label.clone(),
                                                executor,
                                                window,
                                                cx,
                                            )
                                        })
                                        .log_err();
                                });
                            if let Some(reason) = executors_unavailable.clone() {
                                entry = entry
                                    .disabled(true)
                                    .documentation_aside(DocumentationSide::Left, move |_| {
                                        Label::new(reason.clone()).into_any_element()
                                    });
                            }
                            menu = menu.item(entry);
                        }
                        menu = menu.separator();
                    }
                    let edit_tb = title_bar.clone();
                    let edit_selected = current.clone();
                    menu = menu.entry("Edit Configurations…", None, move |window, cx| {
                        edit_tb
                            .update(cx, |tb, cx| {
                                tb.open_edit_configurations_dialog(
                                    edit_selected.clone(),
                                    window,
                                    cx,
                                )
                            })
                            .log_err();
                    });
                    if has_running_task {
                        let stop_tb = title_bar;
                        menu = menu.entry("Stop All", None, move |window, cx| {
                            stop_tb
                                .update(cx, |title_bar, cx| {
                                    title_bar.stop_running_tasks(window, cx)
                                })
                                .log_err();
                        });
                    }
                    menu
                }))
            })
            .trigger_with_tooltip(
                IconButton::new("main-toolbar-more", IconName::EllipsisVertical)
                    .icon_size(IconSize::Custom(TOOLBAR_ICON_SIZE))
                    .size(ButtonSize::Large)
                    .width(TOOLBAR_BUTTON_SIZE)
                    .hover_background(hover_bg)
                    .aria_label("More Actions"),
                Tooltip::text("More Actions"),
            )
            .anchor(gpui::Anchor::TopRight)
    }

    fn poll_running_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.running_state_poll = cx.spawn_in(window, async move |this, cx| {
            let mut tick = 0;
            loop {
                cx.background_executor().timer(TASK_POLL_INTERVAL).await;
                let running = this.update(cx, |this, cx| {
                    let running = this.has_running_task(cx);
                    cx.notify();
                    running
                })?;
                tick += 1;
                if !running && tick >= TASK_POLL_MINIMUM_TICKS {
                    return anyhow::Ok(());
                }
            }
        });
    }

    fn debug_configuration_by_label(
        &mut self,
        label: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        self.record_recent_configuration(&label, cx);
        debug_labeled_configuration(workspace, self.project.clone(), label, window, cx);
    }

    fn run_configuration_with_executor(
        &mut self,
        label: SharedString,
        executor: RunExecutor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        self.record_recent_configuration(&label, cx);
        run_labeled_configuration_with_executor(
            &workspace,
            &self.project,
            label,
            executor,
            window,
            cx,
        );
    }

    pub(crate) fn debug_current_configuration(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(label) = self.current_run_configuration.clone() else {
            return;
        };
        self.debug_configuration_by_label(label, window, cx);
    }

    fn stop_task_by_label(
        &mut self,
        label: &SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let display_label = self.run_configuration_display_labels.get(label).cloned();
        stop_labeled_configuration(&workspace, label.as_ref(), display_label.as_deref(), cx);
        self.poll_running_state(window, cx);
    }

    fn stop_running_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self
            .workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).panel::<TerminalPanel>(cx))
        else {
            return;
        };
        panel.update(cx, |panel, cx| panel.stop_running_tasks(cx));
        self.poll_running_state(window, cx);
    }

    fn dispatch_from_workspace(
        &self,
        action: Box<dyn gpui::Action>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        match self.workspace.upgrade() {
            Some(workspace) => {
                let focus_handle = workspace.read(cx).focus_handle(cx);
                window.focus(&focus_handle, cx);
                window.dispatch_action(action, cx);
            }
            None => window.dispatch_action(action, cx),
        }
    }

    fn build_chooser_state(&self, running_labels: &[SharedString]) -> ChooserState {
        let entries = self
            .run_configurations
            .iter()
            .map(|label| ChooserEntry {
                label: label.clone(),
                display_label: self
                    .run_configuration_display_labels
                    .get(label)
                    .unwrap_or(label)
                    .clone(),
                config_type: self
                    .run_configuration_types
                    .get(label)
                    .copied()
                    .unwrap_or(RunConfigurationType::Generic),
                command: self.run_configuration_commands.get(label).cloned(),
                debuggable: self
                    .run_configuration_debuggable
                    .get(label)
                    .copied()
                    .unwrap_or(false),
                running: self.is_configuration_running(label, running_labels),
            })
            .collect();
        ChooserState {
            entries,
            selected: self.current_run_configuration.clone(),
            pinned: self.pinned_run_configurations.clone(),
            recent: self.recent_run_configurations.clone(),
        }
    }

    fn render_run_configuration_selector(
        &self,
        running_labels: &[SharedString],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let current = self.current_run_configuration.clone();
        let title_bar = cx.weak_entity();
        let file_icon = self.active_file_icon(cx);
        let current_config_type = current
            .as_ref()
            .and_then(|label| self.run_configuration_types.get(label).copied());
        let current_command = current
            .as_ref()
            .and_then(|label| self.run_configuration_commands.get(label))
            .map(|command| command.as_ref());
        let current_running = current
            .as_ref()
            .is_some_and(|label| self.is_configuration_running(label, running_labels));
        let success_color = cx.theme().status().success;
        let bg = cx.theme().colors().title_bar_background;

        let label: SharedString = match &current {
            Some(label) => {
                let display_label = self
                    .run_configuration_display_labels
                    .get(label)
                    .unwrap_or(label);
                util::truncate_and_trailoff(display_label, MAX_RUN_CONFIGURATION_LABEL_LENGTH)
                    .into()
            }
            None => "Add Configuration…".into(),
        };

        let trigger_icon = match (current_config_type, file_icon) {
            (Some(config_type), _) => config_icon(config_type, current_command, IconSize::Medium),
            (None, Some(path)) => Icon::from_path(path).size(IconSize::Medium),
            (None, None) => Icon::new(IconName::Terminal)
                .size(IconSize::Medium)
                .color(Color::Muted),
        };

        PopoverMenu::new("run-configuration-menu")
            .menu(move |window, cx| {
                let title_bar_for_state = title_bar.clone();
                let state = title_bar_for_state
                    .read_with(cx, |tb, cx| {
                        let running_labels = tb.running_task_labels(cx);
                        tb.build_chooser_state(&running_labels)
                    })
                    .ok()?;
                let title_bar_for_action = title_bar.clone();
                Some(cx.new(|cx| {
                    RunConfigChooser::new(state, window, cx, move |action, window, cx| {
                        title_bar_for_action
                            .update(cx, |tb, cx| match action {
                                ChooserAction::Select(selected) => {
                                    tb.select_run_configuration(selected, cx);
                                }
                                ChooserAction::Run(target) => {
                                    tb.select_run_configuration(target.clone(), cx);
                                    tb.run_configuration_by_label(target, window, cx);
                                }
                                ChooserAction::Debug(target) => {
                                    tb.select_run_configuration(target.clone(), cx);
                                    tb.debug_configuration_by_label(target, window, cx);
                                }
                                ChooserAction::Rerun(target) => {
                                    tb.select_run_configuration(target.clone(), cx);
                                    tb.run_configuration_by_label(target, window, cx);
                                }
                                ChooserAction::Stop(target) => {
                                    tb.stop_task_by_label(&target, window, cx);
                                }
                                ChooserAction::Edit(selected) => {
                                    tb.open_edit_configurations_dialog(selected, window, cx);
                                }
                                ChooserAction::TogglePin(target) => {
                                    tb.toggle_pinned_configuration(&target, cx);
                                }
                            })
                            .log_err();
                    })
                }))
            })
            .trigger_with_tooltip(
                ButtonLike::new("run_configuration_trigger")
                    .tab_index(0isize)
                    .height(TOOLBAR_BUTTON_SIZE.into())
                    .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                    .child(
                        h_flex()
                            .max_w(TOOLBAR_WIDGET_MAX_WIDTH)
                            .pl(spec_rems(6.))
                            .pr(spec_rems(2.))
                            .gap(spec_rems(6.))
                            .items_center()
                            .child(div().relative().flex_none().child(trigger_icon).when(
                                current_running,
                                |this| {
                                    this.child(
                                        div()
                                            .absolute()
                                            .top(px(-2.))
                                            .right(px(-2.))
                                            .size(px(7.))
                                            .rounded_full()
                                            .bg(success_color)
                                            .border_1()
                                            .border_color(bg),
                                    )
                                },
                            ))
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .gap(px(2.))
                                    .items_center()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .child(Label::new(label).color(Color::Strong)),
                                    )
                                    .child(toolbar_chevron().color(Color::Subtle)),
                            ),
                    ),
                Tooltip::text("Run/Debug Configurations"),
            )
            .anchor(gpui::Anchor::TopRight)
    }

    pub(crate) fn render_main_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let running_labels = self.running_task_labels(cx);
        let running_count = running_labels.len();
        let current = self.current_run_configuration.as_ref();
        let has_selection = current.is_some();
        let current_display = current.map(|label| {
            self.run_configuration_display_labels
                .get(label)
                .unwrap_or(label)
                .clone()
        });
        let current_debuggable = current.is_some_and(|label| {
            self.run_configuration_debuggable
                .get(label)
                .copied()
                .unwrap_or(false)
        });
        let current_running =
            current.is_some_and(|label| self.is_configuration_running(label, &running_labels));
        let build_tooltip = self
            .build_task_label
            .as_ref()
            .map(|label| format!("Build '{label}'"))
            .unwrap_or_else(|| "Build Project".to_string());
        let run_tooltip = current_display
            .as_ref()
            .map(|name| format!("Run '{name}'"))
            .unwrap_or_else(|| "Run".to_string());
        let rerun_tooltip = current_display
            .as_ref()
            .map(|name| format!("Rerun '{name}'"))
            .unwrap_or_else(|| "Rerun".to_string());
        let debug_tooltip = match current_display.as_ref() {
            Some(name) if current_debuggable => format!("Debug '{name}'"),
            Some(name) => format!("'{name}' cannot be debugged"),
            None => "Debug".to_string(),
        };
        let stop_tooltip = if running_count == 1 {
            format!("Stop '{}'", running_labels[0])
        } else if running_count > 1 {
            format!("Stop ({running_count} running)")
        } else {
            "Stop".to_string()
        };

        let success_color = cx.theme().status().success;
        let error_color = cx.theme().status().error;
        let hover_bg = cx.theme().colors().ghost_element_hover;
        let on_filled_color = cx.theme().colors().elevated_surface_background;

        h_flex()
            .id("main-toolbar")
            .debug_selector(|| "main-toolbar".into())
            .gap(spec_rems(10.))
            .items_center()
            .child(
                IconButton::new("main-toolbar-build", IconName::BuildProject)
                    .icon_size(IconSize::Custom(TOOLBAR_ICON_SIZE))
                    .size(ButtonSize::Large)
                    .width(TOOLBAR_BUTTON_SIZE)
                    .hover_background(hover_bg)
                    .aria_label(build_tooltip.clone())
                    .tooltip(Tooltip::text(build_tooltip))
                    .on_click(cx.listener(|this, _, window, cx| this.build_project(window, cx))),
            )
            .child(
                h_flex()
                    .gap(spec_rems(4.))
                    .child(self.render_run_configuration_selector(&running_labels, cx))
                    .child(
                        h_flex()
                            .gap(spec_rems(10.))
                            .when(current_running, |this| {
                                this.child(
                                    h_flex()
                                        .id("main-toolbar-rerun")
                                        .mx(px(2.))
                                        .size(TOOLBAR_BUTTON_SIZE)
                                        .rounded(px(TOOLBAR_BUTTON_RADIUS))
                                        .bg(success_color)
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(|s| s.opacity(0.9))
                                        .tooltip(Tooltip::text(rerun_tooltip))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.run_current_configuration(window, cx)
                                        }))
                                        .child(
                                            Icon::new(IconName::Rerun)
                                                .size(IconSize::Medium)
                                                .color(Color::Custom(on_filled_color)),
                                        ),
                                )
                            })
                            .when(!current_running, |this| {
                                let debug_enabled = has_selection && current_debuggable;
                                this.child(
                                    launch_button("main-toolbar-run", "run", has_selection, cx)
                                        .aria_label(run_tooltip.clone())
                                        .tooltip(Tooltip::text(run_tooltip))
                                        .when(has_selection, |this| {
                                            this.on_click(cx.listener(|this, _, window, cx| {
                                                this.run_current_configuration(window, cx)
                                            }))
                                        }),
                                )
                                .child(
                                    launch_button("main-toolbar-debug", "debug", debug_enabled, cx)
                                        .aria_label(debug_tooltip.clone())
                                        .tooltip(Tooltip::text(debug_tooltip))
                                        .when(debug_enabled, |this| {
                                            this.on_click(cx.listener(|this, _, window, cx| {
                                                this.debug_current_configuration(window, cx)
                                            }))
                                        }),
                                )
                            })
                            .when(running_count > 0, |this| {
                                this.child(
                                    div()
                                        .relative()
                                        .flex_none()
                                        .mx(px(2.))
                                        .child(
                                            h_flex()
                                                .id("main-toolbar-stop")
                                                .size(TOOLBAR_BUTTON_SIZE)
                                                .rounded(px(TOOLBAR_BUTTON_RADIUS))
                                                .bg(error_color)
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .hover(|s| s.opacity(0.9))
                                                .tooltip(Tooltip::text(stop_tooltip))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.stop_running_tasks(window, cx)
                                                }))
                                                .child(
                                                    Icon::new(IconName::Stop)
                                                        .size(IconSize::Medium)
                                                        .color(Color::Custom(on_filled_color)),
                                                ),
                                        )
                                        .when(running_count > 1, |this| {
                                            this.child(
                                                div()
                                                    .absolute()
                                                    .right(px(6.))
                                                    .bottom(px(3.))
                                                    .child(
                                                        Label::new(running_count.to_string())
                                                            .size(LabelSize::XSmall)
                                                            .weight(FontWeight::SEMIBOLD)
                                                            .color(Color::Custom(on_filled_color)),
                                                    ),
                                            )
                                        }),
                                )
                            })
                            .child(self.render_more_menu(cx)),
                    ),
            )
            .child(
                IconButton::new("main-toolbar-search", IconName::MagnifyingGlass)
                    .icon_size(IconSize::Custom(TOOLBAR_ICON_SIZE))
                    .size(ButtonSize::Large)
                    .width(TOOLBAR_BUTTON_SIZE)
                    .hover_background(hover_bg)
                    .aria_label("Search Everywhere")
                    .tooltip(|_window, cx| {
                        Tooltip::for_action("Search Everywhere", &search_everywhere::Toggle, cx)
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.dispatch_from_workspace(
                            Box::new(search_everywhere::Toggle),
                            window,
                            cx,
                        )
                    })),
            )
            .child(
                IconButton::new("main-toolbar-settings", IconName::Settings)
                    .icon_size(IconSize::Custom(TOOLBAR_ICON_SIZE))
                    .size(ButtonSize::Large)
                    .width(TOOLBAR_BUTTON_SIZE)
                    .hover_background(hover_bg)
                    .aria_label("Settings")
                    .tooltip(|_window, cx| {
                        Tooltip::for_action("Settings", &zed_actions::OpenSettings, cx)
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.dispatch_from_workspace(
                            Box::new(zed_actions::OpenSettings),
                            window,
                            cx,
                        )
                    })),
            )
            .into_any_element()
    }
}

fn debug_adapter_for_task(kind: &RunConfigurationKind) -> Option<&'static str> {
    match kind {
        RunConfigurationKind::GoBuild(_) | RunConfigurationKind::GoTest(_) => Some("Delve"),
        RunConfigurationKind::Cargo(_) => Some("CodeLLDB"),
        RunConfigurationKind::ShellScript(_)
        | RunConfigurationKind::Npm(_)
        | RunConfigurationKind::Debug(_)
        | RunConfigurationKind::Generic(_) => None,
    }
}

/// A run configuration shown in the toolbar dropdown and Run Anything.
#[derive(Clone, Debug)]
pub struct ListedRunConfiguration {
    pub label: SharedString,
    pub display_label: SharedString,
    pub config_type: RunConfigurationType,
    pub debuggable: bool,
}

/// Loads the same run-configuration list the main toolbar dropdown uses.
pub fn list_run_configurations(
    workspace: &Entity<Workspace>,
    project: &Entity<Project>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Vec<ListedRunConfiguration>> {
    let Some(inventory) = project
        .read(cx)
        .task_store()
        .read(cx)
        .task_inventory()
        .cloned()
    else {
        return Task::ready(Vec::new());
    };
    let task_contexts = workspace.update(cx, |workspace, cx| {
        tasks_ui::task_contexts(workspace, window, cx)
    });
    workspace.update(cx, |_, cx| {
        cx.spawn_in(window, async move |workspace, cx| {
            let task_contexts = Arc::new(task_contexts.await);
            let worktree_id = task_contexts.worktree();
            let Ok(resolved) = workspace.update(cx, |_, cx| {
                inventory.update(cx, |inventory, cx| {
                    let debug_scenarios = inventory.file_based_debug_scenarios(worktree_id);
                    let tasks = inventory.used_and_current_resolved_tasks(task_contexts, cx);
                    (tasks, debug_scenarios)
                })
            }) else {
                return Vec::new();
            };
            let (used, current) = resolved.0.await;
            let debug_scenarios = resolved.1;

            let mut configurations = Vec::new();
            for (_, task) in used.iter().chain(current.iter()) {
                let template = task.original_task();
                let label = SharedString::from(template.label.clone());
                if configurations
                    .iter()
                    .any(|configuration: &ListedRunConfiguration| configuration.label == label)
                {
                    continue;
                }
                let kind = RunConfigurationKind::from_template(template);
                configurations.push(ListedRunConfiguration {
                    display_label: SharedString::from(task.display_label().to_string()),
                    config_type: kind.config_type(),
                    debuggable: debug_adapter_for_task(&kind).is_some(),
                    label,
                });
            }
            for (_, scenario) in debug_scenarios {
                let label = scenario.label;
                if configurations
                    .iter()
                    .any(|configuration| configuration.label == label)
                {
                    continue;
                }
                configurations.push(ListedRunConfiguration {
                    display_label: label.clone(),
                    config_type: RunConfigurationType::Debug,
                    debuggable: true,
                    label,
                });
            }
            configurations
        })
    })
}

/// Runs the named run configuration, matching the toolbar Run button.
pub fn run_labeled_configuration(
    workspace: Entity<Workspace>,
    label: SharedString,
    window: &mut Window,
    cx: &mut App,
) {
    workspace.update(cx, |_, cx| {
        tasks_ui::spawn_tasks_filtered(
            move |(_, task)| task.label.as_str() == label.as_ref(),
            None,
            window,
            cx,
        )
        .detach_and_log_err(cx);
    });
}

/// Runs the named run configuration with an executor, such as a coverage tool.
fn run_labeled_configuration_with_executor(
    workspace: &Entity<Workspace>,
    project: &Entity<Project>,
    label: SharedString,
    executor: RunExecutor,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(inventory) = project
        .read(cx)
        .task_store()
        .read(cx)
        .task_inventory()
        .cloned()
    else {
        return;
    };
    workspace.update(cx, |workspace, cx| {
        let task_contexts = tasks_ui::task_contexts(workspace, window, cx);
        cx.spawn_in(window, async move |workspace, cx| {
            let task_contexts = Arc::new(task_contexts.await);
            let resolved = workspace.update(cx, |_, cx| {
                inventory.update(cx, |inventory, cx| {
                    inventory.used_and_current_resolved_tasks(task_contexts, cx)
                })
            })?;
            let (used, current) = resolved.await;
            // The current resolution comes first: one used earlier may have another file in it.
            let Some((source_kind, task)) = current
                .into_iter()
                .chain(used)
                .find(|(_, task)| task.original_task().label.as_str() == label.as_ref())
            else {
                return anyhow::Ok(());
            };
            workspace.update_in(cx, |workspace, window, cx| {
                (executor.run)(workspace, source_kind, task, window, cx);
            })
        })
        .detach_and_log_err(cx);
    });
}

/// Stops running task terminals matching `label` or `display_label`, matching the toolbar Stop button.
/// Returns the number of terminals stopped.
pub fn stop_labeled_configuration(
    workspace: &Entity<Workspace>,
    label: &str,
    display_label: Option<&str>,
    cx: &mut App,
) -> usize {
    let Some(panel) = workspace.read(cx).panel::<TerminalPanel>(cx) else {
        return 0;
    };
    let terminals = panel.read(cx).running_task_terminals(cx);
    let mut stopped = 0;
    for terminal in terminals {
        let matches = terminal.read(cx).task().is_some_and(|task| {
            let full_label = task.spawned_task.full_label.as_str();
            full_label == label || display_label.is_some_and(|display| full_label == display)
        });
        if matches {
            terminal.update(cx, |terminal, _| terminal.kill_active_task());
            stopped += 1;
        }
    }
    stopped
}

/// Starts debugging the named run configuration, matching the toolbar Debug button.
pub fn debug_labeled_configuration(
    workspace: Entity<Workspace>,
    project: Entity<Project>,
    label: SharedString,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(inventory) = project
        .read(cx)
        .task_store()
        .read(cx)
        .task_inventory()
        .cloned()
    else {
        open_debug_session_modal(window, cx);
        return;
    };

    let task_contexts = workspace.update(cx, |workspace, cx| {
        tasks_ui::task_contexts(workspace, window, cx)
    });

    workspace.clone().update(cx, |_, cx| {
        cx.spawn_in(window, async move |workspace, cx| {
            let task_contexts = Arc::new(task_contexts.await);
            let scenarios = workspace.update(cx, |_, cx| {
                inventory.update(cx, |inventory, cx| {
                    inventory.list_debug_scenarios(
                        &task_contexts,
                        Vec::new(),
                        Vec::new(),
                        false,
                        cx,
                    )
                })
            })?;
            let (recent, configured) = scenarios.await;
            let mut scenario = recent
                .into_iter()
                .map(|(scenario, _)| scenario)
                .chain(configured.into_iter().map(|(_, scenario)| scenario))
                .find(|scenario| scenario.label.as_ref() == label.as_ref());

            if scenario.is_none() {
                let resolved = workspace.update(cx, |_, cx| {
                    inventory.update(cx, |inventory, cx| {
                        inventory.used_and_current_resolved_tasks(task_contexts.clone(), cx)
                    })
                })?;
                let (used, current) = resolved.await;
                if let Some(task) = used
                    .iter()
                    .chain(current.iter())
                    .find(|(_, task)| task.original_task().label.as_str() == label.as_ref())
                {
                    let template = task.1.original_task().clone();
                    let resolved_label = SharedString::from(task.1.resolved_label.clone());
                    if let Some(adapter) =
                        debug_adapter_for_task(&RunConfigurationKind::from_template(&template))
                    {
                        let scenario_task = workspace.update(cx, |_, cx| {
                            project.update(cx, |project, cx| {
                                project.dap_store().update(cx, |dap_store, cx| {
                                    dap_store.debug_scenario_for_build_task(
                                        template,
                                        adapter.into(),
                                        resolved_label,
                                        cx,
                                    )
                                })
                            })
                        })?;
                        scenario = scenario_task.await;
                    }
                }
            }

            workspace.update_in(cx, |workspace, window, cx| {
                let provider = workspace.debugger_provider();
                match (scenario, provider) {
                    (Some(scenario), Some(provider)) => {
                        let task_context = SharedTaskContext::from(
                            task_contexts.active_context().cloned().unwrap_or_default(),
                        );
                        provider.start_session(
                            scenario,
                            task_context,
                            None,
                            task_contexts.worktree(),
                            window,
                            cx,
                        );
                    }
                    _ => open_debug_session_modal(window, cx),
                }
            })?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    });
}

fn open_debug_session_modal(window: &mut Window, cx: &mut App) {
    if let Some(action) = cx.build_action("debugger::Start", None).log_err() {
        window.dispatch_action(action, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_adapter_for_task_covers_go_and_cargo_only() {
        assert_eq!(
            debug_adapter_for_task(&RunConfigurationKind::from_template(&task::TaskTemplate {
                label: "go run".into(),
                command: "go".into(),
                args: vec!["run".into(), ".".into()],
                ..Default::default()
            })),
            Some("Delve")
        );
        assert_eq!(
            debug_adapter_for_task(&RunConfigurationKind::from_template(&task::TaskTemplate {
                label: "go test".into(),
                command: "go".into(),
                args: vec!["test".into(), "./...".into()],
                ..Default::default()
            })),
            Some("Delve")
        );
        assert_eq!(
            debug_adapter_for_task(&RunConfigurationKind::from_template(&task::TaskTemplate {
                label: "cargo run".into(),
                command: "cargo".into(),
                args: vec!["run".into()],
                ..Default::default()
            })),
            Some("CodeLLDB")
        );
        assert_eq!(
            debug_adapter_for_task(&RunConfigurationKind::from_template(&task::TaskTemplate {
                label: "go generate".into(),
                command: "go".into(),
                args: vec!["generate".into()],
                ..Default::default()
            })),
            None
        );
    }
}
