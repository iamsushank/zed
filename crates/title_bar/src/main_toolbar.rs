use std::{sync::Arc, time::Duration};

use gpui::{
    AnyElement, Context, Focusable, IntoElement, ParentElement, SharedString, Styled, TaskExt,
    Window, hsla, white,
};
use platform_title_bar::TitleBarSettings;
use settings::Settings as _;
use task::SharedTaskContext;
use terminal_view::terminal_panel::TerminalPanel;
use ui::{ButtonLike, ContextMenu, IconPosition, PopoverMenu, TintColor, Tooltip, prelude::*};
use util::ResultExt;

use crate::TitleBar;

const MAX_RUN_CONFIGURATION_LABEL_LENGTH: usize = 32;
const TASK_POLL_INTERVAL: Duration = Duration::from_millis(400);
const TASK_POLL_MINIMUM_TICKS: usize = 6;

pub(crate) fn project_initials(name: &str) -> String {
    let text = name.trim();
    let leading_word: Vec<char> = text
        .chars()
        .skip_while(|character| !character.is_alphabetic())
        .take_while(|character| character.is_alphanumeric())
        .collect();

    if let Some((first, rest)) = leading_word.split_first()
        && let Some(second) = rest.iter().find(|character| character.is_uppercase())
    {
        return format!("{first}{second}").to_uppercase();
    }

    for separator in [' ', ',', '-', '_', '.'] {
        let words: Vec<&str> = text
            .split(separator)
            .filter(|word| !word.is_empty())
            .collect();
        if words.len() >= 2
            && let (Some(first), Some(last)) = (
                words.first().and_then(|word| word.chars().next()),
                words.last().and_then(|word| word.chars().next()),
            )
        {
            return format!("{first}{last}").to_uppercase();
        }
    }

    leading_word
        .first()
        .map(|character| character.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}

fn project_color(name: &str) -> gpui::Hsla {
    let hash = name.bytes().fold(5381u32, |hash, byte| {
        hash.wrapping_mul(33) ^ u32::from(byte)
    });
    hsla((hash % 360) as f32 / 360., 0.5, 0.42, 1.)
}

pub(crate) fn render_project_badge(name: &str) -> impl IntoElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(22.))
        .rounded(px(6.))
        .bg(project_color(name))
        .text_color(white())
        .text_size(px(10.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(project_initials(name))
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
                        this.child(render_project_badge(display_name))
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
            let resolved = this.update(cx, |_, cx| {
                inventory.update(cx, |inventory, cx| {
                    inventory.used_and_current_resolved_tasks(task_contexts, cx)
                })
            })?;
            let (used, current) = resolved.await;

            this.update(cx, |this, cx| {
                let mut labels: Vec<SharedString> = Vec::new();
                let mut display_labels = collections::HashMap::default();
                for (_, task) in used.iter().chain(current.iter()) {
                    let label = SharedString::from(task.original_task().label.clone());
                    if !labels.contains(&label) {
                        display_labels.insert(
                            label.clone(),
                            SharedString::from(task.display_label().to_string()),
                        );
                        labels.push(label);
                    }
                }
                let current_is_valid = this
                    .current_run_configuration
                    .as_ref()
                    .is_some_and(|label| labels.contains(label));
                if !current_is_valid {
                    this.current_run_configuration = labels.first().cloned();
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

    fn run_current_configuration(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                    menu.entry("Edit Configurations…", None, move |window, cx| {
                        workspace
                            .update(cx, |workspace, cx| {
                                tasks_ui::toggle_modal(workspace, None, window, cx).detach();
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
                IconButton::new("main-toolbar-more", IconName::Ellipsis)
                    .icon_size(IconSize::Small),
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

    fn debug_current_configuration(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let label = self.current_run_configuration.clone();
        let inventory = self
            .project
            .read(cx)
            .task_store()
            .read(cx)
            .task_inventory()
            .cloned();
        let (Some(label), Some(inventory)) = (label, inventory) else {
            Self::open_debug_session_modal(window, cx);
            return;
        };

        let task_contexts = workspace.update(cx, |workspace, cx| {
            tasks_ui::task_contexts(workspace, window, cx)
        });

        cx.spawn_in(window, async move |_, cx| {
            let task_contexts = Arc::new(task_contexts.await);
            let scenarios = inventory.update(cx, |inventory, cx| {
                inventory.list_debug_scenarios(&task_contexts, Vec::new(), Vec::new(), false, cx)
            });
            let (recent, configured) = scenarios.await;
            let scenario = recent
                .into_iter()
                .map(|(scenario, _)| scenario)
                .chain(configured.into_iter().map(|(_, scenario)| scenario))
                .find(|scenario| scenario.label.as_ref() == label.as_ref());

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
                    _ => Self::open_debug_session_modal(window, cx),
                }
            })
        })
        .detach_and_log_err(cx);
    }

    fn open_debug_session_modal(window: &mut Window, cx: &mut gpui::App) {
        if let Some(action) = cx.build_action("debugger::Start", None).log_err() {
            window.dispatch_action(action, cx);
        }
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
        let title_bar = cx.weak_entity();
        let workspace = self.workspace.clone();
        let file_icon = self.active_file_icon(cx);

        let label: SharedString = match &current {
            Some(label) => {
                let display_label = display_labels.get(label).unwrap_or(label);
                util::truncate_and_trailoff(display_label, MAX_RUN_CONFIGURATION_LABEL_LENGTH)
                    .into()
            }
            None => "Add Configuration…".into(),
        };

        PopoverMenu::new("run-configuration-menu")
            .menu(move |window, cx| {
                let current = current.clone();
                let configurations = configurations.clone();
                let display_labels = display_labels.clone();
                let title_bar = title_bar.clone();
                let workspace = workspace.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    for configuration in &configurations {
                        let title_bar = title_bar.clone();
                        let selected = configuration.clone();
                        menu = menu.toggleable_entry(
                            display_labels
                                .get(configuration)
                                .unwrap_or(configuration)
                                .clone(),
                            current.as_ref() == Some(configuration),
                            IconPosition::Start,
                            None,
                            move |_, cx| {
                                title_bar
                                    .update(cx, |title_bar, cx| {
                                        title_bar.current_run_configuration =
                                            Some(selected.clone());
                                        cx.notify();
                                    })
                                    .log_err();
                            },
                        );
                    }
                    if !configurations.is_empty() {
                        menu = menu.separator();
                    }
                    menu.entry("Edit Configurations…", None, move |window, cx| {
                        workspace
                            .update(cx, |workspace, cx| {
                                tasks_ui::toggle_modal(workspace, None, window, cx).detach();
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
                    .start_icon(match file_icon {
                        Some(path) => Icon::from_path(path).size(IconSize::Small),
                        None => Icon::new(IconName::PlayOutlined)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    })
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

#[cfg(test)]
mod tests {
    use super::project_initials;

    #[test]
    fn project_initials_follow_camel_case_and_separators() {
        assert_eq!(project_initials("MyProject"), "MP");
        assert_eq!(project_initials("idea"), "I");
        assert_eq!(project_initials("open-idea"), "OI");
        assert_eq!(project_initials("one ide tools"), "OT");
        assert_eq!(project_initials(""), "?");
    }
}
