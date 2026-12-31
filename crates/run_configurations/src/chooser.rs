use std::collections::HashSet;

use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    IntoElement, KeyDownEvent, ParentElement, Render, ScrollHandle, SharedString, Styled,
    Subscription, Window, div, prelude::*, px,
};
use menu::{Cancel, Confirm, SelectNext, SelectPrevious};
use theme::ActiveTheme;
use ui::{
    ButtonCommon, Clickable, Color, ElevationIndex, HighlightedLabel, Icon, IconButton, IconName,
    IconSize, Label, LabelCommon, LabelSize, Tooltip, h_flex, v_flex,
};
use ui_input::{ErasedEditorEvent, InputField};
use util::ResultExt;

use crate::icons::config_icon;
use crate::model::RunConfigurationType;

const ROW_HEIGHT: f32 = 24.;
const SEPARATOR_HEIGHT: f32 = 9.;
const ROW_MENU_HEIGHT: f32 = 32.;
const ROW_MENU_MARGIN: f32 = 4.;
const MAX_VISIBLE_ROWS: usize = 14;
const MIN_WIDTH: f32 = 310.;
const MAX_WIDTH: f32 = 500.;
const ROW_CHROME_WIDTH: f32 = 160.;
const ESTIMATED_CHAR_WIDTH: f32 = 7.2;
const MAX_RECENT: usize = 5;
const LIST_INSET: f32 = 6.;
const POPUP_RADIUS: f32 = 10.;
const ROW_RADIUS: f32 = 4.;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChooserEntry {
    pub label: SharedString,
    pub display_label: SharedString,
    pub config_type: RunConfigurationType,
    pub command: Option<SharedString>,
    pub debuggable: bool,
    pub running: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChooserAction {
    Select(SharedString),
    Run(SharedString),
    Debug(SharedString),
    Rerun(SharedString),
    Stop(SharedString),
    Edit(Option<SharedString>),
    TogglePin(SharedString),
}

#[derive(Clone, Debug, Default)]
pub struct ChooserState {
    pub entries: Vec<ChooserEntry>,
    pub selected: Option<SharedString>,
    pub pinned: Vec<SharedString>,
    pub recent: Vec<SharedString>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum GroupId {
    Pinned,
    Recent,
    Kind(RunConfigurationType),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ChooserRow {
    Section {
        label: &'static str,
        group: GroupId,
        collapsed: bool,
        count: usize,
    },
    Separator,
    Config {
        entry: ChooserEntry,
        highlight_indices: Vec<usize>,
        is_pinned: bool,
    },
    All {
        count: usize,
        expanded: bool,
    },
    Edit,
}

impl ChooserRow {
    fn is_selectable(&self) -> bool {
        !matches!(self, Self::Section { .. } | Self::Separator)
    }

    fn height(&self) -> f32 {
        match self {
            Self::Separator => SEPARATOR_HEIGHT,
            _ => ROW_HEIGHT,
        }
    }
}

pub struct RunConfigChooser {
    state: ChooserState,
    search_input: Entity<InputField>,
    query: String,
    active_index: usize,
    all_expanded: bool,
    collapsed_groups: HashSet<GroupId>,
    open_menu_label: Option<SharedString>,
    scroll_handle: ScrollHandle,
    width: f32,
    on_action: Box<dyn FnMut(ChooserAction, &mut Window, &mut App) + 'static>,
    _subscription: Subscription,
}

impl EventEmitter<DismissEvent> for RunConfigChooser {}

impl Focusable for RunConfigChooser {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search_input.focus_handle(cx)
    }
}

impl RunConfigChooser {
    pub fn new(
        state: ChooserState,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_action: impl FnMut(ChooserAction, &mut Window, &mut App) + 'static,
    ) -> Self {
        let search_input = cx.new(|cx| {
            InputField::new(window, cx, "Search configurations")
                .start_icon(IconName::MagnifyingGlass)
        });
        let width = chooser_width(&state.entries);
        let input_weak = search_input.downgrade();
        let entity = cx.weak_entity();
        let editor = search_input.read(cx).editor().clone();
        let subscription = editor.subscribe(
            Box::new(move |event, _window, cx| {
                if !matches!(event, ErasedEditorEvent::BufferEdited) {
                    return;
                }
                let Some(text) = input_weak.read_with(cx, |field, cx| field.text(cx)).ok() else {
                    return;
                };
                entity
                    .update(cx, |this, cx| {
                        this.query = text;
                        this.open_menu_label = None;
                        let rows = this.build_rows();
                        this.active_index = first_selectable(&rows).unwrap_or(0);
                        cx.notify();
                    })
                    .log_err();
            }),
            window,
            cx,
        );

        let mut this = Self {
            state,
            search_input,
            query: String::new(),
            active_index: 0,
            all_expanded: false,
            collapsed_groups: HashSet::new(),
            open_menu_label: None,
            scroll_handle: ScrollHandle::new(),
            width,
            on_action: Box::new(on_action),
            _subscription: subscription,
        };
        let rows = this.build_rows();
        this.active_index = this
            .state
            .selected
            .as_ref()
            .and_then(|selected| {
                rows.iter().position(|row| match row {
                    ChooserRow::Config { entry, .. } => &entry.label == selected,
                    _ => false,
                })
            })
            .or_else(|| first_selectable(&rows))
            .unwrap_or(0);
        this
    }

    fn build_rows(&self) -> Vec<ChooserRow> {
        build_rows(
            &self.state.entries,
            &self.query,
            &self.state.pinned,
            &self.state.recent,
            self.all_expanded,
            &self.collapsed_groups,
        )
    }

    fn move_active(&mut self, delta: isize, cx: &mut Context<Self>) {
        let rows = self.build_rows();
        let selectable: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| row.is_selectable().then_some(index))
            .collect();
        if selectable.is_empty() {
            return;
        }
        let current_pos = selectable
            .iter()
            .position(|&index| index == self.active_index)
            .unwrap_or(0);
        let len = selectable.len() as isize;
        let next_pos = (current_pos as isize + delta).rem_euclid(len) as usize;
        self.active_index = selectable[next_pos];
        self.open_menu_label = None;
        self.ensure_active_visible(&rows);
        cx.notify();
    }

    fn ensure_active_visible(&self, rows: &[ChooserRow]) {
        let viewport_height = list_height(rows, self.open_menu_label.as_ref());
        let mut row_top = 0.0_f32;
        for row in rows.iter().take(self.active_index) {
            row_top += row.height();
        }
        let row_bottom = row_top + rows.get(self.active_index).map_or(ROW_HEIGHT, ChooserRow::height);
        let current_scroll = -f32::from(self.scroll_handle.offset().y);
        if row_top < current_scroll {
            self.scroll_handle.set_offset(gpui::point(px(0.), px(-row_top)));
        } else if row_bottom > current_scroll + viewport_height {
            self.scroll_handle
                .set_offset(gpui::point(px(0.), px(-(row_bottom - viewport_height))));
        }
    }

    fn emit_action(&mut self, action: ChooserAction, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let ChooserAction::TogglePin(ref label) = action {
            if let Some(pos) = self.state.pinned.iter().position(|item| item == label) {
                self.state.pinned.remove(pos);
            } else {
                self.state.pinned.push(label.clone());
            }
            self.open_menu_label = None;
        }
        (self.on_action)(action, window, cx);
        if close {
            cx.emit(DismissEvent);
        } else {
            cx.notify();
        }
    }

    fn activate_row(
        &mut self,
        row: ChooserRow,
        mode: ActivateMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match row {
            ChooserRow::All { .. } => {
                self.all_expanded = !self.all_expanded;
                cx.notify();
            }
            ChooserRow::Edit => {
                self.emit_action(ChooserAction::Edit(self.state.selected.clone()), true, window, cx);
            }
            ChooserRow::Config { entry, .. } => match mode {
                ActivateMode::Select => {
                    self.emit_action(ChooserAction::Select(entry.label), true, window, cx);
                }
                ActivateMode::Run => {
                    self.emit_action(ChooserAction::Run(entry.label), true, window, cx);
                }
                ActivateMode::Debug => {
                    if entry.debuggable {
                        self.emit_action(ChooserAction::Debug(entry.label), true, window, cx);
                    }
                }
                ActivateMode::Edit => {
                    self.emit_action(ChooserAction::Edit(Some(entry.label)), true, window, cx);
                }
            },
            ChooserRow::Section { .. } | ChooserRow::Separator => {}
        }
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        if self.open_menu_label.take().is_some() {
            cx.notify();
            return;
        }
        cx.emit(DismissEvent);
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.move_active(1, cx);
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.move_active(-1, cx);
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.build_rows();
        if let Some(row) = rows.get(self.active_index).cloned() {
            self.activate_row(row, ActivateMode::Select, window, cx);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;

        if key == "f4" {
            let rows = self.build_rows();
            if let Some(row @ ChooserRow::Config { .. }) = rows.get(self.active_index).cloned() {
                cx.stop_propagation();
                self.activate_row(row, ActivateMode::Edit, window, cx);
            }
            return;
        }

        if key == "enter" && (modifiers.shift || modifiers.alt || modifiers.platform) {
            let rows = self.build_rows();
            if let Some(row @ ChooserRow::Config { .. }) = rows.get(self.active_index).cloned() {
                cx.stop_propagation();
                let mode = if modifiers.shift {
                    ActivateMode::Debug
                } else {
                    ActivateMode::Run
                };
                self.activate_row(row, mode, window, cx);
            }
        }
    }

    fn render_row_menu(
        &self,
        entry: &ChooserEntry,
        is_pinned: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let border_color = cx.theme().colors().border;
        let bg = cx.theme().colors().elevated_surface_background;
        let hover_bg = cx.theme().colors().ghost_element_hover;

        let run_label = entry.label.clone();
        let debug_label = entry.label.clone();
        let edit_label = entry.label.clone();
        let pin_label = entry.label.clone();

        h_flex()
            .id(SharedString::from(format!("chooser-menu-{}", entry.label)))
            .occlude()
            .mx(px(LIST_INSET))
            .mb(px(ROW_MENU_MARGIN))
            .h(px(ROW_MENU_HEIGHT))
            .flex_none()
            .px_2()
            .gap_1()
            .rounded(px(ROW_RADIUS))
            .bg(bg)
            .border_1()
            .border_color(border_color)
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .id("chooser-menu-run")
                    .px_1p5()
                    .h(px(22.))
                    .gap_1()
                    .rounded(px(ROW_RADIUS))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.emit_action(ChooserAction::Run(run_label.clone()), true, window, cx);
                    }))
                    .child(
                        Icon::new(IconName::PlayFilled)
                            .size(IconSize::XSmall)
                            .color(Color::Success),
                    )
                    .child(Label::new("Run").size(LabelSize::XSmall)),
            )
            .when(entry.debuggable, |this| {
                this.child(
                    h_flex()
                        .id("chooser-menu-debug")
                        .px_1p5()
                        .h(px(22.))
                        .gap_1()
                        .rounded(px(ROW_RADIUS))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.emit_action(
                                ChooserAction::Debug(debug_label.clone()),
                                true,
                                window,
                                cx,
                            );
                        }))
                        .child(Icon::new(IconName::Debug).size(IconSize::XSmall))
                        .child(Label::new("Debug").size(LabelSize::XSmall)),
                )
            })
            .child(div().flex_1())
            .child(
                h_flex()
                    .id("chooser-menu-edit")
                    .px_1p5()
                    .h(px(22.))
                    .gap_1()
                    .rounded(px(ROW_RADIUS))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.emit_action(
                            ChooserAction::Edit(Some(edit_label.clone())),
                            true,
                            window,
                            cx,
                        );
                    }))
                    .child(
                        Icon::new(IconName::Pencil)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(Label::new("Edit…").size(LabelSize::XSmall)),
            )
            .child(
                h_flex()
                    .id("chooser-menu-pin")
                    .px_1p5()
                    .h(px(22.))
                    .gap_1()
                    .rounded(px(ROW_RADIUS))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.emit_action(
                            ChooserAction::TogglePin(pin_label.clone()),
                            false,
                            window,
                            cx,
                        );
                    }))
                    .child(
                        Icon::new(IconName::Pin)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new(if is_pinned { "Unpin" } else { "Pin" }).size(LabelSize::XSmall),
                    ),
            )
    }
}

#[derive(Clone, Copy)]
enum ActivateMode {
    Select,
    Run,
    Debug,
    Edit,
}

impl Render for RunConfigChooser {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.build_rows();
        let active_index = if rows
            .get(self.active_index)
            .is_some_and(ChooserRow::is_selectable)
        {
            self.active_index
        } else {
            first_selectable(&rows).unwrap_or(0)
        };
        let list_height = list_height(&rows, self.open_menu_label.as_ref());
        let bg = cx.theme().colors().elevated_surface_background;
        let border_color = cx.theme().colors().border;
        let separator_color = cx.theme().colors().border_variant;
        let selected_bg = cx.theme().colors().element_selected;
        let hover_bg = cx.theme().colors().ghost_element_hover;
        let success_color = cx.theme().status().success;
        let has_query = !self.query.trim().is_empty();
        let open_menu_label = self.open_menu_label.clone();

        v_flex()
            .id("run-config-chooser")
            .key_context("RunConfigChooser")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::confirm))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .w(px(self.width))
            .bg(bg)
            .border_1()
            .border_color(border_color)
            .rounded(px(POPUP_RADIUS))
            .shadow(ElevationIndex::ModalSurface.shadow(cx))
            .overflow_hidden()
            .pb_1()
            .child(
                div()
                    .w_full()
                    .px(px(8.))
                    .py(px(6.))
                    .border_b_1()
                    .border_color(separator_color)
                    .child(self.search_input.clone()),
            )
            .child(
                v_flex()
                    .id("run-config-chooser-list")
                    .w_full()
                    .h(px(list_height))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .children(rows.into_iter().enumerate().map(|(index, row)| {
                        let is_active = index == active_index;
                        match row {
                            ChooserRow::Separator => h_flex()
                                .w_full()
                                .h(px(SEPARATOR_HEIGHT))
                                .px(px(LIST_INSET + 4.))
                                .items_center()
                                .child(div().w_full().h(px(1.)).bg(separator_color))
                                .into_any_element(),
                            ChooserRow::Section {
                                label,
                                group,
                                collapsed,
                                count,
                            } => {
                                let collapsible = !has_query;
                                h_flex()
                                    .w_full()
                                    .h(px(ROW_HEIGHT))
                                    .px(px(LIST_INSET))
                                    .items_center()
                                    .child(
                                        h_flex()
                                            .id(SharedString::from(format!(
                                                "chooser-section-{label}"
                                            )))
                                            .w_full()
                                            .h_full()
                                            .px(px(8.))
                                            .gap(px(6.))
                                            .items_center()
                                            .when(collapsible, |this| {
                                                this.cursor_pointer()
                                                    .rounded(px(ROW_RADIUS))
                                                    .hover(move |s| s.bg(hover_bg))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if !this.collapsed_groups.remove(&group) {
                                                            this.collapsed_groups.insert(group.clone());
                                                        }
                                                        cx.notify();
                                                    }))
                                            })
                                            .when(collapsible, |this| {
                                                this.child(
                                                    Icon::new(if collapsed {
                                                        IconName::ChevronRight
                                                    } else {
                                                        IconName::ChevronDown
                                                    })
                                                    .size(IconSize::XSmall)
                                                    .color(Color::Muted),
                                                )
                                            })
                                            .child(
                                                Label::new(label)
                                                    .size(LabelSize::XSmall)
                                                    .color(Color::Muted),
                                            )
                                            .when(collapsible, |this| {
                                                this.child(
                                                    Label::new(count.to_string())
                                                        .size(LabelSize::XSmall)
                                                        .color(Color::Muted)
                                                        .alpha(0.65),
                                                )
                                            }),
                                    )
                                    .into_any_element()
                            }
                            ChooserRow::All { count, expanded } => h_flex()
                                .w_full()
                                .h(px(ROW_HEIGHT))
                                .px(px(LIST_INSET))
                                .items_center()
                                .child(
                                    h_flex()
                                        .id("chooser-all-configurations")
                                        .w_full()
                                        .h_full()
                                        .px(px(8.))
                                        .gap(px(6.))
                                        .rounded(px(ROW_RADIUS))
                                        .items_center()
                                        .cursor_pointer()
                                        .when(is_active, |this| this.bg(selected_bg))
                                        .hover(move |s| s.bg(selected_bg))
                                        .on_mouse_move(cx.listener(move |this, _, _, cx| {
                                            if this.active_index != index {
                                                this.active_index = index;
                                                cx.notify();
                                            }
                                        }))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.all_expanded = !this.all_expanded;
                                            cx.notify();
                                        }))
                                        .child(
                                            Icon::new(if expanded {
                                                IconName::ChevronDown
                                            } else {
                                                IconName::ChevronRight
                                            })
                                            .size(IconSize::XSmall)
                                            .color(Color::Muted),
                                        )
                                        .child(
                                            Label::new("All Configurations")
                                                .size(LabelSize::Small)
                                                .color(Color::Muted),
                                        )
                                        .child(
                                            Label::new(count.to_string())
                                                .size(LabelSize::XSmall)
                                                .color(Color::Muted)
                                                .alpha(0.65),
                                        ),
                                )
                                .into_any_element(),
                            ChooserRow::Edit => h_flex()
                                .w_full()
                                .h(px(ROW_HEIGHT))
                                .px(px(LIST_INSET))
                                .items_center()
                                .child(
                                    h_flex()
                                        .id("chooser-edit-configurations")
                                        .w_full()
                                        .h_full()
                                        .px(px(8.))
                                        .gap(px(6.))
                                        .rounded(px(ROW_RADIUS))
                                        .items_center()
                                        .cursor_pointer()
                                        .when(is_active, |this| this.bg(selected_bg))
                                        .hover(move |s| s.bg(selected_bg))
                                        .on_mouse_move(cx.listener(move |this, _, _, cx| {
                                            if this.active_index != index {
                                                this.active_index = index;
                                                cx.notify();
                                            }
                                        }))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.activate_row(
                                                ChooserRow::Edit,
                                                ActivateMode::Select,
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child(
                                            Icon::new(IconName::Pencil)
                                                .size(IconSize::Small)
                                                .color(Color::Muted),
                                        )
                                        .child(
                                            Label::new("Edit Configurations…")
                                                .size(LabelSize::Small)
                                                .color(Color::Muted),
                                        ),
                                )
                                .into_any_element(),
                            ChooserRow::Config {
                                entry,
                                highlight_indices,
                                is_pinned,
                            } => {
                                let is_selected = self.state.selected.as_ref() == Some(&entry.label);
                                let menu_open = open_menu_label.as_ref() == Some(&entry.label);
                                let show_actions = is_active || menu_open;
                                let click_entry = entry.clone();
                                let rerun_label = entry.label.clone();
                                let stop_label = entry.label.clone();
                                let run_label = entry.label.clone();
                                let debug_label = entry.label.clone();
                                let more_label = entry.label.clone();
                                let more_label_idle = more_label.clone();
                                let run_tooltip = format!("Run '{}'", entry.display_label);
                                let debug_tooltip = format!("Debug '{}'", entry.display_label);
                                let rerun_tooltip = format!("Rerun '{}'", entry.display_label);
                                let stop_tooltip = format!("Stop '{}'", entry.display_label);
                                let command_tooltip = entry.command.clone();
                                let label_element = if highlight_indices.is_empty() {
                                    Label::new(entry.display_label.clone())
                                        .size(LabelSize::Small)
                                        .color(Color::Default)
                                        .when(is_selected, |label| label.weight(FontWeight::MEDIUM))
                                        .into_any_element()
                                } else {
                                    HighlightedLabel::new(
                                        entry.display_label.clone(),
                                        highlight_indices,
                                    )
                                    .size(LabelSize::Small)
                                    .when(is_selected, |label| label.weight(FontWeight::MEDIUM))
                                    .into_any_element()
                                };

                                v_flex()
                                    .w_full()
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .h(px(ROW_HEIGHT))
                                            .px(px(LIST_INSET))
                                            .items_center()
                                            .child(
                                                h_flex()
                                                    .id(SharedString::from(format!(
                                                        "chooser-config-{}",
                                                        entry.label
                                                    )))
                                                    .w_full()
                                                    .h_full()
                                                    .px(px(8.))
                                                    .gap(px(6.))
                                                    .rounded(px(ROW_RADIUS))
                                                    .items_center()
                                                    .cursor_pointer()
                                                    .when(is_active, |this| this.bg(selected_bg))
                                                    .hover(move |s| s.bg(selected_bg))
                                                    .when_some(command_tooltip, |this, cmd| {
                                                        this.tooltip(Tooltip::text(cmd))
                                                    })
                                                    .on_mouse_move(cx.listener(
                                                        move |this, _, _, cx| {
                                                            if this.active_index != index {
                                                                this.active_index = index;
                                                                cx.notify();
                                                            }
                                                        },
                                                    ))
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.activate_row(
                                                                ChooserRow::Config {
                                                                    entry: click_entry.clone(),
                                                                    highlight_indices: Vec::new(),
                                                                    is_pinned,
                                                                },
                                                                ActivateMode::Select,
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                    .child(
                                                        div()
                                                            .relative()
                                                            .flex_none()
                                                            .child(config_icon(
                                                                entry.config_type,
                                                                entry.command.as_deref(),
                                                                IconSize::Small,
                                                            ))
                                                            .when(entry.running, |this| {
                                                                this.child(
                                                                    div()
                                                                        .absolute()
                                                                        .right(px(-2.))
                                                                        .bottom(px(-1.))
                                                                        .size(px(6.))
                                                                        .rounded_full()
                                                                        .bg(success_color)
                                                                        .border_1()
                                                                        .border_color(bg),
                                                                )
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .child(label_element),
                                                    )
                                                    .when(is_selected && !show_actions, |this| {
                                                        this.child(
                                                            Icon::new(IconName::Check)
                                                                .size(IconSize::Small)
                                                                .color(Color::Accent),
                                                        )
                                                    })
                                                    .when(show_actions && entry.running, |this| {
                                                        this.child(
                                                            h_flex()
                                                                .flex_none()
                                                                .gap_0p5()
                                                                .items_center()
                                                                .child(
                                                                    IconButton::new(
                                                                        SharedString::from(format!(
                                                                            "chooser-rerun-{}",
                                                                            entry.label
                                                                        )),
                                                                        IconName::Rerun,
                                                                    )
                                                                    .icon_size(IconSize::XSmall)
                                                                    .icon_color(Color::Success)
                                                                    .tooltip(Tooltip::text(
                                                                        rerun_tooltip,
                                                                    ))
                                                                    .on_click(cx.listener(
                                                                        move |this, _, window, cx| {
                                                                            cx.stop_propagation();
                                                                            this.emit_action(
                                                                                ChooserAction::Rerun(
                                                                                    rerun_label
                                                                                        .clone(),
                                                                                ),
                                                                                true,
                                                                                window,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    )),
                                                                )
                                                                .child(
                                                                    IconButton::new(
                                                                        SharedString::from(format!(
                                                                            "chooser-stop-{}",
                                                                            entry.label
                                                                        )),
                                                                        IconName::Stop,
                                                                    )
                                                                    .icon_size(IconSize::XSmall)
                                                                    .icon_color(Color::Error)
                                                                    .tooltip(Tooltip::text(
                                                                        stop_tooltip,
                                                                    ))
                                                                    .on_click(cx.listener(
                                                                        move |this, _, window, cx| {
                                                                            cx.stop_propagation();
                                                                            this.emit_action(
                                                                                ChooserAction::Stop(
                                                                                    stop_label
                                                                                        .clone(),
                                                                                ),
                                                                                false,
                                                                                window,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    )),
                                                                )
                                                                .child(
                                                                    IconButton::new(
                                                                        SharedString::from(format!(
                                                                            "chooser-more-{}",
                                                                            entry.label
                                                                        )),
                                                                        IconName::EllipsisVertical,
                                                                    )
                                                                    .icon_size(IconSize::XSmall)
                                                                    .tooltip(Tooltip::text(
                                                                        "More Actions",
                                                                    ))
                                                                    .on_click(cx.listener(
                                                                        move |this, _, _, cx| {
                                                                            cx.stop_propagation();
                                                                            if this
                                                                                .open_menu_label
                                                                                .as_ref()
                                                                                == Some(&more_label)
                                                                            {
                                                                                this.open_menu_label =
                                                                                    None;
                                                                            } else {
                                                                                this.open_menu_label =
                                                                                    Some(
                                                                                        more_label
                                                                                            .clone(),
                                                                                    );
                                                                            }
                                                                            cx.notify();
                                                                        },
                                                                    )),
                                                                ),
                                                        )
                                                    })
                                                    .when(show_actions && !entry.running, |this| {
                                                        this.child(
                                                            h_flex()
                                                                .flex_none()
                                                                .gap_0p5()
                                                                .items_center()
                                                                .child(
                                                                    IconButton::new(
                                                                        SharedString::from(format!(
                                                                            "chooser-run-{}",
                                                                            entry.label
                                                                        )),
                                                                        IconName::PlayFilled,
                                                                    )
                                                                    .icon_size(IconSize::XSmall)
                                                                    .icon_color(Color::Success)
                                                                    .tooltip(Tooltip::text(
                                                                        run_tooltip,
                                                                    ))
                                                                    .on_click(cx.listener(
                                                                        move |this, _, window, cx| {
                                                                            cx.stop_propagation();
                                                                            this.emit_action(
                                                                                ChooserAction::Run(
                                                                                    run_label
                                                                                        .clone(),
                                                                                ),
                                                                                true,
                                                                                window,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    )),
                                                                )
                                                                .when(entry.debuggable, |this| {
                                                                    this.child(
                                                                        IconButton::new(
                                                                            SharedString::from(
                                                                                format!(
                                                                                    "chooser-debug-{}",
                                                                                    entry.label
                                                                                ),
                                                                            ),
                                                                            IconName::Debug,
                                                                        )
                                                                        .icon_size(IconSize::XSmall)
                                                                        .tooltip(Tooltip::text(
                                                                            debug_tooltip,
                                                                        ))
                                                                        .on_click(cx.listener(
                                                                            move |this,
                                                                                  _,
                                                                                  window,
                                                                                  cx| {
                                                                                cx.stop_propagation();
                                                                                this.emit_action(
                                                                                    ChooserAction::Debug(
                                                                                        debug_label
                                                                                            .clone(),
                                                                                    ),
                                                                                    true,
                                                                                    window,
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        )),
                                                                    )
                                                                })
                                                                .child(
                                                                    IconButton::new(
                                                                        SharedString::from(format!(
                                                                            "chooser-more-{}",
                                                                            entry.label
                                                                        )),
                                                                        IconName::EllipsisVertical,
                                                                    )
                                                                    .icon_size(IconSize::XSmall)
                                                                    .tooltip(Tooltip::text(
                                                                        "More Actions",
                                                                    ))
                                                                    .on_click(cx.listener(
                                                                        move |this, _, _, cx| {
                                                                            cx.stop_propagation();
                                                                            if this
                                                                                .open_menu_label
                                                                                .as_ref()
                                                                                == Some(
                                                                                    &more_label_idle,
                                                                                )
                                                                            {
                                                                                this.open_menu_label =
                                                                                    None;
                                                                            } else {
                                                                                this.open_menu_label =
                                                                                    Some(
                                                                                        more_label_idle
                                                                                            .clone(),
                                                                                    );
                                                                            }
                                                                            cx.notify();
                                                                        },
                                                                    )),
                                                                ),
                                                        )
                                                    }),
                                            ),
                                    )
                                    .when(menu_open, |this| {
                                        this.child(self.render_row_menu(&entry, is_pinned, cx))
                                    })
                                    .into_any_element()
                            }
                        }
                    })),
            )
    }
}

fn list_height(rows: &[ChooserRow], open_menu_label: Option<&SharedString>) -> f32 {
    let open_menus = rows
        .iter()
        .filter(|row| match row {
            ChooserRow::Config { entry, .. } => open_menu_label == Some(&entry.label),
            _ => false,
        })
        .count();
    let total = rows.iter().map(ChooserRow::height).sum::<f32>()
        + open_menus as f32 * (ROW_MENU_HEIGHT + ROW_MENU_MARGIN);
    total.min(MAX_VISIBLE_ROWS as f32 * ROW_HEIGHT)
}

fn first_selectable(rows: &[ChooserRow]) -> Option<usize> {
    rows.iter().position(ChooserRow::is_selectable)
}

fn chooser_width(entries: &[ChooserEntry]) -> f32 {
    let widest_chars = entries
        .iter()
        .map(|entry| entry.display_label.chars().count())
        .max()
        .unwrap_or(0);
    let content_width = (widest_chars as f32 * ESTIMATED_CHAR_WIDTH).ceil() + ROW_CHROME_WIDTH;
    content_width.clamp(MIN_WIDTH, MAX_WIDTH)
}

fn build_rows(
    entries: &[ChooserEntry],
    query: &str,
    pinned: &[SharedString],
    recent: &[SharedString],
    all_expanded: bool,
    collapsed_groups: &HashSet<GroupId>,
) -> Vec<ChooserRow> {
    let query = query.trim();
    let has_query = !query.is_empty();
    let mut rows = Vec::new();

    let push_group = |rows: &mut Vec<ChooserRow>,
                      label: &'static str,
                      group: GroupId,
                      items: Vec<&ChooserEntry>| {
        let matched: Vec<(&ChooserEntry, Vec<usize>)> = items
            .into_iter()
            .filter_map(|entry| {
                if !has_query {
                    Some((entry, Vec::new()))
                } else {
                    fuzzy_match(entry.display_label.as_ref(), query)
                        .map(|indices| (entry, indices))
                }
            })
            .collect();
        if matched.is_empty() {
            return;
        }
        let collapsed = !has_query && collapsed_groups.contains(&group);
        let count = matched.len();
        rows.push(ChooserRow::Section {
            label,
            group,
            collapsed,
            count,
        });
        if !collapsed {
            for (entry, highlight_indices) in matched {
                let is_pinned = pinned.iter().any(|item| item == &entry.label);
                rows.push(ChooserRow::Config {
                    entry: entry.clone(),
                    highlight_indices,
                    is_pinned,
                });
            }
        }
    };

    let pinned_entries: Vec<&ChooserEntry> = pinned
        .iter()
        .filter_map(|label| entries.iter().find(|entry| &entry.label == label))
        .collect();
    push_group(&mut rows, "Pinned", GroupId::Pinned, pinned_entries.clone());

    let recent_entries: Vec<&ChooserEntry> = recent
        .iter()
        .filter(|label| !pinned.iter().any(|pin| pin == *label))
        .filter_map(|label| entries.iter().find(|entry| &entry.label == label))
        .collect();
    push_group(&mut rows, "Recent", GroupId::Recent, recent_entries.clone());

    let rest: Vec<&ChooserEntry> = entries
        .iter()
        .filter(|entry| {
            !pinned_entries.iter().any(|p| p.label == entry.label)
                && !recent_entries.iter().any(|r| r.label == entry.label)
        })
        .collect();

    let folded = (!pinned_entries.is_empty() || !recent_entries.is_empty())
        && entries.len() >= MAX_RECENT
        && !has_query;

    if folded {
        rows.push(ChooserRow::All {
            count: entries.len(),
            expanded: all_expanded,
        });
        if all_expanded {
            for (config_type, group_items) in group_entries(entries.iter().collect()) {
                push_group(
                    &mut rows,
                    config_type.label(),
                    GroupId::Kind(config_type),
                    group_items,
                );
            }
        }
    } else {
        for (config_type, group_items) in group_entries(rest) {
            push_group(
                &mut rows,
                config_type.label(),
                GroupId::Kind(config_type),
                group_items,
            );
        }
    }

    if !rows.is_empty() {
        rows.push(ChooserRow::Separator);
    }
    rows.push(ChooserRow::Edit);
    rows
}

fn group_entries<'a>(
    entries: Vec<&'a ChooserEntry>,
) -> Vec<(RunConfigurationType, Vec<&'a ChooserEntry>)> {
    let mut order: Vec<RunConfigurationType> = Vec::new();
    let mut groups: collections::HashMap<RunConfigurationType, Vec<&'a ChooserEntry>> =
        collections::HashMap::default();
    for entry in entries {
        if !order.contains(&entry.config_type) {
            order.push(entry.config_type);
        }
        groups.entry(entry.config_type).or_default().push(entry);
    }
    order.sort_by_key(|config_type| config_type.sort_order());
    order
        .into_iter()
        .filter_map(|config_type| groups.remove(&config_type).map(|items| (config_type, items)))
        .collect()
}

/// Lightweight matcher ported from OpenIDEA's `fuzzyMatch`: prefers a contiguous
/// substring, then word/camel-hump starts, then a plain subsequence.
/// Returns matched UTF-8 byte indices in `text`.
pub fn fuzzy_match(text: &str, query: &str) -> Option<Vec<usize>> {
    if query.is_empty() {
        return Some(Vec::new());
    }
    let text_chars: Vec<(usize, char)> = text.char_indices().collect();
    let text_lower: Vec<char> = text_chars
        .iter()
        .map(|(_, ch)| ch.to_lowercase().next().unwrap_or(*ch))
        .collect();
    let query_lower: Vec<char> = query
        .chars()
        .map(|ch| ch.to_lowercase().next().unwrap_or(ch))
        .collect();

    if query_lower.len() > text_lower.len() {
        return None;
    }

    if let Some(start) = text_lower
        .windows(query_lower.len())
        .position(|window| window == query_lower.as_slice())
    {
        return Some(
            text_chars[start..start + query_lower.len()]
                .iter()
                .map(|(byte_index, _)| *byte_index)
                .collect(),
        );
    }

    if let Some(indices) = hump_match(&text_chars, &text_lower, &query_lower) {
        return Some(indices);
    }

    subsequence_match(&text_chars, &text_lower, &query_lower)
}

fn is_word_start(text_chars: &[(usize, char)], index: usize) -> bool {
    if index == 0 {
        return true;
    }
    let prev = text_chars[index - 1].1;
    let current = text_chars[index].1;
    if prev.is_whitespace() || matches!(prev, '_' | '-' | '.' | '/' | '\\' | ':') {
        return true;
    }
    current.is_uppercase() && prev.is_lowercase()
}

fn hump_match(
    text_chars: &[(usize, char)],
    text_lower: &[char],
    query_lower: &[char],
) -> Option<Vec<usize>> {
    let mut result = Vec::with_capacity(query_lower.len());
    let mut last_matched: Option<usize> = None;
    let mut query_index = 0;

    for (index, &ch) in text_lower.iter().enumerate() {
        if query_index >= query_lower.len() {
            break;
        }
        let allowed = if query_index == 0 {
            is_word_start(text_chars, index)
        } else {
            last_matched == Some(index - 1) || is_word_start(text_chars, index)
        };
        if ch == query_lower[query_index] && allowed {
            result.push(text_chars[index].0);
            last_matched = Some(index);
            query_index += 1;
        }
    }

    (query_index == query_lower.len()).then_some(result)
}

fn subsequence_match(
    text_chars: &[(usize, char)],
    text_lower: &[char],
    query_lower: &[char],
) -> Option<Vec<usize>> {
    let mut result = Vec::with_capacity(query_lower.len());
    let mut query_index = 0;

    for (index, &ch) in text_lower.iter().enumerate() {
        if query_index >= query_lower.len() {
            break;
        }
        if ch == query_lower[query_index] {
            result.push(text_chars[index].0);
            query_index += 1;
        }
    }

    (query_index == query_lower.len()).then_some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, config_type: RunConfigurationType) -> ChooserEntry {
        ChooserEntry {
            label: SharedString::from(name.to_string()),
            display_label: SharedString::from(name.to_string()),
            config_type,
            command: None,
            debuggable: matches!(
                config_type,
                RunConfigurationType::GoBuild
                    | RunConfigurationType::GoTest
                    | RunConfigurationType::Cargo
                    | RunConfigurationType::Debug
            ),
            running: false,
        }
    }

    #[test]
    fn fuzzy_match_prefers_substring_then_humps_then_subsequence() {
        assert_eq!(fuzzy_match("go test ./...", "test"), Some(vec![3, 4, 5, 6]));
        assert_eq!(
            fuzzy_match("RunServerTest", "rst"),
            Some(vec![0, 3, 9])
        );
        assert_eq!(fuzzy_match("go generate .", "ggn"), Some(vec![0, 3, 5]));
        assert_eq!(fuzzy_match("go build", "xyz"), None);
    }

    #[test]
    fn build_rows_groups_by_type_and_appends_edit_footer() {
        let entries = vec![
            entry("Other Task", RunConfigurationType::Generic),
            entry("go test .", RunConfigurationType::GoTest),
            entry("go run .", RunConfigurationType::GoBuild),
        ];
        let rows = build_rows(&entries, "", &[], &[], false, &HashSet::new());
        assert_eq!(rows.len(), 8);
        assert!(matches!(
            rows[0],
            ChooserRow::Section {
                label: "Go Build",
                count: 1,
                ..
            }
        ));
        assert!(matches!(rows[2], ChooserRow::Section { label: "Go Test", .. }));
        assert!(matches!(rows[4], ChooserRow::Section { label: "Other", .. }));
        assert_eq!(rows[6], ChooserRow::Separator);
        assert_eq!(rows[7], ChooserRow::Edit);
    }

    #[test]
    fn build_rows_folds_when_pinned_or_recent_and_search_expands() {
        let entries = vec![
            entry("A", RunConfigurationType::GoBuild),
            entry("B", RunConfigurationType::GoBuild),
            entry("C", RunConfigurationType::GoTest),
            entry("D", RunConfigurationType::Cargo),
            entry("E", RunConfigurationType::Generic),
        ];
        let pinned = vec![SharedString::from("A")];
        let recent = vec![SharedString::from("C"), SharedString::from("A")];

        let folded = build_rows(&entries, "", &pinned, &recent, false, &HashSet::new());
        assert!(folded.iter().any(|row| matches!(
            row,
            ChooserRow::All {
                count: 5,
                expanded: false
            }
        )));
        assert!(
            !folded
                .iter()
                .any(|row| matches!(row, ChooserRow::Config { entry, .. } if entry.label == "E"))
        );

        let expanded = build_rows(&entries, "", &pinned, &recent, true, &HashSet::new());
        assert!(
            expanded
                .iter()
                .any(|row| matches!(row, ChooserRow::Config { entry, .. } if entry.label == "E"))
        );

        let mut collapsed = HashSet::new();
        collapsed.insert(GroupId::Kind(RunConfigurationType::Generic));
        let searched = build_rows(&entries, "E", &pinned, &recent, false, &collapsed);
        assert!(
            searched
                .iter()
                .any(|row| matches!(row, ChooserRow::Config { entry, .. } if entry.label == "E"))
        );
    }

    #[test]
    fn list_grows_for_an_open_row_menu() {
        let entries = vec![entry("A", RunConfigurationType::Generic)];
        let rows = build_rows(&entries, "", &[], &[], false, &HashSet::new());
        let closed = list_height(&rows, None);
        let open = list_height(&rows, Some(&"A".into()));
        assert_eq!(open, closed + ROW_MENU_HEIGHT + ROW_MENU_MARGIN);
        assert_eq!(list_height(&rows, Some(&"B".into())), closed);
    }

    #[test]
    fn chooser_width_is_clamped_to_openidea_bounds() {
        assert_eq!(chooser_width(&[]), MIN_WIDTH);
        let long_name = "a".repeat(200);
        let entries = vec![entry(&long_name, RunConfigurationType::Generic)];
        assert_eq!(chooser_width(&entries), MAX_WIDTH);
    }
}
