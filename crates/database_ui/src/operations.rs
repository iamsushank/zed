//! What the menus of the tree do with tables and other objects.

use crate::{
    confirm,
    console::open_console,
    dialogs::{frame, input},
    show_error,
    store::{DatabaseStore, SourceKey},
    table_view::TableView,
};
use database::{DbObject, sql};
use editor::Editor;
use gpui::{
    App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Task, WeakEntity, Window,
};
use language::Buffer;
use multi_buffer::MultiBuffer;
use ui::prelude::*;
use ui_input::InputField;
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

/// An object of a data source, and the window that shows what is done with it.
#[derive(Clone)]
pub(crate) struct Operations {
    pub workspace: WeakEntity<Workspace>,
    pub store: Entity<DatabaseStore>,
    pub source: SourceKey,
}

impl Operations {
    pub fn open_console(&self, window: &mut Window, cx: &mut App) {
        open_console(&self.workspace, self.source.clone(), window, cx);
    }

    pub fn open_table(
        &self,
        schema: &str,
        table: &str,
        kind: database::DbTableKind,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.workspace
            .update(cx, |workspace, cx| {
                TableView::open(
                    workspace,
                    self.source.clone(),
                    schema.to_owned(),
                    table.to_owned(),
                    kind,
                    window,
                    cx,
                );
            })
            .log_err();
    }

    /// Shows the statement that creates `object` in a tab that cannot be edited.
    pub fn show_ddl(&self, schema: String, object: DbObject, window: &mut Window, cx: &mut App) {
        let title = format!("{} [DDL]", object.name());
        let reading = self
            .store
            .update(cx, |store, cx| store.ddl(&self.source, schema, object, cx));
        let workspace = self.workspace.clone();
        window
            .spawn(cx, async move |cx| {
                let result = reading.await;
                let Some(text) = show_error(&workspace, "Cannot read the definition", result, cx)
                else {
                    return;
                };
                workspace
                    .update_in(cx, |workspace, window, cx| {
                        let buffer = cx.new(|cx| Buffer::local(text, cx));
                        let language = workspace
                            .project()
                            .read(cx)
                            .languages()
                            .language_for_name("SQL");
                        cx.spawn({
                            let buffer = buffer.downgrade();
                            async move |_, cx| {
                                // An extension may bring the language.
                                if let Ok(language) = language.await {
                                    buffer
                                        .update(cx, |buffer, cx| {
                                            buffer.set_language(Some(language), cx)
                                        })
                                        .ok();
                                }
                            }
                        })
                        .detach();
                        let buffer =
                            cx.new(|cx| MultiBuffer::singleton(buffer, cx).with_title(title));
                        let editor = cx.new(|cx| {
                            let mut editor = Editor::for_multibuffer(buffer, None, window, cx);
                            editor.set_read_only(true);
                            editor
                        });
                        workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
                    })
                    .log_err();
            })
            .detach();
    }

    fn source_name(&self, cx: &App) -> String {
        self.store
            .read(cx)
            .entry(&self.source)
            .map(|entry| entry.source.name.clone())
            .unwrap_or_default()
    }

    pub fn drop_object(&self, schema: String, object: DbObject, window: &mut Window, cx: &mut App) {
        let Some(driver) = self.store.read(cx).driver(&self.source) else {
            return;
        };
        let statement = sql::drop_statement(driver, &schema, &object);
        let title = format!("Drop the {} “{}”?", object.kind(), object.name());
        self.change(
            title,
            "Drop",
            schema,
            object.name().to_owned(),
            statement,
            window,
            cx,
        );
    }

    pub fn truncate(&self, schema: String, table: String, window: &mut Window, cx: &mut App) {
        let Some(driver) = self.store.read(cx).driver(&self.source) else {
            return;
        };
        let statement = sql::truncate_statement(driver, &schema, &table);
        let title = format!("Delete all rows of “{table}”?");
        self.change(title, "Truncate", schema, table, statement, window, cx);
    }

    /// Asks, runs `statement`, and reads the schema again.
    #[allow(clippy::too_many_arguments)]
    fn change(
        &self,
        title: String,
        answer: &'static str,
        schema: String,
        object: String,
        statement: String,
        window: &mut Window,
        cx: &mut App,
    ) {
        let detail = format!(
            "This cannot be undone.\nSource: {}\nSchema: {schema}\nObject: {object}\n\n{statement}",
            self.source_name(cx)
        );
        let this = self.clone();
        window
            .spawn(cx, async move |cx| {
                if !confirm(&title, &detail, answer, cx).await {
                    return;
                }
                let result = this
                    .store
                    .update(cx, |store, cx| {
                        store.change_schema(&this.source, schema, statement, cx)
                    })
                    .await;
                show_error(&this.workspace, "The database refused", result, cx);
            })
            .detach();
    }

    pub fn rename_dialog(
        &self,
        schema: String,
        object: DbObject,
        window: &mut Window,
        cx: &mut App,
    ) {
        let operations = self.clone();
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.toggle_modal(window, cx, |window, cx| RenameDialog {
                    field: input("New name", "", object.name(), 0, window, cx),
                    operations,
                    schema,
                    object,
                    error: None,
                    task: None,
                });
            })
            .log_err();
    }
}

pub(crate) struct RenameDialog {
    operations: Operations,
    schema: String,
    object: DbObject,
    pub field: Entity<InputField>,
    error: Option<String>,
    task: Option<Task<()>>,
}

impl RenameDialog {
    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.field.read(cx).text(cx);
        if self.task.is_some() {
            return;
        }
        if name.trim() == self.object.name() {
            cx.emit(DismissEvent);
            return;
        }
        let Operations { store, source, .. } = self.operations.clone();
        let schema = self.schema.clone();
        let renaming = store.update(cx, |store, cx| {
            let statement = store.rename_statement(&source, &schema, &self.object, &name)?;
            anyhow::Ok(store.change_schema(&source, schema, statement, cx))
        });
        let renaming = match renaming {
            Ok(renaming) => renaming,
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                cx.notify();
                return;
            }
        };
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = renaming.await;
            this.update(cx, |this, cx| {
                this.task = None;
                match result {
                    Ok(()) => cx.emit(DismissEvent),
                    Err(error) => this.error = Some(format!("{error:#}")),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

impl EventEmitter<DismissEvent> for RenameDialog {}
impl ModalView for RenameDialog {}

impl Focusable for RenameDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl Render for RenameDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        frame(
            format!("Rename the {} “{}”", self.object.kind(), self.object.name()),
            cx,
        )
        .key_context("DatabaseDialog")
        .on_action(cx.listener(Self::confirm))
        .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
        .child(self.field.clone())
        .child(crate::dialogs::hint(
            "Views, routines and programs that use the old name are not changed.",
        ))
        .children(self.error.as_ref().map(|error| {
            Label::new(error.clone())
                .size(LabelSize::Small)
                .color(Color::Error)
        }))
        .child(
            h_flex()
                .justify_end()
                .gap_2()
                .child(
                    ui::DialogButton::new("cancel", "Cancel")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                )
                .child(
                    ui::DialogButton::new("rename", "Rename")
                        .primary()
                        .disabled(self.task.is_some())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.confirm(&menu::Confirm, window, cx)
                        })),
                ),
        )
    }
}
