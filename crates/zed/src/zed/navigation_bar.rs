use std::{cell::RefCell, path::Path, rc::Rc, sync::Arc};

use editor::{Editor, EditorEvent, SelectionEffects, scroll::Autoscroll, symbol_name};
use file_icons::FileIcons;
use gpui::{
    Anchor, App, Entity, Focusable as _, ImageSource, Resource, Subscription, WeakEntity, img,
};
use language::{OutlineItem, SymbolKind};
use outline_panel::{outline_kind, symbol_icon_path};
use project::{Project, ProjectPath, WorktreeId};
use settings::Settings as _;
use text::{BufferId, ToOffset as _};
use ui::{ButtonLike, ContextMenu, ContextMenuEntry, PopoverMenu, Tooltip, prelude::*};
use util::rel_path::RelPath;
use workspace::{HideStatusItem, StatusBarSettings, StatusItemView, Workspace, item::ItemHandle};

/// How far into a declaration the words which tell its kind are looked for.
const DECLARATION_LIMIT: usize = 200;

struct Segment {
    label: SharedString,
    worktree_id: WorktreeId,
    path: Arc<RelPath>,
    is_file: bool,
}

struct SymbolSegment {
    name: SharedString,
    text: SharedString,
    kind: SymbolKind,
    buffer_id: BufferId,
    /// Where its declaration starts in the buffer.
    start: text::Anchor,
}

#[derive(Debug, PartialEq)]
enum Popup {
    FolderContents,
    SymbolsOfFile,
}

fn popup_for_path(is_file: bool, has_editor: bool) -> Popup {
    if is_file && has_editor {
        Popup::SymbolsOfFile
    } else {
        Popup::FolderContents
    }
}

/// The outline keeps no kinds, so they are told from the words of the declaration.
fn symbol_kind<T>(
    item: &OutlineItem<T>,
    parent: Option<&OutlineItem<T>>,
    after_name: &str,
) -> SymbolKind {
    let words = || {
        after_name
            .split(|character: char| !character.is_alphanumeric() && character != '_')
            .filter(|word| !word.is_empty())
    };
    let parent_is_type = parent.is_some_and(|parent| {
        matches!(
            outline_kind(parent, None),
            SymbolKind::Struct
                | SymbolKind::Class
                | SymbolKind::Interface
                | SymbolKind::Enum
                | SymbolKind::TypeParameter
        )
    });
    match outline_kind(item, parent) {
        SymbolKind::TypeParameter => match words().next() {
            Some("interface") => SymbolKind::Interface,
            Some("struct") => SymbolKind::Struct,
            _ => SymbolKind::TypeParameter,
        },
        SymbolKind::Field | SymbolKind::Variable if after_name.trim_start().starts_with('(') => {
            if parent_is_type {
                SymbolKind::Method
            } else {
                SymbolKind::Function
            }
        }
        SymbolKind::Variable if parent_is_type => SymbolKind::Field,
        SymbolKind::Function if item.text.starts_with("func (") => SymbolKind::Method,
        kind => kind,
    }
}

/// `Shape.java › Shape`: the file already names its single class.
fn repeats_file_name(symbol_name: &str, file_name: &str) -> bool {
    Path::new(file_name)
        .file_stem()
        .is_some_and(|stem| stem == symbol_name)
}

/// The indices of the items directly inside `parent`, or of the outermost ones, given the depth
/// of each item of an outline in order.
fn direct_children(depths: &[usize], parent: Option<usize>) -> Vec<usize> {
    let parent_depth = parent.and_then(|parent| depths.get(parent).copied());
    let first = parent.map_or(0, |parent| parent + 1);
    let mut child_depth = None;
    let mut children = Vec::new();
    for (index, &depth) in depths.iter().enumerate().skip(first) {
        if parent_depth.is_some_and(|parent_depth| depth <= parent_depth) {
            break;
        }
        if child_depth.is_none_or(|child_depth| depth <= child_depth) {
            child_depth = Some(depth);
            children.push(index);
        }
    }
    children
}

fn text_after_name(
    item: &OutlineItem<editor::Anchor>,
    name: &str,
    snapshot: &editor::MultiBufferSnapshot,
) -> String {
    let start = editor::ToOffset::to_offset(&item.range.start, snapshot);
    let mut declaration = String::new();
    for character in snapshot.chars_at(start) {
        if character == '{' || declaration.len() >= DECLARATION_LIMIT {
            break;
        }
        declaration.push(character);
    }
    declaration
        .split_once(name)
        .map(|(_, after_name)| after_name.to_string())
        .unwrap_or_default()
}

pub struct NavigationBar {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    segments: Vec<Segment>,
    symbols: Vec<SymbolSegment>,
    editor: Option<WeakEntity<Editor>>,
    _observe_active_editor: Option<Subscription>,
}

impl NavigationBar {
    pub fn new(workspace: &Workspace) -> Self {
        Self {
            workspace: workspace.weak_handle(),
            project: workspace.project().clone(),
            segments: Vec::new(),
            symbols: Vec::new(),
            editor: None,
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
        self.symbols.clear();
        let editor = editor.read(cx);
        let multi_buffer = editor.buffer().read(cx);
        if !multi_buffer.is_singleton() {
            return;
        }
        let Some((buffer_id, symbols)) = editor.symbols_at_cursor() else {
            return;
        };
        let snapshot = multi_buffer.snapshot(cx);
        let file_name = self
            .segments
            .last()
            .filter(|segment| segment.is_file)
            .map(|segment| segment.label.clone());
        let mut parent = None;
        for (index, item) in symbols.iter().enumerate() {
            let name = symbol_name(item);
            let repeated = index == 0
                && file_name
                    .as_ref()
                    .is_some_and(|file_name| repeats_file_name(&name, file_name));
            if let Some((start, _)) = snapshot.anchor_to_buffer_anchor(item.range.start)
                && !repeated
            {
                let after_name = text_after_name(item, &name, &snapshot);
                self.symbols.push(SymbolSegment {
                    kind: symbol_kind(item, parent, &after_name),
                    text: item.text.clone(),
                    name,
                    buffer_id,
                    start,
                });
            }
            parent = Some(item);
        }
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
        .map(|icon| icon.size(IconSize::Medium).color(Color::Muted));
        let label_color = if index + 1 == self.segments.len() && self.symbols.is_empty() {
            Color::Default
        } else {
            Color::Muted
        };
        let module_mark = is_project_root.then(|| {
            div()
                .absolute()
                .left(spec_rems(13.))
                .bottom(spec_rems(3.))
                .size(spec_rems(6.))
                .rounded(px(1.))
                .bg(cx.theme().colors().text_accent)
        });
        let project = self.project.clone();
        let workspace = self.workspace.clone();
        let editor = self.editor.clone();
        let popup = popup_for_path(segment.is_file, editor.is_some());
        let tooltip: SharedString = if segment.path.is_empty() {
            segment.label.clone()
        } else {
            segment
                .path
                .as_std_path()
                .to_string_lossy()
                .into_owned()
                .into()
        };
        let worktree_id = segment.worktree_id;
        let segment_path = segment.path.clone();
        let is_file = segment.is_file;
        let menu = PopoverMenu::new(("navigation-bar-segment", index))
            .anchor(Anchor::BottomLeft)
            .trigger(
                Button::new(("navigation-bar-button", index), segment.label.clone())
                    .when_some(icon, |button, icon| button.start_icon(icon))
                    .size(ButtonSize::Compact)
                    .color(label_color)
                    .tooltip(Tooltip::text(tooltip)),
            )
            .menu(move |window, cx| {
                if popup == Popup::SymbolsOfFile {
                    let editor = editor.as_ref()?.upgrade()?;
                    let buffer_id = editor
                        .read(cx)
                        .buffer()
                        .read(cx)
                        .as_singleton()?
                        .read(cx)
                        .remote_id();
                    return Some(symbol_menu(editor, buffer_id, None, window, cx));
                }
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

    fn render_symbol(&self, index: usize, symbol: &SymbolSegment, cx: &App) -> impl IntoElement {
        let color = if index + 1 == self.symbols.len() {
            Color::Default
        } else {
            Color::Muted
        };
        let editor = self.editor.clone();
        let buffer_id = symbol.buffer_id;
        let start = symbol.start;
        PopoverMenu::new(("navigation-bar-symbol", index))
            .anchor(Anchor::BottomLeft)
            .trigger_with_tooltip(
                ButtonLike::new(("navigation-bar-symbol-button", index)).child(
                    h_flex()
                        .gap(spec_rems(4.))
                        .child(symbol_icon(symbol.kind, cx))
                        .child(Label::new(symbol.name.clone()).color(color)),
                ),
                Tooltip::text(symbol.text.clone()),
            )
            .menu(move |window, cx| {
                let editor = editor.as_ref()?.upgrade()?;
                Some(symbol_menu(editor, buffer_id, Some(start), window, cx))
            })
    }
}

fn symbol_icon(kind: SymbolKind, cx: &App) -> impl IntoElement {
    img(ImageSource::Resource(Resource::Embedded(
        symbol_icon_path(kind, cx.theme().appearance()).into(),
    )))
    .size(IconSize::Medium.rems())
    .flex_none()
}

#[derive(Clone)]
struct SymbolChild {
    name: SharedString,
    kind: SymbolKind,
    target: text::Anchor,
}

/// The members of the symbol declared at `parent`, or the outermost symbols of the file.
fn symbol_children(
    editor: &Editor,
    buffer_id: BufferId,
    items: &[OutlineItem<text::Anchor>],
    parent: Option<text::Anchor>,
    cx: &App,
) -> Vec<SymbolChild> {
    let Some(buffer) = editor.buffer().read(cx).buffer(buffer_id) else {
        return Vec::new();
    };
    let buffer = buffer.read(cx).snapshot();
    let parent = match parent {
        Some(start) => {
            let offset = start.to_offset(&buffer);
            match items
                .iter()
                .position(|item| item.range.start.to_offset(&buffer) == offset)
            {
                Some(parent) => Some(parent),
                None => return Vec::new(),
            }
        }
        None => None,
    };
    let depths = items.iter().map(|item| item.depth).collect::<Vec<_>>();
    direct_children(&depths, parent)
        .into_iter()
        .filter_map(|index| {
            let item = items.get(index)?;
            let name = symbol_name(item);
            let start = item.range.start.to_offset(&buffer);
            let declaration = buffer
                .chars_at(start)
                .take_while(|character| *character != '{')
                .take(DECLARATION_LIMIT)
                .collect::<String>();
            let after_name = declaration
                .split_once(name.as_ref())
                .map_or("", |(_, after_name)| after_name);
            Some(SymbolChild {
                kind: symbol_kind(
                    item,
                    parent.and_then(|parent| items.get(parent)),
                    after_name,
                ),
                target: item.selection_range.start,
                name,
            })
        })
        .collect()
}

fn symbol_menu(
    editor: Entity<Editor>,
    buffer_id: BufferId,
    parent: Option<text::Anchor>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    let children: Rc<RefCell<Option<Vec<SymbolChild>>>> = Rc::default();
    let outline = editor.update(cx, |editor, cx| editor.buffer_outline_items(buffer_id, cx));
    let menu = ContextMenu::build_persistent(window, cx, {
        let children = children.clone();
        let editor = editor.downgrade();
        move |mut menu, _, _| {
            menu = menu.keep_open_on_confirm(false);
            let Some(children) = children.borrow().clone() else {
                return menu;
            };
            if children.is_empty() {
                return menu.label("Nothing here");
            }
            for child in children {
                let editor = editor.clone();
                let target = child.target;
                menu = menu.custom_entry(
                    move |_, cx| {
                        h_flex()
                            .gap(spec_rems(4.))
                            .child(symbol_icon(child.kind, cx))
                            .child(Label::new(child.name.clone()))
                            .into_any_element()
                    },
                    move |window, cx| {
                        editor
                            .update(cx, |editor, cx| {
                                go_to_symbol(editor, target, window, cx);
                            })
                            .ok();
                    },
                );
            }
            menu
        }
    });
    window
        .spawn(cx, {
            let menu = menu.downgrade();
            async move |cx| {
                let items = outline.await;
                menu.update_in(cx, |menu, window, cx| {
                    let found = symbol_children(editor.read(cx), buffer_id, &items, parent, cx);
                    *children.borrow_mut() = Some(found);
                    menu.rebuild(window, cx);
                    cx.notify();
                })
            }
        })
        .detach_and_log_err(cx);
    menu
}

fn go_to_symbol(
    editor: &mut Editor,
    target: text::Anchor,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let snapshot = editor.buffer().read(cx).snapshot(cx);
    let Some(target) = snapshot.anchor_in_buffer(target) else {
        return;
    };
    window.focus(&editor.focus_handle(cx), cx);
    editor.change_selections(
        SelectionEffects::scroll(Autoscroll::center()),
        window,
        cx,
        |selections| selections.select_anchor_ranges([target..target]),
    );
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
                .size(IconSize::Medium)
                .color(Color::Subtle)
        };
        let mut row = h_flex().px(spec_rems(4.)).items_center();
        for (index, segment) in self.segments.iter().enumerate() {
            if index > 0 {
                row = row.child(separator());
            }
            row = row.child(self.render_segment(index, segment, cx));
        }
        for (index, symbol) in self.symbols.iter().enumerate() {
            row = row
                .child(separator())
                .child(self.render_symbol(index, symbol, cx));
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
        self.editor = None;
        self.symbols.clear();
        self.update_segments(active_pane_item.and_then(|item| item.project_path(cx)), cx);
        if let Some(editor) = active_pane_item.and_then(|item| item.downcast::<Editor>()) {
            self.editor = Some(editor.downgrade());
            self.update_symbols(&editor, cx);
            self._observe_active_editor = Some(cx.subscribe_in(
                &editor,
                window,
                |this, editor, event: &EditorEvent, _, cx| {
                    if matches!(event, EditorEvent::OutlineSymbolsChanged) {
                        this.update_symbols(editor, cx);
                        cx.notify();
                    }
                },
            ));
        }
        cx.notify();
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        Some(HideStatusItem::new(|settings| {
            settings.status_bar.get_or_insert_default().show_active_file = Some(false);
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(depth: usize, text: &str) -> OutlineItem<usize> {
        OutlineItem {
            depth,
            range: 0..0,
            selection_range: 0..0,
            source_range_for_text: 0..0,
            text: text.to_string().into(),
            highlight_ranges: Vec::new(),
            name_ranges: Vec::new(),
            body_range: None,
            annotation_range: None,
        }
    }

    #[test]
    fn test_popup_of_each_part() {
        assert_eq!(popup_for_path(false, true), Popup::FolderContents);
        assert_eq!(popup_for_path(true, true), Popup::SymbolsOfFile);
        assert_eq!(popup_for_path(true, false), Popup::FolderContents);
    }

    #[test]
    fn test_symbol_kinds_from_declarations() {
        let interface = item(0, "type Shape");
        assert_eq!(
            symbol_kind(&interface, None, " interface "),
            SymbolKind::Interface
        );
        let record = item(0, "type Square");
        assert_eq!(symbol_kind(&record, None, " struct "), SymbolKind::Struct);
        assert_eq!(
            symbol_kind(&item(1, "Area"), Some(&interface), "() float64"),
            SymbolKind::Method
        );
        assert_eq!(
            symbol_kind(&item(1, "side"), Some(&record), " float64"),
            SymbolKind::Field
        );
        assert_eq!(
            symbol_kind(&item(0, "func (Square) Area"), None, "() float64"),
            SymbolKind::Method
        );
        assert_eq!(
            symbol_kind(&item(0, "fn run"), None, "()"),
            SymbolKind::Function
        );
    }

    #[test]
    fn test_children_of_a_symbol_and_of_the_file() {
        let depths = [0, 1, 2, 1, 0];
        assert_eq!(direct_children(&depths, None), [0, 4]);
        assert_eq!(direct_children(&depths, Some(0)), [1, 3]);
        assert_eq!(direct_children(&depths, Some(1)), [2]);
        assert!(direct_children(&depths, Some(4)).is_empty());
    }

    #[test]
    fn test_class_named_like_its_file_is_not_repeated() {
        assert!(repeats_file_name("Shape", "Shape.java"));
        assert!(!repeats_file_name("Shape", "shape.go"));
    }
}
