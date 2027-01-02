use crate::model::{
    CallSite, FlameRect, MethodSort, call_sites, color_slot, flame_rows, format_calls,
    format_weight, frame_location, frame_name, hottest_path, matching_frames, method_rows, share,
};
use crate::{KIND, OpenSnapshot, Profile, ProfileSpec, ToggleFocus, collect};
use collections::HashSet;
use editor::{Editor, EditorEvent, SelectionEffects};
use gpui::{
    Action, App, AsyncWindowContext, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, Hsla, PathPromptOptions, Pixels, ScrollStrategy, Subscription, Task,
    TaskExt as _, UniformListScrollHandle, WeakEntity, Window, px, relative, uniform_list,
};
use language::Point;
use run_tool::show_message;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use ui::{
    ContextMenu, IconButton, IconButtonShape, ListItem, ListItemSpacing, Tooltip, prelude::*,
    right_click_menu,
};
use util::ResultExt as _;
use workspace::{
    OpenOptions, Workspace,
    dock::{
        DockPosition, Panel, PanelEvent, tool_window_empty_link, tool_window_empty_links,
        tool_window_empty_state, tool_window_empty_text,
    },
};

/// Snapshots kept to choose from.
const MAX_SNAPSHOTS: usize = 5;
/// The narrowest frame of the flame graph, as a share of its width. It also bounds the
/// elements of a row.
const MINIMUM_FRAME_WIDTH: f64 = 0.002;
/// Frames narrower than this share of the width show no name.
const MINIMUM_LABEL_WIDTH: f32 = 0.02;
const FLAME_ROW_HEIGHT: Pixels = px(18.);
const NUMBER_COLUMN_WIDTH: Pixels = px(120.);
/// Callers or callees listed for a method.
const MAX_CALL_SITES: usize = 50;
const ESTIMATED_TREE: &str = "cProfile records callers and callees, not whole stacks: the flame \
    graph and call tree are estimated from them. The method list is exact.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    FlameGraph,
    CallTree,
    MethodList,
}

struct Snapshot {
    id: usize,
    name: String,
    profile: Rc<Profile>,
    zoom: u32,
    /// The root first.
    flame: Vec<Vec<FlameRect>>,
    /// Root of the shown subtree of the call tree; the whole tree when `None`.
    subtree: Option<u32>,
    expanded: HashSet<u32>,
    /// Nodes of the visible rows of the call tree, with their depths.
    tree_rows: Vec<(u32, usize)>,
    selected_node: Option<u32>,
    method_rows: Vec<usize>,
    selected_method: Option<u32>,
    call_sites: (Vec<CallSite>, Vec<CallSite>),
}

impl Snapshot {
    fn new(id: usize, name: String, profile: Profile, query: &str, sort: MethodSort) -> Self {
        let first = profile
            .nodes
            .first()
            .and_then(|root| root.children.first().copied());
        let mut this = Self {
            id,
            name,
            zoom: 0,
            flame: flame_rows(&profile, 0, MINIMUM_FRAME_WIDTH),
            subtree: None,
            expanded: hottest_path(&profile, first).into_iter().collect(),
            tree_rows: Vec::new(),
            selected_node: None,
            method_rows: method_rows(&profile, query, sort),
            selected_method: None,
            call_sites: Default::default(),
            profile: Rc::new(profile),
        };
        this.update_tree_rows();
        this
    }

    fn update_tree_rows(&mut self) {
        let nodes = &self.profile.nodes;
        let children = |node: u32| {
            nodes
                .get(node as usize)
                .map_or(&[][..], |node| node.children.as_slice())
        };
        let mut stack: Vec<(u32, usize)> = match self.subtree {
            Some(node) => vec![(node, 0)],
            None => children(0).iter().rev().map(|node| (*node, 0)).collect(),
        };
        self.tree_rows.clear();
        while let Some((node, depth)) = stack.pop() {
            self.tree_rows.push((node, depth));
            if self.expanded.contains(&node) {
                stack.extend(children(node).iter().rev().map(|child| (*child, depth + 1)));
            }
        }
    }

    fn frame_of(&self, node: u32) -> u32 {
        self.profile
            .nodes
            .get(node as usize)
            .map_or(0, |node| node.frame)
    }

    fn select_method(&mut self, frame: u32) {
        self.selected_method = Some(frame);
        self.call_sites = call_sites(&self.profile, frame);
    }
}

pub struct ProfilerPanel {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    /// Newest first.
    snapshots: Vec<Snapshot>,
    active_snapshot: Option<usize>,
    next_snapshot_id: usize,
    view: View,
    method_sort: MethodSort,
    search: Entity<Editor>,
    query: String,
    flame_scroll: UniformListScrollHandle,
    tree_scroll: UniformListScrollHandle,
    method_scroll: UniformListScrollHandle,
    /// The dock shows the button of this tool window once it has been used.
    used: bool,
    _search_subscription: Subscription,
}

impl ProfilerPanel {
    pub fn load(
        workspace: WeakEntity<Workspace>,
        cx: AsyncWindowContext,
    ) -> Task<anyhow::Result<Entity<Self>>> {
        cx.spawn(async move |cx| {
            workspace.update_in(cx, |workspace, window, cx| {
                let workspace = workspace.weak_handle();
                cx.new(|cx| Self::new(workspace, window, cx))
            })
        })
    }

    fn new(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Search frames", window, cx);
            editor
        });
        let subscription = cx.subscribe(&search, |this, search, event, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.query = search.read(cx).text(cx);
                this.update_methods(cx);
            }
        });
        Self {
            workspace,
            focus_handle: cx.focus_handle(),
            snapshots: Vec::new(),
            active_snapshot: None,
            next_snapshot_id: 0,
            view: View::FlameGraph,
            method_sort: MethodSort::OwnTime,
            search,
            query: String::new(),
            flame_scroll: UniformListScrollHandle::new(),
            tree_scroll: UniformListScrollHandle::new(),
            method_scroll: UniformListScrollHandle::new(),
            used: false,
            _search_subscription: subscription,
        }
    }

    fn snapshot(&self) -> Option<&Snapshot> {
        let id = self.active_snapshot?;
        self.snapshots.iter().find(|snapshot| snapshot.id == id)
    }

    fn snapshot_mut(&mut self) -> Option<&mut Snapshot> {
        let id = self.active_snapshot?;
        self.snapshots.iter_mut().find(|snapshot| snapshot.id == id)
    }

    pub fn add_snapshot(&mut self, name: String, profile: Profile, cx: &mut Context<Self>) {
        let id = self.next_snapshot_id;
        self.next_snapshot_id += 1;
        let snapshot = Snapshot::new(id, name, profile, &self.query, self.method_sort);
        self.snapshots.insert(0, snapshot);
        self.snapshots.truncate(MAX_SNAPSHOTS);
        self.used = true;
        self.select_snapshot(id, cx);
    }

    fn select_snapshot(&mut self, id: usize, cx: &mut Context<Self>) {
        self.active_snapshot = Some(id);
        self.update_methods(cx);
        self.show_flame_root();
    }

    fn close_snapshot(&mut self, id: usize, cx: &mut Context<Self>) {
        self.snapshots.retain(|snapshot| snapshot.id != id);
        if self.active_snapshot == Some(id) {
            match self.snapshots.first().map(|snapshot| snapshot.id) {
                Some(id) => self.select_snapshot(id, cx),
                None => self.active_snapshot = None,
            }
        }
        cx.notify();
    }

    fn update_methods(&mut self, cx: &mut Context<Self>) {
        let query = self.query.clone();
        let sort = self.method_sort;
        if let Some(snapshot) = self.snapshot_mut() {
            snapshot.method_rows = method_rows(&snapshot.profile, &query, sort);
        }
        cx.notify();
    }

    fn sort_methods(&mut self, sort: MethodSort, cx: &mut Context<Self>) {
        self.method_sort = sort;
        self.update_methods(cx);
        self.method_scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn show_view(&mut self, view: View, cx: &mut Context<Self>) {
        self.view = view;
        cx.notify();
    }

    /// The root is at the bottom, so that is where a new graph starts.
    fn show_flame_root(&self) {
        if let Some(last) = self
            .snapshot()
            .and_then(|snapshot| snapshot.flame.len().checked_sub(1))
        {
            self.flame_scroll
                .scroll_to_item(last, ScrollStrategy::Bottom);
        }
    }

    fn zoom(&mut self, node: u32, cx: &mut Context<Self>) {
        if let Some(snapshot) = self.snapshot_mut() {
            snapshot.zoom = node;
            snapshot.flame = flame_rows(&snapshot.profile, node, MINIMUM_FRAME_WIDTH);
        }
        self.show_flame_root();
        cx.notify();
    }

    fn toggle_node(&mut self, node: u32, cx: &mut Context<Self>) {
        if let Some(snapshot) = self.snapshot_mut() {
            snapshot.selected_node = Some(node);
            if !snapshot.expanded.remove(&node) {
                snapshot.expanded.insert(node);
            }
            snapshot.update_tree_rows();
        }
        cx.notify();
    }

    fn focus_subtree(&mut self, node: Option<u32>, cx: &mut Context<Self>) {
        if let Some(snapshot) = self.snapshot_mut() {
            snapshot.subtree = node;
            snapshot
                .expanded
                .extend(hottest_path(&snapshot.profile, node));
            snapshot.update_tree_rows();
        }
        self.tree_scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn select_method(&mut self, frame: u32, window: &mut Window, cx: &mut Context<Self>) {
        let position = |snapshot: &Snapshot| {
            snapshot.method_rows.iter().position(|row| {
                snapshot
                    .profile
                    .methods
                    .get(*row)
                    .is_some_and(|method| method.frame == frame)
            })
        };
        if self.snapshot().and_then(position).is_none() && !self.query.is_empty() {
            // The search hides a caller or callee that was picked.
            self.query.clear();
            self.search
                .update(cx, |search, cx| search.set_text("", window, cx));
            self.update_methods(cx);
        }
        if let Some(snapshot) = self.snapshot_mut() {
            snapshot.select_method(frame);
        }
        if let Some(row) = self.snapshot().and_then(position) {
            self.method_scroll
                .scroll_to_item(row, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn open_frame(&self, frame: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, line)) = self
            .snapshot()
            .and_then(|snapshot| snapshot.profile.frames.get(frame as usize))
            .and_then(|frame| Some((frame.file.clone()?, frame.line)))
        else {
            return;
        };
        let Some(opened) = self
            .workspace
            .update(cx, |workspace, cx| {
                workspace.open_abs_path(path, OpenOptions::default(), window, cx)
            })
            .log_err()
        else {
            return;
        };
        cx.spawn_in(window, async move |_, cx| {
            let item = opened.await?;
            if let (Some(line), Some(editor)) = (line, item.downcast::<Editor>()) {
                editor.update_in(cx, |editor, window, cx| {
                    let last_row = editor.buffer().read(cx).snapshot(cx).max_point().row;
                    let point = Point::new(line.min(last_row), 0);
                    editor.change_selections(
                        SelectionEffects::scroll(editor::scroll::Autoscroll::center()),
                        window,
                        cx,
                        |selections| selections.select_ranges([point..point]),
                    );
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub fn choose_snapshot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open Profile".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = paths.await??.and_then(|paths| paths.into_iter().next()) else {
                return anyhow::Ok(());
            };
            this.update_in(cx, |this, window, cx| this.open_file(path, window, cx))?;
            Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn open_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        if !workspace.read(cx).project().read(cx).is_local() {
            workspace.update(cx, |workspace, cx| {
                let message = "Profiles can be opened in local projects only.";
                show_message(workspace, KIND, message.to_string(), cx);
            });
            return;
        }
        let root = run_tool::project_root(workspace.read(cx), None, cx);
        let name = path.file_name().map_or_else(
            || path.to_string_lossy().into_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
        let profile =
            cx.background_spawn(async move { collect(&ProfileSpec::SnapshotFile { path, root }) });
        let workspace = workspace.downgrade();
        cx.spawn_in(window, async move |this, cx| match profile.await {
            Ok(profile) => {
                this.update(cx, |this, cx| this.add_snapshot(name, profile, cx))?;
                workspace.update_in(cx, |workspace, window, cx| {
                    workspace.open_panel::<Self>(window, cx);
                })
            }
            Err(error) => workspace.update(cx, |workspace, cx| {
                show_message(workspace, KIND, error.to_string(), cx);
            }),
        })
        .detach_and_log_err(cx);
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .flex_none()
            .w_full()
            .h(spec_rems(41.))
            .px_1()
            .gap_0p5()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(
                h_flex()
                    .id("profiler-snapshots")
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .overflow_x_scroll()
                    .children(self.snapshots.iter().map(|snapshot| {
                        let id = snapshot.id;
                        h_flex()
                            .id(("profiler-snapshot", id))
                            .flex_none()
                            .px_1p5()
                            .gap_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .when(self.active_snapshot == Some(id), |this| {
                                this.bg(cx.theme().colors().element_selected)
                            })
                            .tooltip(Tooltip::text(snapshot.profile.profiler.clone()))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.select_snapshot(id, cx);
                            }))
                            .child(Label::new(snapshot.name.clone()).size(LabelSize::Small))
                            .child(
                                IconButton::new(("close-profiler-snapshot", id), IconName::Close)
                                    .icon_size(IconSize::XSmall)
                                    .shape(IconButtonShape::Square)
                                    .aria_label("Close")
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.close_snapshot(id, cx);
                                    })),
                            )
                    })),
            )
            .child(
                IconButton::new("open-profile", IconName::FolderOpen)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Open Profile…"))
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenSnapshot), cx)),
            )
    }

    fn render_toolbar(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let view_tab = |id: &'static str, label: &'static str, view: View| {
            h_flex()
                .id(id)
                .flex_none()
                .px_1p5()
                .rounded_sm()
                .cursor_pointer()
                .when(self.view == view, |this| {
                    this.bg(cx.theme().colors().element_selected)
                })
                .child(Label::new(label).size(LabelSize::Small))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.show_view(view, cx)))
        };
        h_flex()
            .flex_none()
            .w_full()
            .px_1()
            .py_0p5()
            .gap_1()
            .child(view_tab("flame-graph", "Flame Graph", View::FlameGraph))
            .child(view_tab("call-tree", "Call Tree", View::CallTree))
            .child(view_tab("method-list", "Method List", View::MethodList))
            .child(
                Label::new(format!(
                    "{} · {}",
                    snapshot.profile.profiler,
                    format_weight(snapshot.profile.total)
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
            .when(self.view != View::CallTree, |this| {
                this.child(
                    div()
                        .flex_1()
                        .min_w(px(100.))
                        .px_1()
                        .border_1()
                        .rounded_sm()
                        .border_color(cx.theme().colors().border)
                        .child(self.search.clone()),
                )
            })
    }

    fn render_reset(
        &self,
        id: &'static str,
        button: &'static str,
        text: String,
        reset: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .flex_none()
            .px_1()
            .gap_1()
            .child(
                IconButton::new(id, IconName::Close)
                    .icon_size(IconSize::XSmall)
                    .tooltip(Tooltip::text(button))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| reset(this, cx))),
            )
            .child(
                Label::new(text)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .truncate(),
            )
    }

    fn render_flame_graph(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .flex_1()
            .min_h_0()
            .when(snapshot.zoom != 0, |this| {
                let name = frame_name(&snapshot.profile, snapshot.frame_of(snapshot.zoom));
                this.child(self.render_reset(
                    "reset-zoom",
                    "Reset Zoom",
                    format!("Zoomed into {name}"),
                    |this, cx| this.zoom(0, cx),
                    cx,
                ))
            })
            .child(
                uniform_list(
                    "flame-graph-rows",
                    snapshot.flame.len(),
                    cx.processor(|this, range, _, cx| this.render_flame_rows(range, cx)),
                )
                .flex_1()
                .min_h_0()
                .track_scroll(&self.flame_scroll),
            )
    }

    fn render_flame_rows(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(snapshot) = self.snapshot() else {
            return Vec::new();
        };
        let profile = &snapshot.profile;
        let matches = matching_frames(profile, &self.query);
        let accents = cx.theme().accents();
        let text = cx.theme().colors().text;
        range
            .filter_map(|row| {
                // Row 0 is the deepest call: the graph grows upwards from its root.
                let depth = snapshot.flame.len().checked_sub(row + 1)?;
                let rects = snapshot.flame.get(depth)?;
                let elements = rects.iter().filter_map(|rect| {
                    let node = rect.node;
                    let data = profile.nodes.get(node as usize)?;
                    let frame = data.frame;
                    let name = frame_name(profile, frame);
                    let label = if node == 0 {
                        format!("all ({})", format_weight(profile.total))
                    } else {
                        name.to_string()
                    };
                    let color: Hsla = accents.color_for_index(color_slot(name, 4)).opacity(
                        match matches.as_ref().map(|matches| matches.contains(&frame)) {
                            None => 0.35,
                            Some(true) => 0.7,
                            Some(false) => 0.1,
                        },
                    );
                    let location = frame_location(profile, frame)
                        .map(|location| format!(" ({location})"))
                        .unwrap_or_default();
                    let title = format!("{name}{location}");
                    let details = format!(
                        "Total: {} ({}) · Self: {}",
                        format_weight(data.total),
                        share(data.total, profile.total),
                        format_weight(data.self_weight)
                    );
                    Some(
                        div()
                            .id(("flame-frame", node as usize))
                            .absolute()
                            .left(relative(rect.x))
                            .w(relative(rect.width))
                            .h(FLAME_ROW_HEIGHT - px(1.))
                            .overflow_hidden()
                            .border_r_1()
                            .border_color(cx.theme().colors().panel_background)
                            .bg(color)
                            .cursor_pointer()
                            .when(rect.width >= MINIMUM_LABEL_WIDTH, |this| {
                                this.px_0p5()
                                    .text_xs()
                                    .text_color(text)
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(label)
                            })
                            .tooltip(move |_, cx| {
                                Tooltip::with_meta(title.clone(), None, details.clone(), cx)
                            })
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                if event.click_count() > 1 {
                                    this.open_frame(frame, window, cx);
                                } else {
                                    this.zoom(node, cx);
                                }
                            })),
                    )
                });
                Some(
                    div()
                        .relative()
                        .w_full()
                        .h(FLAME_ROW_HEIGHT)
                        .children(elements)
                        .into_any_element(),
                )
            })
            .collect()
    }

    fn render_call_tree(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .flex_1()
            .min_h_0()
            .when_some(snapshot.subtree, |this, node| {
                let name = frame_name(&snapshot.profile, snapshot.frame_of(node));
                this.child(self.render_reset(
                    "reset-focus",
                    "Reset Focus",
                    format!("Focused on {name}"),
                    |this, cx| this.focus_subtree(None, cx),
                    cx,
                ))
            })
            .child(
                uniform_list(
                    "call-tree-rows",
                    snapshot.tree_rows.len(),
                    cx.processor(|this, range, _, cx| this.render_tree_rows(range, cx)),
                )
                .flex_1()
                .min_h_0()
                .track_scroll(&self.tree_scroll),
            )
    }

    fn render_tree_rows(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(snapshot) = self.snapshot() else {
            return Vec::new();
        };
        let profile = &snapshot.profile;
        let panel = cx.weak_entity();
        range
            .filter_map(|index| {
                let (node, depth) = *snapshot.tree_rows.get(index)?;
                let data = profile.nodes.get(node as usize)?;
                let frame = data.frame;
                let expandable = !data.children.is_empty();
                let mut weight = format_weight(data.total);
                if data.self_weight > 0. {
                    weight = format!("{weight} · self {}", format_weight(data.self_weight));
                }
                let item = ListItem::new(("call-tree-item", index))
                    .spacing(ListItemSpacing::Dense)
                    .indent_level(depth)
                    .indent_step_size(px(12.))
                    .toggle_state(snapshot.selected_node == Some(node))
                    .when(expandable, |this| {
                        this.toggle(snapshot.expanded.contains(&node))
                    })
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() > 1 {
                            // Undoes the toggle of the first click.
                            this.toggle_node(node, cx);
                            this.open_frame(frame, window, cx);
                        } else {
                            this.toggle_node(node, cx);
                        }
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .child(
                                Label::new(share(data.total, profile.total))
                                    .size(LabelSize::Small)
                                    .weight(FontWeight::MEDIUM),
                            )
                            .child(self.render_frame_name(profile, frame))
                            .child(
                                Label::new(weight)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            ),
                    );
                let panel = panel.clone();
                Some(
                    right_click_menu(("call-tree-menu", index))
                        .trigger(move |_, _, _| item)
                        .menu(move |window, cx| {
                            let panel = panel.clone();
                            ContextMenu::build(window, cx, move |menu, _, _| {
                                menu.entry("Focus on Subtree", None, move |_, cx| {
                                    panel
                                        .update(cx, |panel, cx| panel.focus_subtree(Some(node), cx))
                                        .log_err();
                                })
                            })
                        })
                        .into_any_element(),
                )
            })
            .collect()
    }

    fn render_frame_name(&self, profile: &Profile, frame: u32) -> impl IntoElement + use<> {
        h_flex()
            .flex_1()
            .min_w_0()
            .gap_1p5()
            .overflow_hidden()
            .child(
                Label::new(frame_name(profile, frame).to_string())
                    .size(LabelSize::Small)
                    .truncate(),
            )
            .children(frame_location(profile, frame).map(|location| {
                Label::new(location)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
            }))
    }

    fn render_method_list(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let counted = has_calls(&snapshot.profile);
        let header = |id: &'static str, label: &'static str, sort: MethodSort| {
            h_flex()
                .id(id)
                .cursor_pointer()
                .map(|this| {
                    if sort == MethodSort::Name {
                        this.flex_1().min_w_0()
                    } else {
                        this.flex_none().w(NUMBER_COLUMN_WIDTH).justify_end()
                    }
                })
                .child(Label::new(label).size(LabelSize::XSmall).color(
                    if self.method_sort == sort {
                        Color::Accent
                    } else {
                        Color::Muted
                    },
                ))
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.sort_methods(sort, cx)),
                )
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .px_2()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(header("sort-method", "Method", MethodSort::Name))
                    .child(header("sort-self", "Self", MethodSort::OwnTime))
                    .child(header("sort-total", "Total", MethodSort::Total))
                    .when(counted, |this| {
                        this.child(header("sort-calls", "Calls", MethodSort::Calls))
                    }),
            )
            .child(
                uniform_list(
                    "method-rows",
                    snapshot.method_rows.len(),
                    cx.processor(|this, range, _, cx| this.render_method_rows(range, cx)),
                )
                .flex_1()
                .min_h_0()
                .track_scroll(&self.method_scroll),
            )
            .when(snapshot.selected_method.is_some(), |this| {
                let (callers, callees) = &snapshot.call_sites;
                this.child(
                    h_flex()
                        .flex_none()
                        .items_start()
                        .w_full()
                        .h(px(140.))
                        .border_t_1()
                        .border_color(cx.theme().colors().border)
                        .child(self.render_call_sites("Callers", snapshot, callers, cx))
                        .child(self.render_call_sites("Callees", snapshot, callees, cx)),
                )
            })
    }

    fn render_method_rows(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<ListItem> {
        let Some(snapshot) = self.snapshot() else {
            return Vec::new();
        };
        let profile = &snapshot.profile;
        let counted = has_calls(profile);
        let number = |text: String| {
            h_flex()
                .flex_none()
                .w(NUMBER_COLUMN_WIDTH)
                .justify_end()
                .child(Label::new(text).size(LabelSize::Small))
        };
        let weight = |weight| {
            number(format!(
                "{} {}",
                format_weight(weight),
                share(weight, profile.total)
            ))
        };
        range
            .filter_map(|index| {
                let method = profile.methods.get(*snapshot.method_rows.get(index)?)?;
                let frame = method.frame;
                let calls = method
                    .calls
                    .map(|calls| format_calls(calls, method.primitive_calls))
                    .unwrap_or_default();
                Some(
                    ListItem::new(("method", index))
                        .spacing(ListItemSpacing::Dense)
                        .toggle_state(snapshot.selected_method == Some(frame))
                        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                            if event.click_count() > 1 {
                                this.open_frame(frame, window, cx);
                            } else {
                                this.select_method(frame, window, cx);
                            }
                        }))
                        .child(
                            h_flex()
                                .w_full()
                                .child(self.render_frame_name(profile, frame))
                                .child(weight(method.self_weight))
                                .child(weight(method.total))
                                .when(counted, |this| this.child(number(calls))),
                        ),
                )
            })
            .collect()
    }

    fn render_call_sites(
        &self,
        title: &'static str,
        snapshot: &Snapshot,
        sites: &[CallSite],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let profile = &snapshot.profile;
        v_flex()
            .id(title)
            .flex_1()
            .min_w_0()
            .h_full()
            .px_1()
            .overflow_y_scroll()
            .child(
                Label::new(title)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .when(sites.is_empty(), |this| {
                this.child(
                    Label::new("None")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            })
            .children(sites.iter().take(MAX_CALL_SITES).map(|site| {
                let frame = site.frame;
                let calls = site
                    .calls
                    .map(|(calls, primitive)| {
                        format!(" · {} calls", format_calls(calls, Some(primitive)))
                    })
                    .unwrap_or_default();
                ListItem::new((title, frame as usize))
                    .spacing(ListItemSpacing::Dense)
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() > 1 {
                            this.open_frame(frame, window, cx);
                        } else {
                            this.select_method(frame, window, cx);
                        }
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1()
                            .child(self.render_frame_name(profile, frame))
                            .child(
                                Label::new(format!("{}{calls}", format_weight(site.total)))
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            ),
                    )
            }))
    }

    fn render_empty(&self, cx: &App) -> impl IntoElement + use<> {
        tool_window_empty_state("No profiler snapshots")
            .child(tool_window_empty_text(
                "Choose Profile in the gutter or in the More Actions menu of the toolbar to \
                 see where a run spends its time.",
            ))
            .child(
                tool_window_empty_links().child(
                    tool_window_empty_link(
                        "open-profile-link",
                        "Open a profile…",
                        Some(&OpenSnapshot),
                        cx,
                    )
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenSnapshot), cx)),
                ),
            )
    }
}

fn has_calls(profile: &Profile) -> bool {
    profile
        .methods
        .first()
        .is_some_and(|method| method.calls.is_some())
}

impl EventEmitter<PanelEvent> for ProfilerPanel {}

impl Focusable for ProfilerPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ProfilerPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.snapshot() {
            None => self.render_empty(cx).into_any_element(),
            Some(snapshot) => v_flex()
                .flex_1()
                .min_h_0()
                .child(self.render_toolbar(snapshot, cx))
                .when(!snapshot.profile.calls.is_empty(), |this| {
                    this.child(
                        div().px_2().py_0p5().child(
                            Label::new(ESTIMATED_TREE)
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        ),
                    )
                })
                .child(match self.view {
                    View::FlameGraph => self.render_flame_graph(snapshot, cx).into_any_element(),
                    View::CallTree => self.render_call_tree(snapshot, cx).into_any_element(),
                    View::MethodList => self.render_method_list(snapshot, cx).into_any_element(),
                })
                .into_any_element(),
        };
        v_flex()
            .key_context("ProfilerPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(self.render_tabs(cx))
            .child(content)
    }
}

impl Panel for ProfilerPanel {
    fn persistent_name() -> &'static str {
        "ProfilerPanel"
    }

    fn panel_key() -> &'static str {
        "profiler_panel"
    }

    fn tool_window() -> workspace::dock::ToolWindow {
        workspace::dock::ToolWindow::new("Profiler", IconName::Profiler, 25.).on_use()
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Bottom
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position == DockPosition::Bottom
    }

    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(320.)
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if active && !self.used {
            self.used = true;
            cx.notify();
        }
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        self.used.then_some(IconName::Profiler)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Profiler")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        17
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::{node, sample};
    use gpui::{TestAppContext, VisualTestContext};
    use project::{FakeFs, Project};
    use util::path;
    use workspace::MultiWorkspace;

    async fn panel(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Workspace>,
        Entity<ProfilerPanel>,
        &mut VisualTestContext,
    ) {
        cx.update(|cx| {
            let app_state = workspace::AppState::test(cx);
            workspace::init(app_state, cx);
            editor::init(cx);
            crate::init(cx);
        });
        let file_system = FakeFs::new(cx.executor());
        file_system
            .insert_tree(
                path!("/project"),
                serde_json::json!({"app.js": "one\ntwo\nthree\nfour"}),
            )
            .await;
        let project = Project::test(file_system, [path!("/project").as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            let weak_workspace = workspace.weak_handle();
            let panel = cx.new(|cx| ProfilerPanel::new(weak_workspace, window, cx));
            workspace.add_panel(panel.clone(), window, cx);
            workspace.open_panel::<ProfilerPanel>(window, cx);
            panel
        });
        cx.run_until_parked();
        (workspace, panel, cx)
    }

    fn tree(panel: &ProfilerPanel) -> Vec<String> {
        let snapshot = panel.snapshot().unwrap();
        snapshot
            .tree_rows
            .iter()
            .map(|(node, depth)| {
                let name = frame_name(&snapshot.profile, snapshot.frame_of(*node));
                format!("{}{name}", "  ".repeat(*depth))
            })
            .collect()
    }

    fn methods(panel: &ProfilerPanel) -> Vec<String> {
        let snapshot = panel.snapshot().unwrap();
        snapshot
            .method_rows
            .iter()
            .map(|row| {
                let frame = snapshot.profile.methods[*row].frame;
                frame_name(&snapshot.profile, frame).to_string()
            })
            .collect()
    }

    #[gpui::test]
    async fn every_view_renders_and_zooms(cx: &mut TestAppContext) {
        let (_, panel, cx) = panel(cx).await;
        let work = node(&sample(), "work");
        panel.update(cx, |panel, cx| {
            panel.add_snapshot("run".into(), sample(), cx)
        });
        cx.run_until_parked();
        panel.update(cx, |panel, cx| {
            assert_eq!(panel.snapshot().unwrap().flame.len(), 5);
            panel.zoom(work, cx);
            assert_eq!(panel.snapshot().unwrap().flame[2].len(), 1);
        });
        cx.run_until_parked();
        panel.update(cx, |panel, cx| {
            panel.zoom(0, cx);
            assert_eq!(panel.snapshot().unwrap().flame[2].len(), 2);
            panel.show_view(View::CallTree, cx);
        });
        cx.run_until_parked();
        panel.update_in(cx, |panel, window, cx| {
            panel.show_view(View::MethodList, cx);
            panel.select_method(1, window, cx);
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn the_call_tree_opens_the_hottest_path_and_focuses(cx: &mut TestAppContext) {
        let (_, panel, cx) = panel(cx).await;
        let work = node(&sample(), "work");
        panel.update(cx, |panel, cx| {
            panel.add_snapshot("run".into(), sample(), cx);
            let whole = ["main", "  work", "    fib", "      fib", "  idle"];
            assert_eq!(tree(panel), whole);
            panel.focus_subtree(Some(work), cx);
            assert_eq!(tree(panel), ["work", "  fib", "    fib"]);
            panel.toggle_node(work, cx);
            assert_eq!(tree(panel), ["work"]);
            panel.toggle_node(work, cx);
            panel.focus_subtree(None, cx);
            assert_eq!(tree(panel), whole);
        });
    }

    #[gpui::test]
    async fn searching_filters_methods_until_a_hidden_one_is_picked(cx: &mut TestAppContext) {
        let (_, panel, cx) = panel(cx).await;
        panel.update(cx, |panel, cx| {
            panel.add_snapshot("run".into(), sample(), cx)
        });
        let search = panel.read_with(cx, |panel, _| panel.search.clone());
        search.update_in(cx, |search, window, cx| search.set_text("fib", window, cx));
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| assert_eq!(methods(panel), ["fib"]));
        let work = {
            let profile = sample();
            profile.nodes[node(&profile, "work") as usize].frame
        };
        panel.update_in(cx, |panel, window, cx| {
            panel.select_method(work, window, cx)
        });
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            assert!(panel.query.is_empty());
            assert!(methods(panel).len() > 1);
            assert_eq!(panel.snapshot().unwrap().call_sites.0.len(), 1);
        });
    }

    #[gpui::test]
    async fn frames_open_their_source_line(cx: &mut TestAppContext) {
        let (workspace, panel, cx) = panel(cx).await;
        let mut profile = sample();
        profile.frames[1].file = Some(path!("/project/app.js").into());
        profile.frames[1].line = Some(2);
        panel.update_in(cx, |panel, window, cx| {
            panel.add_snapshot("run".into(), profile, cx);
            panel.open_frame(1, window, cx);
        });
        cx.run_until_parked();
        let editor = workspace
            .read_with(cx, |workspace, cx| workspace.active_item_as::<Editor>(cx))
            .expect("the source is open");
        let row = editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor.selections.newest::<Point>(&snapshot).head().row
        });
        assert_eq!(row, 2);
    }

    #[gpui::test]
    async fn a_few_snapshots_are_kept(cx: &mut TestAppContext) {
        let (_, panel, cx) = panel(cx).await;
        panel.update(cx, |panel, cx| {
            for index in 0..=MAX_SNAPSHOTS {
                panel.add_snapshot(format!("run {index}"), sample(), cx);
            }
            assert_eq!(panel.snapshots.len(), MAX_SNAPSHOTS);
            let newest = panel.snapshots[0].id;
            panel.close_snapshot(newest, cx);
            assert_eq!(panel.snapshot().unwrap().name, "run 4");
        });
    }
}
