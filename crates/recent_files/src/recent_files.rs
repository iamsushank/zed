use std::path::Path;

use editor::{Editor, EditorEvent};
use file_icons::FileIcons;
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, ScrollHandle,
    Subscription, TaskExt, WeakEntity, Window, actions, px,
};
use menu::{Cancel, Confirm, SelectNext, SelectPrevious};
use project::ProjectPath;
use ui::FloatingSurface as _;
use ui::{
    Checkbox, Icon, IconName, Label, LabelCommon, LabelSize, ListItem, ListItemSpacing,
    ToggleState, prelude::*,
};
use util::ResultExt;
use workspace::{ModalView, Workspace};

actions!(
    recent_files,
    [
        /// Opens the Recent Files popup, or closes it.
        Toggle,
    ]
);

const POPUP_WIDTH_PX: f32 = 720.;
const POPUP_HEIGHT_PX: f32 = 480.;
const TOOL_COLUMN_WIDTH_PX: f32 = 200.;

pub fn init(cx: &mut App) {
    cx.observe_new(RecentFiles::register).detach();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Column {
    Files,
    Tools,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecentFile {
    project_path: ProjectPath,
    file_name: String,
    directory: String,
    display_path: String,
    edited: bool,
}

#[derive(Clone, Copy, Debug)]
struct ToolWindow {
    title: &'static str,
    icon: IconName,
    action_name: &'static str,
}

const TOOL_WINDOWS: &[ToolWindow] = &[
    ToolWindow {
        title: "Project",
        icon: IconName::FileTree,
        action_name: "project_panel::ToggleFocus",
    },
    ToolWindow {
        title: "Commit",
        icon: IconName::GitCommit,
        action_name: "git_panel::ToggleFocus",
    },
    ToolWindow {
        title: "Git",
        icon: IconName::GitBranch,
        action_name: "git_tool_window::ToggleFocus",
    },
    ToolWindow {
        title: "Terminal",
        icon: IconName::TerminalAlt,
        action_name: "terminal_panel::Toggle",
    },
    ToolWindow {
        title: "Debug",
        icon: IconName::Debug,
        action_name: "debug_panel::ToggleFocus",
    },
    ToolWindow {
        title: "Structure",
        icon: IconName::ListTree,
        action_name: "outline_panel::ToggleFocus",
    },
    ToolWindow {
        title: "Problems",
        icon: IconName::Warning,
        action_name: "diagnostics::ToggleFocus",
    },
];

pub struct RecentFiles {
    workspace: WeakEntity<Workspace>,
    query_editor: Entity<Editor>,
    all_files: Vec<RecentFile>,
    visible_files: Vec<usize>,
    visible_tools: Vec<usize>,
    column: Column,
    file_index: usize,
    tool_index: usize,
    edited_only: bool,
    current_path: Option<ProjectPath>,
    files_scroll: ScrollHandle,
    tools_scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl ModalView for RecentFiles {}

impl EventEmitter<DismissEvent> for RecentFiles {}

impl Focusable for RecentFiles {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.query_editor.focus_handle(cx)
    }
}

impl RecentFiles {
    fn register(workspace: &mut Workspace, _: Option<&mut Window>, _: &mut Context<Workspace>) {
        workspace.register_action(|workspace, _: &Toggle, window, cx| {
            Self::toggle(workspace, window, cx);
        });
    }

    fn toggle(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
        if workspace.active_modal::<RecentFiles>(cx).is_some() {
            workspace.hide_modal(window, cx);
            return;
        }

        if workspace.has_active_modal(window, cx) && !workspace.hide_modal(window, cx) {
            return;
        }

        let current_path = workspace
            .active_item(cx)
            .and_then(|item| item.project_path(cx));
        let files = collect_recent_files(workspace, cx);
        let weak_workspace = cx.weak_entity();
        workspace.toggle_modal(window, cx, move |window, cx| {
            RecentFiles::new(weak_workspace, files, current_path, window, cx)
        });
    }

    fn new(
        workspace: WeakEntity<Workspace>,
        all_files: Vec<RecentFile>,
        current_path: Option<ProjectPath>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Type to filter", window, cx);
            editor
        });
        let query_subscription =
            cx.subscribe_in(&query_editor, window, |this, _, event, window, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    this.refresh_filter(window, cx);
                }
            });

        let mut this = Self {
            workspace,
            query_editor,
            all_files,
            visible_files: Vec::new(),
            visible_tools: Vec::new(),
            column: Column::Files,
            file_index: 0,
            tool_index: 0,
            edited_only: false,
            current_path,
            files_scroll: ScrollHandle::new(),
            tools_scroll: ScrollHandle::new(),
            _subscriptions: vec![query_subscription],
        };
        this.refresh_filter(window, cx);
        this
    }

    fn query(&self, cx: &App) -> String {
        self.query_editor.read(cx).text(cx)
    }

    fn refresh_filter(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let query = self.query(cx);
        self.visible_files = filter_file_indices(&self.all_files, &query, self.edited_only);
        self.visible_tools = filter_tool_indices(&query);
        if self.visible_files.is_empty() {
            self.file_index = 0;
            if !self.visible_tools.is_empty() {
                self.column = Column::Tools;
            }
        } else {
            self.file_index = initial_file_index(
                &self.visible_files,
                &self.all_files,
                self.current_path.as_ref(),
                &query,
            );
            if self.column == Column::Tools && self.visible_tools.is_empty() {
                self.column = Column::Files;
            }
        }
        if self.tool_index >= self.visible_tools.len() {
            self.tool_index = self.visible_tools.len().saturating_sub(1);
        }
        self.scroll_selection_into_view();
        cx.notify();
    }

    fn scroll_selection_into_view(&self) {
        match self.column {
            Column::Files => self.files_scroll.scroll_to_item(self.file_index),
            Column::Tools => self.tools_scroll.scroll_to_item(self.tool_index),
        }
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        match self.column {
            Column::Files if !self.visible_files.is_empty() => {
                self.file_index = (self.file_index + 1) % self.visible_files.len();
            }
            Column::Tools if !self.visible_tools.is_empty() => {
                self.tool_index = (self.tool_index + 1) % self.visible_tools.len();
            }
            _ => {}
        }
        self.scroll_selection_into_view();
        cx.notify();
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        match self.column {
            Column::Files if !self.visible_files.is_empty() => {
                self.file_index = if self.file_index == 0 {
                    self.visible_files.len() - 1
                } else {
                    self.file_index - 1
                };
            }
            Column::Tools if !self.visible_tools.is_empty() => {
                self.tool_index = if self.tool_index == 0 {
                    self.visible_tools.len() - 1
                } else {
                    self.tool_index - 1
                };
            }
            _ => {}
        }
        self.scroll_selection_into_view();
        cx.notify();
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        match self.column {
            Column::Files => self.open_selected_file(window, cx),
            Column::Tools => self.open_selected_tool(window, cx),
        }
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn open_selected_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file_index) = self.visible_files.get(self.file_index).copied() else {
            return;
        };
        let Some(file) = self.all_files.get(file_index) else {
            return;
        };
        let project_path = file.project_path.clone();
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.hide_modal(window, cx);
                workspace
                    .open_path(project_path, None, true, window, cx)
                    .detach_and_log_err(cx);
            })
            .log_err();
    }

    fn open_selected_tool(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tool_index) = self.visible_tools.get(self.tool_index).copied() else {
            return;
        };
        let Some(tool) = TOOL_WINDOWS.get(tool_index) else {
            return;
        };
        self.open_tool_window(tool.action_name, window, cx);
    }

    fn open_tool_window(
        &mut self,
        action_name: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.hide_modal(window, cx);
            })
            .log_err();
        if let Some(action) = cx.build_action(action_name, None).log_err() {
            window.dispatch_action(action, cx);
        }
    }

    fn toggle_edited_only(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.edited_only = !self.edited_only;
        self.refresh_filter(window, cx);
        self.query_editor.focus_handle(cx).focus(window, cx);
    }

    fn selected_file(&self) -> Option<&RecentFile> {
        let file_index = *self.visible_files.get(self.file_index)?;
        self.all_files.get(file_index)
    }

    fn footer_path(&self) -> String {
        match self.column {
            Column::Files => self
                .selected_file()
                .map(|file| file.display_path.clone())
                .unwrap_or_default(),
            Column::Tools => self
                .visible_tools
                .get(self.tool_index)
                .and_then(|index| TOOL_WINDOWS.get(*index))
                .map(|tool| tool.title.to_string())
                .unwrap_or_default(),
        }
    }
}

impl Render for RecentFiles {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query_empty = self.query(cx).is_empty();
        let title = if self.edited_only {
            "Recently Edited Files"
        } else {
            "Recent Files"
        };
        let empty_label = if self.edited_only {
            "No edited files"
        } else if !query_empty {
            "No matching files"
        } else {
            "No recent files"
        };
        let edited_only = self.edited_only;
        let files_column_active = self.column == Column::Files;
        let tools_column_active = self.column == Column::Tools;

        v_flex()
            .id("recent-files")
            .key_context("RecentFiles")
            .w(px(POPUP_WIDTH_PX))
            .h(px(POPUP_HEIGHT_PX))
            .popup_surface(cx)
            .overflow_hidden()
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .child(
                h_flex()
                    .h(ui::spec_rems(40.))
                    .pl(ui::spec_rems(16.))
                    .pr(ui::spec_rems(12.))
                    .gap(ui::spec_rems(12.))
                    .border_b_1()
                    .border_color(cx.theme().colors().border)
                    .child(
                        Label::new(title)
                            .weight(gpui::FontWeight::SEMIBOLD)
                            .flex_1(),
                    )
                    .child(div().w(px(220.)).child(self.query_editor.clone()))
                    .child(
                        Checkbox::new(
                            "recent-files-edited-only",
                            if edited_only {
                                ToggleState::Selected
                            } else {
                                ToggleState::Unselected
                            },
                        )
                        .label("Show edited only")
                        .on_click(cx.listener(
                            |this, _: &ToggleState, window, cx| {
                                this.toggle_edited_only(window, cx);
                            },
                        )),
                    ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .py(ui::spec_rems(6.))
                    // Makes a row of one line 24px high.
                    .line_height(ui::spec_rems(24.))
                    .child(
                        v_flex()
                            .id("recent-files-tools")
                            .w(px(TOOL_COLUMN_WIDTH_PX))
                            .h_full()
                            .border_r_1()
                            .border_color(cx.theme().colors().border)
                            .overflow_y_scroll()
                            .track_scroll(&self.tools_scroll)
                            .children(self.visible_tools.iter().enumerate().map(
                                |(visible_index, tool_index)| {
                                    let Some(tool) = TOOL_WINDOWS.get(*tool_index) else {
                                        return div().into_any_element();
                                    };
                                    let selected =
                                        tools_column_active && visible_index == self.tool_index;
                                    ListItem::new(("recent-files-tool", visible_index))
                                        .inset(true)
                                        .spacing(ListItemSpacing::Dense)
                                        .toggle_state(selected)
                                        .start_slot(Icon::new(tool.icon).into_any_element())
                                        .child(Label::new(tool.title))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.column = Column::Tools;
                                            this.tool_index = visible_index;
                                            this.open_selected_tool(window, cx);
                                        }))
                                        .into_any_element()
                                },
                            )),
                    )
                    .child(
                        v_flex()
                            .id("recent-files-list")
                            .flex_1()
                            .h_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.files_scroll)
                            .when(self.visible_files.is_empty(), |this| {
                                this.child(
                                    div().px_3().py_2().child(
                                        Label::new(empty_label)
                                            .color(Color::Muted)
                                            .size(LabelSize::Small),
                                    ),
                                )
                            })
                            .children(self.visible_files.iter().enumerate().map(
                                |(visible_index, file_index)| {
                                    let Some(file) = self.all_files.get(*file_index) else {
                                        return div().into_any_element();
                                    };
                                    let selected =
                                        files_column_active && visible_index == self.file_index;
                                    let icon = FileIcons::get_icon(Path::new(&file.file_name), cx)
                                        .map(Icon::from_path)
                                        .unwrap_or_else(|| Icon::new(IconName::File));
                                    ListItem::new(("recent-files-file", visible_index))
                                        .inset(true)
                                        .spacing(ListItemSpacing::Dense)
                                        .toggle_state(selected)
                                        .start_slot(icon.into_any_element())
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .overflow_hidden()
                                                .child(
                                                    Label::new(file.file_name.clone()).truncate(),
                                                )
                                                .when(!file.directory.is_empty(), |this| {
                                                    this.child(
                                                        Label::new(file.directory.clone())
                                                            .size(LabelSize::Small)
                                                            .color(Color::Muted)
                                                            .truncate(),
                                                    )
                                                }),
                                        )
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.column = Column::Files;
                                            this.file_index = visible_index;
                                            this.open_selected_file(window, cx);
                                        }))
                                        .into_any_element()
                                },
                            )),
                    ),
            )
            .child(
                h_flex()
                    .h(px(30.))
                    .px_3()
                    .border_t_1()
                    .border_color(cx.theme().colors().border)
                    .child(
                        Label::new(self.footer_path())
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate_start(),
                    ),
            )
    }
}

fn collect_recent_files(workspace: &Workspace, cx: &App) -> Vec<RecentFile> {
    let project = workspace.project().read(cx);
    workspace
        .recent_navigation_history(None, cx)
        .into_iter()
        .map(|(project_path, abs_path)| {
            let display_path = abs_path
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_else(|| project_path.path.as_unix_str().to_string());
            let file_name = project_path
                .path
                .file_name()
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| display_path.clone());
            let directory = project_path
                .path
                .parent()
                .map(|parent| parent.as_unix_str().to_string())
                .filter(|parent| !parent.is_empty())
                .unwrap_or_default();
            let dirty = project
                .get_open_buffer(&project_path, cx)
                .is_some_and(|buffer| buffer.read(cx).is_dirty());
            let vcs_changed = project
                .project_path_git_status(&project_path, cx)
                .is_some_and(|status| status.has_changes());
            RecentFile {
                project_path,
                file_name,
                directory,
                display_path,
                edited: dirty || vcs_changed,
            }
        })
        .collect()
}

fn filter_file_indices(files: &[RecentFile], query: &str, edited_only: bool) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    files
        .iter()
        .enumerate()
        .filter(|(_, file)| {
            if edited_only && !file.edited {
                return false;
            }
            if query.is_empty() {
                return true;
            }
            file.file_name.to_lowercase().contains(&query)
                || file.directory.to_lowercase().contains(&query)
                || file.display_path.to_lowercase().contains(&query)
        })
        .map(|(index, _)| index)
        .collect()
}

fn filter_tool_indices(query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    TOOL_WINDOWS
        .iter()
        .enumerate()
        .filter(|(_, tool)| query.is_empty() || tool.title.to_lowercase().contains(&query))
        .map(|(index, _)| index)
        .collect()
}

fn initial_file_index(
    visible_files: &[usize],
    files: &[RecentFile],
    current_path: Option<&ProjectPath>,
    query: &str,
) -> usize {
    if visible_files.is_empty() {
        return 0;
    }
    if query.trim().is_empty()
        && visible_files.len() > 1
        && let Some(current_path) = current_path
        && files
            .get(visible_files[0])
            .is_some_and(|file| &file.project_path == current_path)
    {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use project::Project;
    use serde_json::json;
    use util::rel_path::RelPath;
    use workspace::{AppState, MultiWorkspace};

    fn sample_file(name: &str, directory: &str, edited: bool) -> RecentFile {
        RecentFile {
            project_path: ProjectPath {
                worktree_id: project::WorktreeId::from_usize(1),
                path: RelPath::from_unix_str(&if directory.is_empty() {
                    name.to_string()
                } else {
                    format!("{directory}/{name}")
                })
                .expect("rel path")
                .into_arc(),
            },
            file_name: name.to_string(),
            directory: directory.to_string(),
            display_path: format!("/root/{directory}/{name}"),
            edited,
        }
    }

    #[test]
    fn test_filter_matches_name_or_directory_and_keeps_recent_order() {
        let files = vec![
            sample_file("main.go", "cmd", false),
            sample_file("time.go", "pkg", true),
            sample_file("README.md", "", false),
        ];
        assert_eq!(filter_file_indices(&files, "", false), vec![0, 1, 2]);
        assert_eq!(filter_file_indices(&files, "go", false), vec![0, 1]);
        assert_eq!(filter_file_indices(&files, "pkg", false), vec![1]);
        assert_eq!(filter_file_indices(&files, "", true), vec![1]);
    }

    #[test]
    fn test_initial_selection_skips_the_current_file() {
        let files = vec![
            sample_file("main.go", "cmd", false),
            sample_file("time.go", "pkg", false),
        ];
        let visible = vec![0, 1];
        assert_eq!(
            initial_file_index(&visible, &files, Some(&files[0].project_path), ""),
            1
        );
        assert_eq!(
            initial_file_index(&visible, &files, Some(&files[0].project_path), "go"),
            0
        );
    }

    fn init_test(cx: &mut TestAppContext) -> std::sync::Arc<workspace::AppState> {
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
    async fn test_toggle_lists_recent_files_most_recent_first(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        app_state
            .fs
            .as_fake()
            .insert_tree(
                "/root",
                json!({ "alpha.txt": "a", "beta.txt": "b", "gamma.txt": "c" }),
            )
            .await;
        let project = Project::test(app_state.fs.clone(), ["/root".as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let worktree_id = workspace.read_with(cx, |workspace, cx| {
            workspace
                .worktrees(cx)
                .next()
                .expect("worktree")
                .read(cx)
                .id()
        });

        for name in ["alpha.txt", "beta.txt"] {
            let path = ProjectPath {
                worktree_id,
                path: RelPath::from_unix_str(name).expect("rel path").into_arc(),
            };
            workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace.open_path(path, None, true, window, cx)
                })
                .await
                .expect("open file");
        }

        cx.dispatch_action(Toggle);
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, cx| {
            let modal = workspace
                .active_modal::<RecentFiles>(cx)
                .expect("recent files should be open");
            modal.read_with(cx, |recent_files, _| {
                let names: Vec<_> = recent_files
                    .visible_files
                    .iter()
                    .filter_map(|index| recent_files.all_files.get(*index))
                    .map(|file| file.file_name.as_str())
                    .collect();
                assert_eq!(names, vec!["beta.txt", "alpha.txt"]);
            });
        });
    }
}
