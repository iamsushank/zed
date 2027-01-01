use std::sync::Arc;

use editor::Editor;
use file_icons::FileIcons;
use gpui::{Anchor, App, Entity, Subscription, WeakEntity};
use project::{Project, ProjectPath, WorktreeId};
use settings::Settings as _;
use ui::{ContextMenu, ContextMenuEntry, PopoverMenu, Tooltip, prelude::*};
use util::rel_path::RelPath;
use workspace::{HideStatusItem, StatusBarSettings, StatusItemView, Workspace, item::ItemHandle};

struct Segment {
    label: SharedString,
    worktree_id: WorktreeId,
    path: Arc<RelPath>,
    is_file: bool,
}

pub struct NavigationBar {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    segments: Vec<Segment>,
    symbols: Vec<SharedString>,
    _observe_active_editor: Option<Subscription>,
}

impl NavigationBar {
    pub fn new(workspace: &Workspace) -> Self {
        Self {
            workspace: workspace.weak_handle(),
            project: workspace.project().clone(),
            segments: Vec::new(),
            symbols: Vec::new(),
            _observe_active_editor: None,
        }
    }

    fn update_segments(&mut self, project_path: Option<ProjectPath>, cx: &App) {
        self.segments.clear();
        let Some(project_path) = project_path else {
            return;
        };
        let Some(worktree) = self
            .project
            .read(cx)
            .worktree_for_id(project_path.worktree_id, cx)
        else {
            return;
        };
        self.segments.push(Segment {
            label: worktree.read(cx).root_name_str().to_string().into(),
            worktree_id: project_path.worktree_id,
            path: RelPath::empty().into(),
            is_file: false,
        });
        let mut ancestors = project_path.path.ancestors().collect::<Vec<_>>();
        ancestors.reverse();
        for ancestor in ancestors {
            if ancestor.is_empty() {
                continue;
            }
            let Some(name) = ancestor.file_name() else {
                continue;
            };
            self.segments.push(Segment {
                label: name.to_string().into(),
                worktree_id: project_path.worktree_id,
                path: ancestor.into(),
                is_file: ancestor == project_path.path.as_ref(),
            });
        }
    }

    fn update_symbols(&mut self, editor: &Entity<Editor>, cx: &App) {
        use workspace::Item as _;
        self.symbols = editor
            .read(cx)
            .breadcrumbs(cx)
            .map(|(breadcrumbs, _)| {
                breadcrumbs
                    .into_iter()
                    .skip(1)
                    .map(|breadcrumb| breadcrumb.text)
                    .collect()
            })
            .unwrap_or_default();
    }

    fn render_segment(&self, index: usize, segment: &Segment, cx: &App) -> impl IntoElement {
        // Only the two ends of the path carry an icon: the project and the file itself.
        let is_project_root = segment.path.is_empty();
        let icon = if segment.is_file {
            Some(match FileIcons::get_icon(segment.path.as_std_path(), cx) {
                Some(icon_path) => Icon::from_path(icon_path),
                None => Icon::new(IconName::File),
            })
        } else {
            is_project_root.then(|| Icon::new(IconName::Folder))
        }
        .map(|icon| {
            icon.size(IconSize::Custom(rems(16. / 15.)))
                .color(Color::Muted)
        });
        let label_color = if index + 1 == self.segments.len() && self.symbols.is_empty() {
            Color::Default
        } else {
            Color::Muted
        };
        let module_mark = is_project_root.then(|| {
            div()
                .absolute()
                .left(rems(13. / 15.))
                .bottom(rems(3. / 15.))
                .size(rems(6. / 15.))
                .rounded(px(1.))
                .bg(cx.theme().colors().text_accent)
        });
        let project = self.project.clone();
        let workspace = self.workspace.clone();
        let worktree_id = segment.worktree_id;
        let segment_path = segment.path.clone();
        let is_file = segment.is_file;
        let menu = PopoverMenu::new(("navigation-bar-segment", index))
            .anchor(Anchor::BottomLeft)
            .trigger(
                Button::new(("navigation-bar-button", index), segment.label.clone())
                    .when_some(icon, |button, icon| button.start_icon(icon))
                    .color(label_color)
                    .tooltip(Tooltip::text(if is_file {
                        "Siblings of this file"
                    } else {
                        "Contents of this folder"
                    })),
            )
            .menu(move |window, cx| {
                let directory = if is_file {
                    segment_path.parent().map(Arc::<RelPath>::from)?
                } else {
                    segment_path.clone()
                };
                let project = project.clone();
                let workspace = workspace.clone();
                Some(ContextMenu::build(window, cx, move |menu, _, cx| {
                    populate_directory_menu(menu, &project, &workspace, worktree_id, &directory, cx)
                }))
            });
        div().relative().child(menu).children(module_mark)
    }
}

fn populate_directory_menu(
    mut menu: ContextMenu,
    project: &Entity<Project>,
    workspace: &WeakEntity<Workspace>,
    worktree_id: WorktreeId,
    directory: &Arc<RelPath>,
    cx: &mut App,
) -> ContextMenu {
    let Some(worktree) = project.read(cx).worktree_for_id(worktree_id, cx) else {
        return menu;
    };
    let snapshot = worktree.read(cx).snapshot();
    let mut children = snapshot
        .child_entries(directory)
        .filter(|entry| !entry.is_ignored)
        .map(|entry| (entry.path.clone(), entry.is_dir()))
        .collect::<Vec<_>>();
    children.sort_by(|(left_path, left_is_dir), (right_path, right_is_dir)| {
        right_is_dir
            .cmp(left_is_dir)
            .then_with(|| left_path.file_name().cmp(&right_path.file_name()))
    });

    for (path, is_dir) in children {
        let Some(name) = path.file_name().map(|name| name.to_string()) else {
            continue;
        };
        if is_dir {
            let project = project.clone();
            let workspace = workspace.clone();
            menu = menu.submenu_with_icon(name, IconName::Folder, move |submenu, _, cx| {
                populate_directory_menu(submenu, &project, &workspace, worktree_id, &path, cx)
            });
        } else {
            let mut entry = ContextMenuEntry::new(name);
            entry = match FileIcons::get_icon(path.as_std_path(), cx) {
                Some(icon_path) => entry.custom_icon_path(icon_path),
                None => entry.icon(IconName::File),
            };
            let workspace = workspace.clone();
            let project_path = ProjectPath {
                worktree_id,
                path: path,
            };
            menu = menu.item(entry.handler(move |window, cx| {
                let project_path = project_path.clone();
                workspace
                    .update(cx, |workspace, cx| {
                        workspace
                            .open_path(project_path, None, true, window, cx)
                            .detach_and_log_err(cx);
                    })
                    .ok();
            }));
        }
    }
    menu
}

impl Render for NavigationBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !StatusBarSettings::get_global(cx).show_active_file || self.segments.is_empty() {
            return div().into_any_element();
        }
        let separator = || {
            Icon::new(IconName::ChevronRight)
                .size(IconSize::Custom(rems(16. / 15.)))
                .color(Color::Placeholder)
        };
        let mut row = h_flex().items_center();
        for (index, segment) in self.segments.iter().enumerate() {
            if index > 0 {
                row = row.child(separator());
            }
            row = row.child(self.render_segment(index, segment, cx));
        }
        for (index, symbol) in self.symbols.iter().enumerate() {
            let color = if index + 1 == self.symbols.len() {
                Color::Default
            } else {
                Color::Muted
            };
            row = row
                .child(separator())
                .child(Label::new(symbol.clone()).color(color));
        }
        row.into_any_element()
    }
}

impl StatusItemView for NavigationBar {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self._observe_active_editor = None;
        self.symbols.clear();
        self.update_segments(active_pane_item.and_then(|item| item.project_path(cx)), cx);
        if let Some(editor) = active_pane_item.and_then(|item| item.downcast::<Editor>()) {
            self.update_symbols(&editor, cx);
            self._observe_active_editor =
                Some(cx.observe_in(&editor, window, |this, editor, _, cx| {
                    this.update_symbols(&editor, cx);
                    cx.notify();
                }));
        }
        cx.notify();
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        Some(HideStatusItem::new(|settings| {
            settings.status_bar.get_or_insert_default().show_active_file = Some(false);
        }))
    }
}
