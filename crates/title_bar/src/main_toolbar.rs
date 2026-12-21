use std::{sync::Arc, time::Duration};

use gpui::{
    AnyElement, App, Context, Entity, Focusable, IntoElement, ParentElement, SharedString, Styled,
    Task, TaskExt, Window,
};
use platform_title_bar::TitleBarSettings;
use project::Project;
use run_configurations::{RunConfigurationKind, RunConfigurationType, config_type_icon};
use settings::Settings as _;
use task::SharedTaskContext;
use terminal_view::terminal_panel::TerminalPanel;
use ui::{ButtonLike, ContextMenu, PopoverMenu, TintColor, Tooltip, prelude::*};
use util::ResultExt;

use crate::TitleBar;
use workspace::Workspace;

const MAX_RUN_CONFIGURATION_LABEL_LENGTH: usize = 32;
const TASK_POLL_INTERVAL: Duration = Duration::from_millis(400);
const TASK_POLL_MINIMUM_TICKS: usize = 6;
const RUN_CONFIG_SELECTION_KEY_PREFIX: &str = "run_configuration_selection:";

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
            Color::Default
        } else {
            Color::Muted
        };

        ButtonLike::new("project_name_trigger")
            .tab_index(0isize)
            .selected_style(ButtonStyle::Tinted(TintColor::Accent))
            .child(
                h_flex()
                    .gap_1p5()
                    .when(show_badge, |this| {
                        this.child(recent_projects::render_project_badge(display_name, px(22.)))
                    })
                    .child(
                        Label::new(display_name.to_string())
                            .size(LabelSize::Small)
                            .color(label_color),
                    )
                    .when(show_chevron, |this| {
                        this.child(
                            Icon::new(IconName::ChevronDown)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                    }),
            )
    }

    fn run_configuration_selection_key(&self, cx: &gpui::App) -> Option<String> {
        let worktree = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .find(|worktree| worktree.read(cx).root_entry().is_some_and(|e| e.is_dir()))?;
        let root_path = worktree.read(cx).abs_path();
        Some(format!(
            "{RUN_CONFIG_SELECTION_KEY_PREFIX}{}",
            root_path.display()
        ))
    }

    fn load_saved_run_configuration(&self, cx: &gpui::App) -> Option<SharedString> {
        let key = self.run_configuration_selection_key(cx)?;
        db::kvp::KeyValueStore::global(cx)
            .read_kvp(&key)
            .log_err()
            .flatten()
            .filter(|value| !value.is_empty())
            .map(SharedString::from)
    }

    fn persist_run_configuration(&self, label: &SharedString, cx: &mut gpui::App) {
        let Some(key) = self.run_configuration_selection_key(cx) else {
            return;
        };
        let value = label.to_string();
        let kvp = db::kvp::KeyValueStore::global(cx);
        cx.spawn(async move |_| kvp.write_kvp(key, value).await)
            .detach_and_log_err(cx);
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
                for (_, task) in used.iter().chain(current.iter()) {
                    let template = task.original_task();
                    let label = SharedString::from(template.label.clone());
                    if !labels.contains(&label) {
                        display_labels.insert(
                            label.clone(),
                            SharedString::from(task.display_label().to_string()),
                        );
                        config_types.insert(
                            label.clone(),
                            RunConfigurationKind::from_template(template).config_type(),
                        );
                        labels.push(label);
                    }
                }
                for (_, scenario) in debug_scenarios {
                    let label = scenario.label;
                    if !labels.contains(&label) {
                        display_labels.insert(label.clone(), label.clone());
                        config_types.insert(label.clone(), RunConfigurationType::Debug);
                        labels.push(label);
                    }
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
                this.run_configurations = labels;
                this.run_configuration_display_labels = display_labels;
                this.run_configuration_types = config_types;
                cx.notify();
            })
        });
    }

    pub(crate) fn has_running_task(&self, cx: &gpui::App) -> bool {
        self.workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).panel::<TerminalPanel>(cx))
            .is_some_and(|panel| !panel.read(cx).running_task_terminals(cx).is_empty())
    }

    pub(crate) fn run_current_configuration(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let Some(label) = self.current_run_configuration.clone() else {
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

    fn render_more_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let title_bar = cx.weak_entity();
        let workspace = self.workspace.clone();
        PopoverMenu::new("main-toolbar-more-menu")
            .menu(move |window, cx| {
                let title_bar = title_bar.clone();
                let workspace = workspace.clone();
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    let title_bar_for_edit = title_bar.clone();
                    menu.entry("Edit Configurations…", None, move |window, cx| {
                        let selected = title_bar_for_edit
                            .read_with(cx, |tb, _| tb.current_run_configuration.clone())
                            .ok()
                            .flatten();
                        workspace
                            .update(cx, |workspace, cx| {
                                run_configurations::open_edit_configurations(
                                    workspace, selected, window, cx,
                                );
                            })
                            .log_err();
                    })
                    .entry("Stop All", None, move |window, cx| {
                        title_bar
                            .update(cx, |title_bar, cx| title_bar.stop_running_tasks(window, cx))
                            .log_err();
                    })
                }))
            })
            .trigger_with_tooltip(
                IconButton::new("main-toolbar-more", IconName::Ellipsis).icon_size(IconSize::Small),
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

    pub(crate) fn debug_current_configuration(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let Some(label) = self.current_run_configuration.clone() else {
            open_debug_session_modal(window, cx);
            return;
        };
        debug_labeled_configuration(workspace, self.project.clone(), label, window, cx);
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

    fn render_run_configuration_selector(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.current_run_configuration.clone();
        let configurations = self.run_configurations.clone();
        let display_labels = self.run_configuration_display_labels.clone();
        let config_types = self.run_configuration_types.clone();
        let title_bar = cx.weak_entity();
        let workspace = self.workspace.clone();
        let file_icon = self.active_file_icon(cx);
        let current_config_type = current
            .as_ref()
            .and_then(|label| config_types.get(label).copied());

        let label: SharedString = match &current {
            Some(label) => {
                let display_label = display_labels.get(label).unwrap_or(label);
                util::truncate_and_trailoff(display_label, MAX_RUN_CONFIGURATION_LABEL_LENGTH)
                    .into()
            }
            None => "Add Configuration…".into(),
        };

        let trigger_icon = match (current_config_type, file_icon) {
            (Some(config_type), _) => config_type_icon(config_type, IconSize::Small),
            (None, Some(path)) => Icon::from_path(path).size(IconSize::Small),
            (None, None) => Icon::new(IconName::PlayOutlined)
                .size(IconSize::XSmall)
                .color(Color::Muted),
        };

        PopoverMenu::new("run-configuration-menu")
            .menu(move |window, cx| {
                let current = current.clone();
                let configurations = configurations.clone();
                let display_labels = display_labels.clone();
                let config_types = config_types.clone();
                let title_bar = title_bar.clone();
                let workspace = workspace.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    let grouped = group_configurations(&configurations, &config_types);
                    for (config_type, group_items) in grouped {
                        menu = menu.header(config_type.label());
                        for configuration in group_items {
                            let title_bar = title_bar.clone();
                            let selected = configuration.clone();
                            let is_selected = current.as_ref() == Some(&configuration);
                            let entry_label = display_labels
                                .get(&configuration)
                                .unwrap_or(&configuration)
                                .clone();
                            menu = menu.custom_entry(
                                move |_, _| {
                                    h_flex()
                                        .w_full()
                                        .gap_1p5()
                                        .items_center()
                                        .child(config_type_icon(config_type, IconSize::Small))
                                        .child(
                                            Label::new(entry_label.clone())
                                                .size(LabelSize::Small)
                                                .color(if is_selected {
                                                    Color::Selected
                                                } else {
                                                    Color::Default
                                                }),
                                        )
                                        .when(is_selected, |this| {
                                            this.child(div().flex_1()).child(
                                                Icon::new(IconName::Check)
                                                    .size(IconSize::Small)
                                                    .color(Color::Accent),
                                            )
                                        })
                                        .into_any_element()
                                },
                                move |_, cx| {
                                    title_bar
                                        .update(cx, |title_bar, cx| {
                                            title_bar.current_run_configuration =
                                                Some(selected.clone());
                                            title_bar.persist_run_configuration(&selected, cx);
                                            cx.notify();
                                        })
                                        .log_err();
                                },
                            );
                        }
                    }
                    if !configurations.is_empty() {
                        menu = menu.separator();
                    }
                    let selected_for_dialog = current.clone();
                    let title_bar_for_callback = title_bar.clone();
                    menu.entry("Edit Configurations…", None, move |window, cx| {
                        let selected = selected_for_dialog.clone();
                        let title_bar = title_bar_for_callback.clone();
                        workspace
                            .update(cx, |workspace, cx| {
                                run_configurations::open_edit_configurations(
                                    workspace, selected, window, cx,
                                );
                                if let Some(dialog) = workspace
                                    .active_modal::<run_configurations::EditConfigurationsDialog>(
                                    cx,
                                ) {
                                    dialog.update(cx, |dialog, _| {
                                        dialog.set_on_saved_selection(move |chosen, cx| {
                                            if let Some(chosen) = chosen {
                                                title_bar
                                                    .update(cx, |tb, cx| {
                                                        tb.current_run_configuration =
                                                            Some(chosen.clone());
                                                        tb.persist_run_configuration(&chosen, cx);
                                                        cx.notify();
                                                    })
                                                    .log_err();
                                            }
                                        });
                                    });
                                }
                            })
                            .log_err();
                    })
                }))
            })
            .trigger_with_tooltip(
                Button::new("run_configuration_trigger", label)
                    .label_size(LabelSize::Small)
                    .color(Color::Default)
                    .tab_index(0isize)
                    .start_icon(trigger_icon)
                    .end_icon(
                        Icon::new(IconName::ChevronDown)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    ),
                Tooltip::text("Run Configuration"),
            )
            .anchor(gpui::Anchor::TopRight)
    }

    pub(crate) fn render_main_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let has_running_task = self.has_running_task(cx);

        h_flex()
            .id("main-toolbar")
            .debug_selector(|| "main-toolbar".into())
            .gap_0p5()
            .child(
                IconButton::new("main-toolbar-build", IconName::ToolHammer)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Build Project"))
                    .on_click(cx.listener(|this, _, window, cx| this.build_project(window, cx))),
            )
            .child(self.render_run_configuration_selector(cx))
            .child(
                IconButton::new("main-toolbar-run", IconName::PlayFilled)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Success)
                    .tooltip(Tooltip::text("Run"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.run_current_configuration(window, cx)
                    })),
            )
            .child(
                IconButton::new("main-toolbar-debug", IconName::Debug)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Debug"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.debug_current_configuration(window, cx)
                    })),
            )
            .child(
                IconButton::new("main-toolbar-stop", IconName::Stop)
                    .icon_size(IconSize::Small)
                    .icon_color(if has_running_task {
                        Color::Error
                    } else {
                        Color::Disabled
                    })
                    .disabled(!has_running_task)
                    .tooltip(Tooltip::text("Stop"))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.stop_running_tasks(window, cx)),
                    ),
            )
            .child(self.render_more_menu(cx))
            .child(
                IconButton::new("main-toolbar-search", IconName::MagnifyingGlass)
                    .icon_size(IconSize::Small)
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
                    .icon_size(IconSize::Small)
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
                    if let Some(adapter) =
                        debug_adapter_for_task(&RunConfigurationKind::from_template(&template))
                    {
                        let scenario_task = workspace.update(cx, |_, cx| {
                            project.update(cx, |project, cx| {
                                project.dap_store().update(cx, |dap_store, cx| {
                                    dap_store.debug_scenario_for_build_task(
                                        template,
                                        adapter.into(),
                                        label.clone(),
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

fn group_configurations(
    configurations: &[SharedString],
    config_types: &collections::HashMap<SharedString, RunConfigurationType>,
) -> Vec<(RunConfigurationType, Vec<SharedString>)> {
    let mut order: Vec<RunConfigurationType> = Vec::new();
    let mut groups: collections::HashMap<RunConfigurationType, Vec<SharedString>> =
        collections::HashMap::default();
    for label in configurations {
        let config_type = config_types
            .get(label)
            .copied()
            .unwrap_or(RunConfigurationType::Generic);
        if !order.contains(&config_type) {
            order.push(config_type);
        }
        groups.entry(config_type).or_default().push(label.clone());
    }
    order.sort_by_key(|config_type| config_type.sort_order());
    order
        .into_iter()
        .filter_map(|config_type| {
            groups
                .remove(&config_type)
                .map(|items| (config_type, items))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_configurations_orders_by_type_and_preserves_within_group_order() {
        let configs = vec![
            SharedString::from("Make All"),
            SharedString::from("Cargo Test"),
            SharedString::from("Run Server"),
            SharedString::from("Cargo Run"),
            SharedString::from("Debug Server"),
        ];
        let mut types = collections::HashMap::default();
        types.insert(
            SharedString::from("Make All"),
            RunConfigurationType::Generic,
        );
        types.insert(
            SharedString::from("Cargo Test"),
            RunConfigurationType::Cargo,
        );
        types.insert(
            SharedString::from("Run Server"),
            RunConfigurationType::GoBuild,
        );
        types.insert(SharedString::from("Cargo Run"), RunConfigurationType::Cargo);
        types.insert(
            SharedString::from("Debug Server"),
            RunConfigurationType::Debug,
        );

        let grouped = group_configurations(&configs, &types);
        assert_eq!(grouped.len(), 4);
        assert_eq!(grouped[0].0, RunConfigurationType::GoBuild);
        assert_eq!(grouped[0].1, vec![SharedString::from("Run Server")]);
        assert_eq!(grouped[1].0, RunConfigurationType::Cargo);
        assert_eq!(
            grouped[1].1,
            vec![
                SharedString::from("Cargo Test"),
                SharedString::from("Cargo Run"),
            ]
        );
        assert_eq!(grouped[2].0, RunConfigurationType::Debug);
        assert_eq!(grouped[2].1, vec![SharedString::from("Debug Server")]);
        assert_eq!(grouped[3].0, RunConfigurationType::Generic);
        assert_eq!(grouped[3].1, vec![SharedString::from("Make All")]);
    }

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
