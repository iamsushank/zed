//! Rows and columns of a result. Only the cells that can be seen are drawn, in both directions.

use crate::{CopyCells, edits::PendingEdits, value_dialog::ValueDialog};
use database::{
    DbDriver, QueryResult, ResultColumn, SortKey,
    export::{ExportData, ExportFormat, export, is_numeric_column},
};
use editor::Editor;
use gpui::{
    AnyElement, App, ClipboardItem, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollHandle,
    ScrollStrategy, Subscription, UniformListScrollHandle, WeakEntity, Window, anchored, deferred,
    uniform_list,
};
use std::{ops::RangeInclusive, sync::Arc};
use ui::{
    ContextMenu, ContextMenuEntry, ScrollAxes, Scrollbars, Tooltip, WithScrollbar as _, prelude::*,
};
use util::ResultExt as _;
use workspace::Workspace;

const ROW_HEIGHT: f32 = 24.;
const NUMBER_WIDTH: f32 = 56.;
const MIN_COLUMN_WIDTH: f32 = 60.;
const MAX_FIRST_WIDTH: f32 = 360.;
const CHARACTER_WIDTH: f32 = 7.5;
/// How many rows decide about the width of a column.
const SAMPLE_ROWS: usize = 50;
/// The rest of a longer value is only shown in its own window.
const MAX_SHOWN_CHARACTERS: usize = 200;

pub(crate) enum GridEvent {
    /// A click on the name of a column; `is_added` keeps the columns that are sorted by already.
    SortClicked {
        column: String,
        is_added: bool,
    },
    Edited,
}

struct GridColumn {
    width: f32,
    is_numeric: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cell {
    pub row: usize,
    pub column: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Selection {
    anchor: Cell,
    head: Cell,
}

impl Selection {
    fn rows(&self) -> RangeInclusive<usize> {
        self.anchor.row.min(self.head.row)..=self.anchor.row.max(self.head.row)
    }

    fn columns(&self) -> RangeInclusive<usize> {
        self.anchor.column.min(self.head.column)..=self.anchor.column.max(self.head.column)
    }
}

struct CellEditor {
    cell: Cell,
    editor: Entity<Editor>,
}

struct Resizing {
    column: usize,
    start: Pixels,
    width: f32,
}

pub(crate) struct Grid {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    driver: DbDriver,
    /// The table for INSERT statements, quoted.
    target: String,
    result: Arc<QueryResult>,
    columns: Vec<GridColumn>,
    /// The number that the first row has.
    first_row: u64,
    sort: Vec<SortKey>,
    is_sortable: bool,
    /// The columns that identify a row; `None` when rows cannot be changed.
    keys: Option<Vec<usize>>,
    can_insert: bool,
    edits: PendingEdits,
    editing: Option<CellEditor>,
    selection: Option<Selection>,
    is_selecting: bool,
    resizing: Option<Resizing>,
    horizontal: ScrollHandle,
    vertical: UniformListScrollHandle,
    context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
}

/// One line of `value` for a cell, cut when it is long.
fn shown_text(value: &str) -> String {
    let mut text = String::new();
    for (index, character) in value.chars().enumerate() {
        if index == MAX_SHOWN_CHARACTERS {
            text.push('…');
            break;
        }
        text.push(match character {
            '\n' => '↵',
            '\r' | '\t' => ' ',
            character => character,
        });
    }
    text
}

fn is_long(value: &str) -> bool {
    value.contains('\n') || value.chars().nth(MAX_SHOWN_CHARACTERS).is_some()
}

fn first_width(column: &ResultColumn, index: usize, rows: &[Vec<Option<String>>]) -> f32 {
    let longest = rows
        .iter()
        .take(SAMPLE_ROWS)
        .filter_map(|row| row.get(index)?.as_ref())
        .map(|value| value.chars().take(MAX_SHOWN_CHARACTERS).count())
        .max()
        .unwrap_or(0);
    let longest = longest.max(column.name.chars().count() + 3);
    (longest as f32 * CHARACTER_WIDTH + 20.).clamp(MIN_COLUMN_WIDTH, MAX_FIRST_WIDTH)
}

/// Which columns are at least partly between `left` and `right`, and where the first one starts.
fn visible_columns(widths: &[f32], left: f32, right: f32) -> (std::ops::Range<usize>, f32) {
    let mut start = 0.;
    let mut first = None;
    let mut position = 0.;
    let mut last = 0;
    for (index, width) in widths.iter().enumerate() {
        let end = position + width;
        if first.is_none() && end > left {
            first = Some(index);
            start = position;
        }
        if position >= right {
            break;
        }
        last = index + 1;
        position = end;
    }
    let first = first.unwrap_or(widths.len());
    (first..last.max(first), start)
}

/// Cells as spreadsheets paste them.
fn tab_separated<'a>(rows: impl Iterator<Item = Vec<&'a str>>) -> String {
    rows.map(|row| {
        row.into_iter()
            .map(|cell| {
                if cell.contains(['\t', '\n', '\r', '"']) {
                    format!("\"{}\"", cell.replace('"', "\"\""))
                } else {
                    cell.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\t")
    })
    .collect::<Vec<_>>()
    .join("\n")
}

impl Grid {
    pub fn new(
        workspace: WeakEntity<Workspace>,
        driver: DbDriver,
        target: String,
        result: Arc<QueryResult>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            workspace,
            driver,
            target,
            result: result.clone(),
            columns: Vec::new(),
            first_row: 1,
            sort: Vec::new(),
            is_sortable: false,
            keys: None,
            can_insert: false,
            edits: PendingEdits::default(),
            editing: None,
            selection: None,
            is_selecting: false,
            resizing: None,
            horizontal: ScrollHandle::new(),
            vertical: UniformListScrollHandle::new(),
            context_menu: None,
        };
        this.set_result(result, 1, cx);
        this
    }

    /// Shows other rows. Columns keep their widths when they are the same ones.
    pub fn set_result(&mut self, result: Arc<QueryResult>, first_row: u64, cx: &mut Context<Self>) {
        if self.columns.is_empty() || self.result.columns != result.columns {
            self.columns = result
                .columns
                .iter()
                .enumerate()
                .map(|(index, column)| {
                    let sample = result.rows.iter().take(SAMPLE_ROWS);
                    GridColumn {
                        width: first_width(column, index, &result.rows),
                        is_numeric: is_numeric_column(
                            &column.type_name,
                            sample.map(|row| row.get(index).and_then(|cell| cell.as_deref())),
                        ),
                    }
                })
                .collect();
        }
        self.result = result;
        self.first_row = first_row;
        self.edits = PendingEdits::default();
        self.editing = None;
        self.selection = None;
        self.vertical.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    pub fn set_sort(&mut self, sort: Vec<SortKey>, cx: &mut Context<Self>) {
        self.sort = sort;
        self.is_sortable = true;
        cx.notify();
    }

    pub fn set_editable(
        &mut self,
        keys: Option<Vec<usize>>,
        can_insert: bool,
        cx: &mut Context<Self>,
    ) {
        self.keys = keys;
        self.can_insert = can_insert;
        cx.notify();
    }

    pub fn result(&self) -> &Arc<QueryResult> {
        &self.result
    }

    pub fn edits(&self) -> &PendingEdits {
        &self.edits
    }

    pub fn revert(&mut self, cx: &mut Context<Self>) {
        self.edits = PendingEdits::default();
        self.editing = None;
        self.selection = None;
        cx.emit(GridEvent::Edited);
        cx.notify();
    }

    fn row_count(&self) -> usize {
        self.result.rows.len() + self.edits.inserted_count()
    }

    /// The value as the grid shows it, with the changes; the outer `None` for a new row's column
    /// that keeps its default.
    fn value(&self, cell: Cell) -> Option<&Option<String>> {
        self.edits
            .value(self.result.rows.len(), cell.row, cell.column)
            .or_else(|| self.result.rows.get(cell.row)?.get(cell.column))
    }

    fn can_edit(&self, row: usize) -> bool {
        if row >= self.result.rows.len() {
            self.can_insert
        } else {
            self.keys.is_some() && !self.edits.is_deleted(row)
        }
    }

    pub fn select(&mut self, cell: Cell, extends: bool, cx: &mut Context<Self>) {
        if cell.row >= self.row_count() || cell.column >= self.columns.len() {
            return;
        }
        let anchor = self
            .selection
            .filter(|_| extends)
            .map_or(cell, |selection| selection.anchor);
        self.selection = Some(Selection { anchor, head: cell });
        cx.notify();
    }

    fn scroll_to(&mut self, cell: Cell) {
        self.vertical
            .scroll_to_item(cell.row, ScrollStrategy::Nearest);
        let start: f32 = self
            .columns
            .iter()
            .take(cell.column)
            .map(|column| column.width)
            .sum();
        let width = self
            .columns
            .get(cell.column)
            .map_or(0., |column| column.width);
        let offset = self.horizontal.offset();
        let left = -f32::from(offset.x);
        let room = f32::from(self.horizontal.bounds().size.width) - NUMBER_WIDTH;
        let left = if start < left || width > room {
            start
        } else {
            left.max(start + width - room)
        };
        self.horizontal.set_offset(gpui::point(px(-left), offset.y));
    }

    fn move_selection(&mut self, rows: isize, columns: isize, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        let cell = match self.selection {
            None => Cell { row: 0, column: 0 },
            Some(selection) => Cell {
                row: selection.head.row.saturating_add_signed(rows),
                column: selection.head.column.saturating_add_signed(columns),
            },
        };
        let cell = Cell {
            row: cell.row.min(self.row_count().saturating_sub(1)),
            column: cell.column.min(self.columns.len().saturating_sub(1)),
        };
        self.select(cell, false, cx);
        self.scroll_to(cell);
    }

    /// Opens an editor in the cell, or a window when the value has several lines.
    pub fn edit(&mut self, cell: Cell, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.value(cell).cloned();
        let text = value.flatten().unwrap_or_default();
        if !self.can_edit(cell.row) || is_long(&text) {
            self.open_value(cell, window, cx);
            return;
        }
        self.finish_editing(true, window, cx);
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_text(text, window, cx);
            editor.select_all(&editor::actions::SelectAll, window, cx);
            editor
        });
        window.focus(&editor.focus_handle(cx), cx);
        self.select(cell, false, cx);
        self.scroll_to(cell);
        self.editing = Some(CellEditor { cell, editor });
        cx.notify();
    }

    /// Shows the whole value in a window of its own.
    fn open_value(&mut self, cell: Cell, window: &mut Window, cx: &mut Context<Self>) {
        let Some(column) = self.result.columns.get(cell.column) else {
            return;
        };
        let title = column.name.clone();
        let text = self.value(cell).cloned().flatten().unwrap_or_default();
        let grid = self.can_edit(cell.row).then(|| cx.weak_entity());
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    ValueDialog::new(title, text, grid, cell, window, cx)
                });
            })
            .log_err();
    }

    fn finish_editing(&mut self, keeps: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(CellEditor { cell, editor }) = self.editing.take() else {
            return;
        };
        window.focus(&self.focus_handle, cx);
        if keeps {
            let text = editor.read(cx).text(cx);
            // An editor that was opened and left does not turn NULL or a default into a text.
            let previous = self.value(cell).cloned().flatten().unwrap_or_default();
            if text != previous {
                self.set_value(cell, Some(text), cx);
            }
        }
        cx.notify();
    }

    pub fn set_value(&mut self, cell: Cell, value: Option<String>, cx: &mut Context<Self>) {
        if !self.can_edit(cell.row) {
            return;
        }
        self.edits
            .set(&self.result.rows, cell.row, cell.column, value);
        cx.emit(GridEvent::Edited);
        cx.notify();
    }

    pub fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_insert {
            return;
        }
        self.finish_editing(true, window, cx);
        let row = self.edits.insert(self.result.rows.len());
        let cell = Cell { row, column: 0 };
        self.select(cell, false, cx);
        self.scroll_to(cell);
        cx.emit(GridEvent::Edited);
        cx.notify();
    }

    pub fn can_delete_selected(&self) -> bool {
        self.selection.is_some_and(|selection| {
            self.keys.is_some() || *selection.rows().start() >= self.result.rows.len()
        })
    }

    pub fn delete_selected(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.selection.filter(|_| self.can_delete_selected()) else {
            return;
        };
        self.edits
            .toggle_deleted(self.result.rows.len(), selection.rows());
        self.editing = None;
        if *selection.rows().end() >= self.row_count() {
            self.selection = None;
        }
        cx.emit(GridEvent::Edited);
        cx.notify();
    }

    fn set_selected_to_null(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.selection else {
            return;
        };
        for row in selection.rows() {
            for column in selection.columns() {
                self.set_value(Cell { row, column }, None, cx);
            }
        }
    }

    fn selected_cells(&self, selection: Selection) -> Vec<Vec<Option<String>>> {
        selection
            .rows()
            .map(|row| {
                selection
                    .columns()
                    .map(|column| self.value(Cell { row, column }).cloned().flatten())
                    .collect()
            })
            .collect()
    }

    fn copy(&mut self, _: &CopyCells, _: &mut Window, cx: &mut Context<Self>) {
        let Some(selection) = self.selection else {
            return;
        };
        let cells = self.selected_cells(selection);
        let text = match cells.as_slice() {
            // One value is copied as it is.
            [row] if row.len() == 1 => row.iter().flatten().cloned().collect(),
            rows => tab_separated(rows.iter().map(|row| {
                row.iter()
                    .map(|cell| cell.as_deref().unwrap_or(""))
                    .collect()
            })),
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// The selected cells in another format, or all rows without a selection of several cells.
    pub fn copy_as(&mut self, format: ExportFormat, cx: &mut Context<Self>) {
        let selection = self
            .selection
            .filter(|selection| selection.anchor != selection.head);
        let text = match selection {
            Some(selection) => {
                let cells = self.selected_cells(selection);
                let columns: Vec<ResultColumn> = selection
                    .columns()
                    .filter_map(|column| self.result.columns.get(column).cloned())
                    .collect();
                export(
                    format,
                    &ExportData {
                        driver: self.driver,
                        columns: &columns,
                        rows: cells.iter().map(Vec::as_slice).collect(),
                        target: self.target.clone(),
                    },
                )
            }
            None => export_result(format, self.driver, &self.target, &self.result),
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn deploy_context_menu(
        &mut self,
        cell: Cell,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_inside = self.selection.is_some_and(|selection| {
            selection.rows().contains(&cell.row) && selection.columns().contains(&cell.column)
        });
        if !is_inside {
            self.select(cell, false, cx);
        }
        let grid = cx.weak_entity();
        let entry =
            |label: &'static str,
             is_enabled: bool,
             handler: Box<dyn Fn(&mut Self, &mut Window, &mut Context<Self>)>| {
                let grid = grid.clone();
                ContextMenuEntry::new(label)
                    .disabled(!is_enabled)
                    .handler(move |window, cx| {
                        grid.update(cx, |grid, cx| handler(grid, window, cx))
                            .log_err();
                    })
            };
        let can_edit = self.can_edit(cell.row);
        let mut entries = vec![
            entry(
                "Copy",
                true,
                Box::new(|grid, window, cx| grid.copy(&CopyCells, window, cx)),
            ),
            entry(
                "Copy as CSV",
                true,
                Box::new(|grid, _, cx| grid.copy_as(ExportFormat::Csv, cx)),
            ),
            entry(
                "Copy as JSON",
                true,
                Box::new(|grid, _, cx| grid.copy_as(ExportFormat::Json, cx)),
            ),
            entry(
                "Copy as SQL Inserts",
                true,
                Box::new(|grid, _, cx| grid.copy_as(ExportFormat::SqlInserts, cx)),
            ),
            entry(
                if can_edit {
                    "Edit Value in Window…"
                } else {
                    "View Value…"
                },
                true,
                Box::new(move |grid, window, cx| grid.open_value(cell, window, cx)),
            ),
        ];
        if self.can_insert || self.keys.is_some() {
            let is_deleted = self.edits.is_deleted(cell.row);
            entries.extend([
                entry(
                    "Set to NULL",
                    can_edit,
                    Box::new(|grid, _, cx| grid.set_selected_to_null(cx)),
                ),
                entry(
                    "Add Row",
                    self.can_insert,
                    Box::new(|grid, window, cx| grid.add_row(window, cx)),
                ),
                entry(
                    if is_deleted {
                        "Keep Rows"
                    } else {
                        "Delete Rows"
                    },
                    self.can_delete_selected(),
                    Box::new(|grid, _, cx| grid.delete_selected(cx)),
                ),
            ]);
        }
        let menu = ContextMenu::build(window, cx, |menu, _, _| {
            entries
                .into_iter()
                .fold(menu, |menu, entry| menu.item(entry))
        });
        window.focus(&menu.focus_handle(cx), cx);
        let subscription = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.context_menu = None;
            cx.notify();
        });
        self.context_menu = Some((menu, position, subscription));
        cx.notify();
    }

    fn widths(&self) -> Vec<f32> {
        self.columns.iter().map(|column| column.width).collect()
    }

    /// The columns in sight, and the width of the ones before them.
    fn columns_in_sight(&self) -> (std::ops::Range<usize>, f32) {
        let left = -f32::from(self.horizontal.offset().x);
        // Not known before the first layout.
        let width = match f32::from(self.horizontal.bounds().size.width) {
            width if width > 0. => width,
            _ => 2000.,
        };
        visible_columns(&self.widths(), left, left + width)
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (range, before) = self.columns_in_sight();
        let colors = cx.theme().colors().clone();
        let mut cells = Vec::new();
        for index in range {
            let (Some(column), Some(layout)) =
                (self.result.columns.get(index), self.columns.get(index))
            else {
                continue;
            };
            let place = self.sort.iter().position(|key| key.column == column.name);
            let sort = place.and_then(|place| self.sort.get(place));
            let name = column.name.clone();
            let selector = format!("database-column-{name}");
            let is_sortable = self.is_sortable;
            let tooltip = if column.type_name.is_empty() {
                column.name.clone()
            } else {
                format!("{}: {}", column.name, column.type_name)
            };
            cells.push(
                h_flex()
                    .id(("database-column", index))
                    .debug_selector(move || selector)
                    .relative()
                    .flex_none()
                    .w(px(layout.width))
                    .h_full()
                    .px_2()
                    .gap_1()
                    .border_r_1()
                    .border_color(colors.border_variant)
                    .overflow_hidden()
                    .child(
                        Label::new(column.name.clone())
                            .size(LabelSize::Small)
                            .single_line()
                            .truncate(),
                    )
                    .children(sort.map(|key| {
                        Icon::new(if key.descending {
                            IconName::ArrowDown
                        } else {
                            IconName::ArrowUp
                        })
                        .size(IconSize::XSmall)
                        .color(Color::Accent)
                    }))
                    .when(self.sort.len() > 1, |this| {
                        this.children(place.map(|place| {
                            Label::new((place + 1).to_string())
                                .size(LabelSize::XSmall)
                                .color(Color::Muted)
                        }))
                    })
                    .tooltip(Tooltip::text(tooltip))
                    .when(is_sortable, |this| {
                        this.cursor_pointer().on_click(cx.listener(
                            move |_, event: &gpui::ClickEvent, _, cx| {
                                cx.emit(GridEvent::SortClicked {
                                    column: name.clone(),
                                    is_added: event.modifiers().shift,
                                });
                            },
                        ))
                    })
                    .child(
                        div()
                            .id(("database-resize", index))
                            .absolute()
                            .right_0()
                            .top_0()
                            .h_full()
                            .w(px(6.))
                            .cursor_col_resize()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(column) = this.columns.get(index) {
                                        this.resizing = Some(Resizing {
                                            column: index,
                                            start: event.position.x,
                                            width: column.width,
                                        });
                                    }
                                }),
                            )
                            // The click must not sort.
                            .on_click(|_, _, cx| cx.stop_propagation()),
                    ),
            );
        }
        h_flex()
            .relative()
            .flex_none()
            .h(px(ROW_HEIGHT))
            .bg(colors.title_bar_background)
            .border_b_1()
            .border_color(colors.border)
            .child(div().flex_none().w(px(NUMBER_WIDTH + before)))
            .children(cells)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left(-self.horizontal.offset().x)
                    .h_full()
                    .w(px(NUMBER_WIDTH))
                    .bg(colors.title_bar_background)
                    .border_r_1()
                    .border_color(colors.border),
            )
    }

    fn render_rows(
        &mut self,
        range: std::ops::Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let (columns, before) = self.columns_in_sight();
        range
            .map(|row| self.render_row(row, columns.clone(), before, cx))
            .collect()
    }

    fn render_row(
        &self,
        row: usize,
        columns: std::ops::Range<usize>,
        before: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors().clone();
        let status = cx.theme().status().clone();
        let is_new = row >= self.result.rows.len();
        let is_deleted = self.edits.is_deleted(row);
        let background = if is_deleted {
            status.deleted_background
        } else if is_new {
            status.created_background
        } else {
            colors.editor_background
        };
        let mut cells = Vec::new();
        for column in columns {
            let Some(layout) = self.columns.get(column) else {
                continue;
            };
            let cell = Cell { row, column };
            let editor = self
                .editing
                .as_ref()
                .filter(|editing| editing.cell == cell)
                .map(|editing| editing.editor.clone());
            let value = self.value(cell);
            let is_changed = !is_new
                && self
                    .edits
                    .value(self.result.rows.len(), row, column)
                    .is_some();
            let is_selected = self.selection.is_some_and(|selection| {
                selection.rows().contains(&row) && selection.columns().contains(&column)
            });
            let (text, color) = match value {
                Some(Some(value)) => (shown_text(value), Color::Default),
                Some(None) => ("NULL".to_owned(), Color::Muted),
                None => ("default".to_owned(), Color::Muted),
            };
            cells.push(
                h_flex()
                    .id(("database-cell", column))
                    .debug_selector(move || format!("database-cell-{row}-{column}"))
                    .flex_none()
                    .w(px(layout.width))
                    .h_full()
                    .px_2()
                    .border_r_1()
                    .border_color(colors.border_variant)
                    .overflow_hidden()
                    .when(layout.is_numeric && editor.is_none(), |this| {
                        this.justify_end()
                    })
                    .when(is_changed, |this| this.bg(status.modified_background))
                    .when(is_selected, |this| this.bg(colors.element_selected))
                    .map(|this| match editor {
                        Some(editor) => this.child(editor),
                        None => this
                            .child(
                                Label::new(text)
                                    .size(LabelSize::Small)
                                    .single_line()
                                    .color(color)
                                    .when(is_deleted, |label| label.strikethrough())
                                    .truncate(),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                    this.finish_editing(true, window, cx);
                                    window.focus(&this.focus_handle, cx);
                                    this.select(cell, event.modifiers.shift, cx);
                                    this.is_selecting = true;
                                    if event.click_count == 2 {
                                        this.is_selecting = false;
                                        this.edit(cell, window, cx);
                                    }
                                    cx.stop_propagation();
                                }),
                            )
                            .on_mouse_move(cx.listener(
                                move |this, event: &MouseMoveEvent, _, cx| {
                                    if this.is_selecting && event.dragging() {
                                        this.select(cell, true, cx);
                                    }
                                },
                            ))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                    this.finish_editing(true, window, cx);
                                    this.deploy_context_menu(cell, event.position, window, cx);
                                    cx.stop_propagation();
                                }),
                            ),
                    }),
            );
        }
        let number = if is_new {
            "+".to_owned()
        } else {
            (self.first_row + row as u64).to_string()
        };
        let last_column = self.columns.len().saturating_sub(1);
        h_flex()
            .id(("database-grid-row", row))
            .relative()
            .h(px(ROW_HEIGHT))
            .w_full()
            .bg(background)
            .border_b_1()
            .border_color(colors.border_variant)
            .child(div().flex_none().w(px(NUMBER_WIDTH + before)))
            .children(cells)
            .child(
                h_flex()
                    .absolute()
                    .top_0()
                    .left(-self.horizontal.offset().x)
                    .h_full()
                    .w(px(NUMBER_WIDTH))
                    .px_2()
                    .justify_end()
                    .bg(colors.panel_background)
                    .border_r_1()
                    .border_color(colors.border)
                    .child(
                        Label::new(number)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    // The whole row.
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            this.finish_editing(true, window, cx);
                            window.focus(&this.focus_handle, cx);
                            this.select(Cell { row, column: 0 }, event.modifiers.shift, cx);
                            this.select(
                                Cell {
                                    row,
                                    column: last_column,
                                },
                                true,
                                cx,
                            );
                            cx.stop_propagation();
                        }),
                    ),
            )
            .into_any_element()
    }

    fn mouse_moved(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(resizing) = &self.resizing else {
            return;
        };
        if !event.dragging() {
            self.resizing = None;
            return;
        }
        let width = resizing.width + f32::from(event.position.x - resizing.start);
        if let Some(column) = self.columns.get_mut(resizing.column) {
            column.width = width.max(MIN_COLUMN_WIDTH / 2.);
            cx.notify();
        }
    }

    fn mouse_released(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.resizing = None;
        self.is_selecting = false;
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            self.finish_editing(true, window, cx);
        } else if let Some(selection) = self.selection {
            self.edit(selection.head, window, cx);
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            self.finish_editing(false, window, cx);
        } else {
            cx.propagate();
        }
    }

    /// Goes on to the next cell of the row while editing.
    fn edit_neighbor(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cell) = self.editing.as_ref().map(|editing| editing.cell) else {
            cx.propagate();
            return;
        };
        self.finish_editing(true, window, cx);
        let column = cell.column.saturating_add_signed(step);
        if column < self.columns.len() {
            self.edit(Cell { column, ..cell }, window, cx);
        }
    }

    #[cfg(test)]
    pub fn drawn_columns_for_test(&self) -> std::ops::Range<usize> {
        self.columns_in_sight().0
    }

    #[cfg(test)]
    pub fn editor_for_test(&self) -> Option<Entity<Editor>> {
        self.editing.as_ref().map(|editing| editing.editor.clone())
    }

    #[cfg(test)]
    pub fn scroll_for_test(&mut self, cell: Cell, cx: &mut Context<Self>) {
        self.scroll_to(cell);
        cx.notify();
    }
}

pub(crate) fn export_result(
    format: ExportFormat,
    driver: DbDriver,
    target: &str,
    result: &QueryResult,
) -> String {
    export(
        format,
        &ExportData {
            driver,
            columns: &result.columns,
            rows: result.rows.iter().map(Vec::as_slice).collect(),
            target: target.to_owned(),
        },
    )
}

impl EventEmitter<GridEvent> for Grid {}

impl Focusable for Grid {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Grid {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let total = NUMBER_WIDTH + self.widths().iter().sum::<f32>();
        let context = if self.editing.is_some() {
            "DatabaseGrid"
        } else {
            "DatabaseGrid menu"
        };
        let header = self.render_header(cx).into_any_element();
        div()
            .id("database-grid")
            .debug_selector(|| "database-grid".into())
            .key_context(context)
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .overflow_hidden()
            .on_action(
                cx.listener(|this, _: &menu::SelectNext, _, cx| this.move_selection(1, 0, cx)),
            )
            .on_action(
                cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.move_selection(-1, 0, cx)),
            )
            .on_action(
                cx.listener(|this, _: &menu::SelectChild, _, cx| this.move_selection(0, 1, cx)),
            )
            .on_action(
                cx.listener(|this, _: &menu::SelectParent, _, cx| this.move_selection(0, -1, cx)),
            )
            .on_action(cx.listener(|this, _: &menu::SelectFirst, _, cx| {
                this.move_selection(isize::MIN, 0, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectLast, _, cx| {
                this.move_selection(isize::MAX, 0, cx)
            }))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::copy))
            .capture_action(cx.listener(|this, _: &editor::actions::Tab, window, cx| {
                this.edit_neighbor(1, window, cx)
            }))
            .capture_action(
                cx.listener(|this, _: &editor::actions::Backtab, window, cx| {
                    this.edit_neighbor(-1, window, cx)
                }),
            )
            .on_mouse_move(cx.listener(Self::mouse_moved))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_released))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_released))
            .child(
                div()
                    .id("database-grid-columns")
                    .size_full()
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .track_scroll(&self.horizontal)
                    .child(
                        v_flex()
                            .w(px(total))
                            .min_w_full()
                            .h_full()
                            .child(header)
                            .child(
                                uniform_list(
                                    "database-grid-rows",
                                    self.row_count(),
                                    cx.processor(Self::render_rows),
                                )
                                .track_scroll(&self.vertical)
                                .flex_1()
                                .w_full(),
                            ),
                    ),
            )
            .custom_scrollbars(
                Scrollbars::new(ScrollAxes::Horizontal)
                    .id("database-grid-horizontal")
                    .tracked_scroll_handle(&self.horizontal),
                window,
                cx,
            )
            .custom_scrollbars(
                Scrollbars::new(ScrollAxes::Vertical)
                    .id("database-grid-vertical")
                    .tracked_scroll_handle(&self.vertical),
                window,
                cx,
            )
            .children(self.context_menu.as_ref().map(|(menu, position, _)| {
                deferred(
                    anchored()
                        .position(*position)
                        .anchor(gpui::Anchor::TopLeft)
                        .child(menu.clone()),
                )
                .with_priority(1)
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_columns_in_sight_are_drawn() {
        let widths = [100.; 1000];
        assert_eq!(visible_columns(&widths, 0., 350.), (0..4, 0.));
        assert_eq!(visible_columns(&widths, 250., 450.), (2..5, 200.));
        assert_eq!(
            visible_columns(&widths, 99_950., 100_300.),
            (999..1000, 99_900.)
        );
        assert_eq!(visible_columns(&[], 0., 100.), (0..0, 0.));
    }

    #[test]
    fn cells_are_shown_on_one_line_and_copied_for_spreadsheets() {
        assert_eq!(shown_text("a\nb\tc"), "a↵b c");
        assert_eq!(shown_text(&"x".repeat(500)).chars().count(), 201);
        assert_eq!(
            tab_separated([vec!["a", "b\tc"], vec!["say \"x\"", ""]].into_iter()),
            "a\t\"b\tc\"\n\"say \"\"x\"\"\"\t"
        );
    }
}
