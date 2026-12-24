//! The rows of a table or view, page by page, and changes to them.

use crate::{
    AddRow, DeleteRows, RefreshRows, RevertChanges, SubmitChanges, confirm,
    connection::{Connection, Work, is_cancelled},
    console::export_menu,
    grid::{Grid, GridEvent, export_result},
    save_text, show_message,
    store::{DatabaseStore, SourceKey},
};
use anyhow::{Result, anyhow};
use database::{
    CancellationToken, DbDriver, DbRowEdit, DbTableKind, Limits, QueryResult, SortKey,
    TableDetails, TablePageRequest, Truncation, duration_text, export::ExportFormat, sql,
};
use editor::Editor;
use gpui::{
    App, Entity, EventEmitter, FocusHandle, Focusable, SharedString, Subscription, Task,
    WeakEntity, Window,
};
use project::Project;
use std::sync::Arc;
use ui::{SpinnerLabel, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    Workspace,
    item::{Item, ItemEvent, SaveOptions},
};

pub(crate) const PAGE_ROWS: usize = 500;
const PAGE_LIMITS: Limits = Limits {
    rows: PAGE_ROWS,
    bytes: 32 << 20,
};
/// What a file of an export holds at most; the rows are in memory until they are written.
const EXPORT_LIMITS: Limits = Limits {
    rows: 1_000_000,
    bytes: 256 << 20,
};
/// How much of the statements a question shows.
const MAX_ASKED_STATEMENTS: usize = 10;

pub(crate) struct TableView {
    workspace: WeakEntity<Workspace>,
    store: Entity<DatabaseStore>,
    source: SourceKey,
    schema: String,
    table: String,
    kind: DbTableKind,
    driver: DbDriver,
    is_read_only: bool,
    connection: Entity<Connection>,
    details: Option<Arc<TableDetails>>,
    grid: Entity<Grid>,
    filter: Entity<Editor>,
    /// The condition of the rows that are shown.
    applied_filter: Option<String>,
    sort: Vec<SortKey>,
    offset: u64,
    error: Option<String>,
    running: Option<CancellationToken>,
    is_submitting: bool,
    preview: Option<Entity<Editor>>,
    _subscriptions: Vec<Subscription>,
}

impl TableView {
    pub fn open(
        workspace: &mut Workspace,
        source: SourceKey,
        schema: String,
        table: String,
        kind: DbTableKind,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Option<Entity<Self>> {
        let known = workspace.items_of_type::<Self>(cx).find(|view| {
            let view = view.read(cx);
            view.source == source && view.schema == schema && view.table == table
        });
        if let Some(view) = known {
            workspace.activate_item(&view, true, true, window, cx);
            return Some(view);
        }
        let store = DatabaseStore::for_project(&workspace.project().clone(), cx);
        if let Some(reason) = store.read(cx).unsupported_reason(cx) {
            show_message(workspace, reason, cx);
            return None;
        }
        let entry = store.read(cx).entry(&source)?;
        let driver = entry.source.driver;
        let is_read_only = entry.source.read_only;
        let handle = cx.weak_entity();
        let view = cx.new(|cx| {
            let connection =
                cx.new(|cx| Connection::new(store.downgrade(), source.clone(), None, cx));
            let target = sql::qualified(driver, &schema, &table);
            let empty = Arc::new(QueryResult::default());
            let grid = cx.new(|cx| {
                let mut grid = Grid::new(handle.clone(), driver, target, empty, cx);
                grid.set_sort(Vec::new(), cx);
                grid
            });
            let filter = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Condition, for example id > 10", window, cx);
                editor.set_show_edit_predictions(Some(false), window, cx);
                editor
            });
            let subscriptions = vec![
                cx.observe(&connection, |_, _, cx| cx.notify()),
                cx.subscribe_in(&grid, window, Self::on_grid_event),
            ];
            let mut this = Self {
                workspace: handle,
                store: store.clone(),
                source,
                schema,
                table,
                kind,
                driver,
                is_read_only,
                connection,
                details: None,
                grid,
                filter,
                applied_filter: None,
                sort: Vec::new(),
                offset: 0,
                error: None,
                running: None,
                is_submitting: false,
                preview: None,
                _subscriptions: subscriptions,
            };
            this.load(cx);
            this
        });
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
        Some(view)
    }

    fn on_grid_event(
        &mut self,
        _: &Entity<Grid>,
        event: &GridEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            GridEvent::SortClicked { column, is_added } => self.sort_by(column, *is_added, cx),
            GridEvent::Edited => {
                self.update_preview(window, cx);
                cx.emit(ItemEvent::UpdateTab);
                cx.notify();
            }
        }
    }

    /// Goes from ascending to descending to the order of the database.
    fn sort_by(&mut self, column: &str, is_added: bool, cx: &mut Context<Self>) {
        if !self.can_leave_page(cx) {
            return;
        }
        let place = self.sort.iter().position(|key| key.column == column);
        let known = place.map(|place| self.sort.remove(place));
        if !is_added {
            self.sort.clear();
        }
        let next = match known {
            None => Some(false),
            Some(key) if !key.descending => Some(true),
            Some(_) => None,
        };
        if let Some(descending) = next {
            let place = place.unwrap_or(self.sort.len()).min(self.sort.len());
            self.sort.insert(
                place,
                SortKey {
                    column: column.to_owned(),
                    descending,
                },
            );
        }
        self.offset = 0;
        self.load(cx);
    }

    /// Other rows would take the changes away that were not submitted.
    fn can_leave_page(&mut self, cx: &mut Context<Self>) -> bool {
        if self.running.is_some() || self.is_submitting {
            return false;
        }
        if self.has_changes(cx) {
            self.error = Some("Submit or revert the changes first".into());
            cx.notify();
            return false;
        }
        true
    }

    fn has_changes(&self, cx: &App) -> bool {
        !self.grid.read(cx).edits().is_empty()
    }

    fn request(&self, limits: Limits, offset: u64) -> TablePageRequest {
        TablePageRequest {
            table: self.table.clone(),
            filter: self.applied_filter.clone(),
            sort: self.sort.clone(),
            offset,
            limits,
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let cancel = CancellationToken::new();
        self.running = Some(cancel.clone());
        self.error = None;
        cx.notify();
        let request = self.request(PAGE_LIMITS, self.offset);
        let schema = self.schema.clone();
        let known = self.details.clone();
        let work: Work<(Arc<TableDetails>, QueryResult)> = Box::new(move |session, cancel| {
            Box::pin(async move {
                let details = match known {
                    Some(details) => details,
                    None => Arc::new(session.table_details(&schema, &request.table).await?),
                };
                let page = session
                    .table_page(&schema, &request, &details.columns, &cancel)
                    .await?;
                Ok((details, page))
            })
        });
        let connection = self.connection.clone();
        cx.spawn(async move |this, cx| {
            let loading = connection.update(cx, |connection, cx| connection.run(cancel, work, cx));
            let result = loading.await;
            this.update(cx, |this, cx| {
                this.running = None;
                match result {
                    Ok((details, page)) => this.show_page(details, page, cx),
                    // The rows that were there stay.
                    Err(error) if is_cancelled(&error) => {
                        this.error = Some("Stopped".into());
                    }
                    Err(error) => this.error = Some(format!("{error:#}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn show_page(&mut self, details: Arc<TableDetails>, page: QueryResult, cx: &mut Context<Self>) {
        if self.details.is_none() {
            self.store.update(cx, |store, cx| {
                store.set_details(&self.source, &self.schema, &self.table, details.clone(), cx)
            });
        }
        let can_change = !self.is_read_only && self.kind == DbTableKind::Table;
        let keys: Option<Vec<usize>> = details
            .columns
            .iter()
            .filter(|column| column.primary_key)
            .map(|key| {
                page.columns
                    .iter()
                    .position(|column| column.name == key.name)
            })
            .collect();
        let keys = keys.filter(|keys| can_change && !keys.is_empty());
        self.details = Some(details);
        let (offset, sort) = (self.offset, self.sort.clone());
        self.grid.update(cx, |grid, cx| {
            grid.set_result(Arc::new(page), offset + 1, cx);
            grid.set_sort(sort, cx);
            grid.set_editable(keys, can_change, cx);
        });
        self.preview = None;
    }

    fn apply_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_leave_page(cx) {
            return;
        }
        let text = self.filter.read(cx).text(cx).trim().to_owned();
        self.applied_filter = (!text.is_empty()).then_some(text);
        self.offset = 0;
        self.load(cx);
        window.focus(&self.grid.focus_handle(cx), cx);
    }

    fn refresh(&mut self, _: &RefreshRows, _: &mut Window, cx: &mut Context<Self>) {
        if self.can_leave_page(cx) {
            // The columns may have changed too.
            self.details = None;
            self.load(cx);
        }
    }

    fn has_more(&self, cx: &App) -> bool {
        self.grid.read(cx).result().truncation.is_some()
    }

    fn go_to(&mut self, offset: u64, cx: &mut Context<Self>) {
        if self.can_leave_page(cx) {
            self.offset = offset;
            self.load(cx);
        }
    }

    fn next_page(&mut self, cx: &mut Context<Self>) {
        // Fewer rows than a page has are shown when they are large.
        let count = self.grid.read(cx).result().rows.len() as u64;
        self.go_to(self.offset + count, cx);
    }

    fn previous_page(&mut self, cx: &mut Context<Self>) {
        self.go_to(self.offset.saturating_sub(PAGE_ROWS as u64), cx);
    }

    fn row_edits(&self, cx: &App) -> Vec<DbRowEdit> {
        let grid = self.grid.read(cx);
        let result = grid.result();
        let keys: Vec<usize> = self
            .details
            .iter()
            .flat_map(|details| &details.columns)
            .filter(|column| column.primary_key)
            .filter_map(|key| {
                result
                    .columns
                    .iter()
                    .position(|column| column.name == key.name)
            })
            .collect();
        grid.edits().row_edits(&result.columns, &keys, &result.rows)
    }

    /// The statements of the changes, for people to read.
    pub fn statements(&self, cx: &App) -> Result<Vec<String>> {
        let binary: Vec<String> = self
            .details
            .iter()
            .flat_map(|details| &details.columns)
            .filter(|column| sql::binary_column(self.driver, &column.data_type))
            .map(|column| column.name.clone())
            .collect();
        self.row_edits(cx)
            .iter()
            .map(|edit| {
                let statement =
                    sql::edit_statement(self.driver, &self.schema, &self.table, edit, &binary)?;
                Ok(format!("{statement};"))
            })
            .collect()
    }

    fn preview_text(&self, cx: &App) -> String {
        match self.statements(cx) {
            Ok(statements) => statements.join("\n"),
            Err(error) => format!("-- {error}"),
        }
    }

    fn update_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_changes(cx) {
            self.preview = None;
        }
        if let Some(preview) = self.preview.clone() {
            let text = self.preview_text(cx);
            preview.update(cx, |editor, cx| editor.set_text(text, window, cx));
        }
    }

    pub fn toggle_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.preview = if self.preview.is_some() {
            None
        } else {
            let text = self.preview_text(cx);
            Some(cx.new(|cx| {
                let mut editor = Editor::multi_line(window, cx);
                editor.set_show_edit_predictions(Some(false), window, cx);
                editor.set_text(text, window, cx);
                editor.set_read_only(true);
                editor
            }))
        };
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) -> Task<Result<()>> {
        let edits = self.row_edits(cx);
        let Some(details) = self.details.clone().filter(|_| !edits.is_empty()) else {
            return Task::ready(Ok(()));
        };
        if self.is_submitting || self.running.is_some() {
            return Task::ready(Err(anyhow!("The table is busy")));
        }
        self.is_submitting = true;
        self.error = None;
        cx.notify();
        let schema = self.schema.clone();
        let table = self.table.clone();
        let work: Work<u64> = Box::new(move |session, _| {
            Box::pin(async move {
                session
                    .submit(&schema, &table, &edits, &details.columns)
                    .await
            })
        });
        let running = self.connection.update(cx, |connection, cx| {
            connection.run(CancellationToken::new(), work, cx)
        });
        cx.spawn(async move |this, cx| {
            let result = running.await;
            this.update(cx, |this, cx| {
                this.is_submitting = false;
                cx.notify();
                match result {
                    Ok(_) => {
                        this.grid.update(cx, |grid, cx| grid.revert(cx));
                        this.load(cx);
                        Ok(())
                    }
                    Err(error) => {
                        this.error = Some(format!("Nothing was changed: {error:#}"));
                        Err(error)
                    }
                }
            })?
        })
    }

    fn submit_changes(&mut self, _: &SubmitChanges, _: &mut Window, cx: &mut Context<Self>) {
        let submitting = self.submit(cx);
        // The view shows the error.
        cx.spawn(async move |_, _| {
            submitting.await.log_err();
        })
        .detach();
    }

    fn revert_changes(&mut self, _: &RevertChanges, _: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        self.grid.update(cx, |grid, cx| grid.revert(cx));
        cx.notify();
    }

    fn add_row(&mut self, _: &AddRow, window: &mut Window, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, cx| grid.add_row(window, cx));
    }

    fn delete_rows(&mut self, _: &DeleteRows, _: &mut Window, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, cx| grid.delete_selected(cx));
    }

    /// Writes all rows of the filter to a file, not only the page.
    pub fn export(&mut self, format: ExportFormat, window: &mut Window, cx: &mut Context<Self>) {
        let Some(details) = self.details.clone() else {
            return;
        };
        let request = self.request(EXPORT_LIMITS, 0);
        let schema = self.schema.clone();
        let cancel = CancellationToken::new();
        let work: Work<QueryResult> = Box::new(move |session, cancel| {
            Box::pin(async move {
                let result = session
                    .table_page(&schema, &request, &details.columns, &cancel)
                    .await?;
                if result.truncation.is_some() {
                    let limit = match result.truncation {
                        Some(Truncation::Bytes) => {
                            format!("{} MB", EXPORT_LIMITS.bytes >> 20)
                        }
                        _ => format!("{} rows", EXPORT_LIMITS.rows),
                    };
                    // A file that lacks rows would look complete.
                    return Err(database::Error::invalid(format!(
                        "The table has more than {limit}. Set a condition to export a part of it"
                    )));
                }
                Ok(result)
            })
        });
        let target = sql::qualified(self.driver, &self.schema, &self.table);
        let driver = self.driver;
        let connection = self.connection.clone();
        let text = cx.spawn(async move |_, cx| {
            let result = connection
                .update(cx, |connection, cx| connection.run(cancel, work, cx))
                .await?;
            let text = cx
                .background_spawn(async move { export_result(format, driver, &target, &result) })
                .await;
            Ok(text)
        });
        save_text(
            &self.workspace,
            format!("{}.{}", self.table, format.extension()),
            text,
            false,
            window,
            cx,
        );
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let grid = self.grid.read(cx);
        let is_busy = self.running.is_some() || self.is_submitting;
        let changes = grid.edits().count();
        let can_delete = grid.can_delete_selected();
        let can_change = !self.is_read_only && self.kind == DbTableKind::Table;
        let count = grid.result().rows.len() as u64;
        let has_more = self.has_more(cx);
        let page = if count == 0 {
            "No rows".to_owned()
        } else {
            let more = if has_more { "+" } else { "" };
            format!(
                "{}–{} of {}{more} · {}",
                self.offset + 1,
                self.offset + count,
                self.offset + count,
                duration_text(grid.result().elapsed)
            )
        };
        let this = cx.weak_entity();
        h_flex()
            .flex_none()
            .px_2()
            .py_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(
                IconButton::new("database-previous-page", IconName::ChevronLeft)
                    .icon_size(IconSize::Small)
                    .disabled(is_busy || self.offset == 0)
                    .aria_label("Previous Page")
                    .tooltip(Tooltip::text("Previous Page"))
                    .on_click(cx.listener(|this, _, _, cx| this.previous_page(cx))),
            )
            .child(Label::new(page).size(LabelSize::Small).color(Color::Muted))
            .child(
                IconButton::new("database-next-page", IconName::ChevronRight)
                    .icon_size(IconSize::Small)
                    .disabled(is_busy || !has_more)
                    .aria_label("Next Page")
                    .tooltip(Tooltip::text("Next Page"))
                    .on_click(cx.listener(|this, _, _, cx| this.next_page(cx))),
            )
            .child(
                IconButton::new("database-refresh-rows", IconName::RotateCw)
                    .icon_size(IconSize::Small)
                    .disabled(is_busy)
                    .aria_label("Refresh")
                    .tooltip(Tooltip::text("Read the rows again"))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.refresh(&RefreshRows, window, cx)),
                    ),
            )
            .when(self.running.is_some(), |toolbar| {
                toolbar.child(SpinnerLabel::new()).child(
                    IconButton::new("database-stop-rows", IconName::Stop)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Error)
                        .aria_label("Stop")
                        .tooltip(Tooltip::text("Stop"))
                        .on_click(cx.listener(|this, _, _, _| {
                            if let Some(running) = &this.running {
                                running.cancel();
                            }
                        })),
                )
            })
            .when(can_change, |toolbar| {
                toolbar
                    .child(
                        IconButton::new("database-add-row", IconName::Plus)
                            .icon_size(IconSize::Small)
                            .disabled(is_busy)
                            .aria_label("Add Row")
                            .tooltip(Tooltip::text("Add Row"))
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.add_row(&AddRow, window, cx)
                                }),
                            ),
                    )
                    .child(
                        IconButton::new("database-delete-rows", IconName::Dash)
                            .icon_size(IconSize::Small)
                            .disabled(is_busy || !can_delete)
                            .aria_label("Delete Rows")
                            .tooltip(Tooltip::text("Mark the selected rows to be deleted"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.delete_rows(&DeleteRows, window, cx)
                            })),
                    )
            })
            .when(changes > 0, |toolbar| {
                toolbar
                    .child(
                        Button::new("database-preview", "Preview SQL")
                            .label_size(LabelSize::Small)
                            .toggle_state(self.preview.is_some())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_preview(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("database-submit", format!("Submit ({changes})"))
                            .label_size(LabelSize::Small)
                            .style(ButtonStyle::Filled)
                            .disabled(is_busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit_changes(&SubmitChanges, window, cx)
                            })),
                    )
                    .child(
                        Button::new("database-revert", "Revert")
                            .label_size(LabelSize::Small)
                            .disabled(is_busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.revert_changes(&RevertChanges, window, cx)
                            })),
                    )
            })
            .child(div().flex_1())
            .children(
                self.note(cx)
                    .map(|note| Label::new(note).size(LabelSize::Small).color(Color::Muted)),
            )
            .child(export_menu(
                "database-export-table",
                move |format, window, cx| {
                    this.update(cx, |this, cx| this.export(format, window, cx))
                        .log_err();
                },
            ))
    }

    /// Why rows cannot be changed.
    fn note(&self, _: &App) -> Option<&'static str> {
        let details = self.details.as_ref()?;
        if self.is_read_only {
            Some("Read-only data source")
        } else if self.kind != DbTableKind::Table {
            Some("Views cannot be changed")
        } else if !details.columns.iter().any(|column| column.primary_key) {
            Some("No primary key: rows can only be added")
        } else {
            None
        }
    }

    #[cfg(test)]
    pub fn grid(&self) -> &Entity<Grid> {
        &self.grid
    }

    #[cfg(test)]
    pub fn is_busy(&self) -> bool {
        self.running.is_some() || self.is_submitting
    }

    #[cfg(test)]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    #[cfg(test)]
    pub fn filter_for_test(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.filter
            .update(cx, |editor, cx| editor.set_text(text, window, cx));
        self.apply_filter(window, cx);
    }

    #[cfg(test)]
    pub fn next_page_for_test(&mut self, cx: &mut Context<Self>) {
        self.next_page(cx);
    }

    #[cfg(test)]
    pub fn sort_for_test(&mut self, column: &str, cx: &mut Context<Self>) {
        self.sort_by(column, false, cx);
    }

    #[cfg(test)]
    pub fn preview_for_test(&self) -> Option<&Entity<Editor>> {
        self.preview.as_ref()
    }
}

impl Drop for TableView {
    fn drop(&mut self) {
        if let Some(running) = &self.running {
            running.cancel();
        }
    }
}

impl EventEmitter<ItemEvent> for TableView {}

impl Focusable for TableView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.grid.focus_handle(cx)
    }
}

impl Render for TableView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("database-table")
            .debug_selector(|| "database-table".into())
            .key_context("DatabaseTable")
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .on_action(cx.listener(Self::refresh))
            .on_action(cx.listener(Self::submit_changes))
            .on_action(cx.listener(Self::revert_changes))
            .on_action(cx.listener(Self::add_row))
            .on_action(cx.listener(Self::delete_rows))
            .child(self.render_toolbar(cx))
            .child(
                h_flex()
                    .flex_none()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().colors().border)
                    .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                        this.apply_filter(window, cx)
                    }))
                    .child(
                        Label::new("WHERE")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(div().flex_1().child(self.filter.clone())),
            )
            .children(self.error.as_ref().map(|error| {
                div().flex_none().px_2().py_1().child(
                    Label::new(error.clone())
                        .size(LabelSize::Small)
                        .color(Color::Error),
                )
            }))
            .child(div().flex_1().min_h_0().w_full().child(self.grid.clone()))
            .children(self.preview.as_ref().map(|preview| {
                div()
                    .debug_selector(|| "database-preview".into())
                    .flex_none()
                    .h(px(160.))
                    .w_full()
                    .border_t_1()
                    .border_color(cx.theme().colors().border)
                    .child(preview.clone())
            }))
    }
}

impl Item for TableView {
    type Event = ItemEvent;

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        f(*event)
    }

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        self.table.clone().into()
    }

    fn tab_tooltip_text(&self, cx: &App) -> Option<SharedString> {
        let name = self
            .store
            .read(cx)
            .entry(&self.source)
            .map(|entry| entry.source.name.clone())
            .unwrap_or_default();
        Some(format!("{name} · {}.{}", self.schema, self.table).into())
    }

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(if self.kind == DbTableKind::Table {
            IconName::Table
        } else {
            IconName::Eye
        }))
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.has_changes(cx)
    }

    fn can_save(&self, cx: &App) -> bool {
        self.has_changes(cx)
    }

    /// Saving submits, after a question: “Save All” must not change a database by the way.
    fn save(
        &mut self,
        _: SaveOptions,
        _: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let statements = match self.statements(cx) {
            Ok(statements) => statements,
            Err(error) => return Task::ready(Err(error)),
        };
        let mut detail = statements
            .iter()
            .take(MAX_ASKED_STATEMENTS)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(rest) = statements.len().checked_sub(MAX_ASKED_STATEMENTS + 1) {
            detail.push_str(&format!("\n… and {} more", rest + 1));
        }
        let title = format!("Submit the changes to “{}.{}”?", self.schema, self.table);
        cx.spawn_in(window, async move |this, cx| {
            if !confirm(&title, &detail, "Submit", cx).await {
                anyhow::bail!("The changes were not submitted");
            }
            this.update(cx, |this, cx| this.submit(cx))?.await
        })
    }
}
