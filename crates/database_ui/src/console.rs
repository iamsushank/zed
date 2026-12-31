//! The SQL console of a data source.

use crate::{
    Commit, ExportResult, Rollback, RunStatement, ShowHistory, StopStatement,
    completion::SqlCompletions,
    confirm,
    connection::{Connection, Work, is_cancelled},
    grid::{Grid, export_result},
    history::HistoryPicker,
    save_text, show_error, show_message,
    store::{DatabaseStore, Load, SourceKey},
};
use anyhow::Result;
use chrono::{DateTime, Local};
use database::{
    CancellationToken, DbDriver, Limits, QueryResult, TransactionMode, Truncation, duration_text,
    export::ExportFormat,
    guard,
    split::{SqlStatement, statement_at, statements_in},
};
use editor::{Editor, EditorEvent, MultiBufferOffset};
use gpui::{
    App, Entity, EventEmitter, FocusHandle, Focusable, MouseButton, MouseMoveEvent, Pixels,
    SharedString, Subscription, Task, WeakEntity, Window,
};
use language::Buffer;
use project::Project;
use std::{path::PathBuf, rc::Rc, sync::Arc, time::Duration};
use ui::{ContextMenu, PopoverMenu, SpinnerLabel, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    Workspace,
    item::{Item, ItemEvent, SaveOptions},
};

/// What one result keeps of its rows.
pub(crate) const RESULT_LIMITS: Limits = Limits {
    rows: 10_000,
    bytes: 32 << 20,
};
/// The results of later statements of a script are not kept, only their messages.
const MAX_RESULTS: usize = 20;
/// What all results of a console keep together.
const MAX_RESULTS_BYTES: usize = 128 << 20;
const MAX_MESSAGES: usize = 500;
/// The text is saved when nothing was typed for this long.
const SAVE_DELAY: Duration = Duration::from_secs(1);
const MIN_RESULTS_HEIGHT: f32 = 80.;

struct ResultTab {
    title: SharedString,
    grid: Entity<Grid>,
    limits: Limits,
    /// What its rows take in memory.
    bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Message {
    time: DateTime<Local>,
    pub text: String,
    pub is_error: bool,
}

pub(crate) struct Console {
    workspace: WeakEntity<Workspace>,
    store: Entity<DatabaseStore>,
    source: SourceKey,
    name: SharedString,
    driver: DbDriver,
    is_read_only: bool,
    connection: Entity<Connection>,
    editor: Entity<Editor>,
    buffer: Entity<Buffer>,
    /// Where the text is kept.
    path: PathBuf,
    is_restored: bool,
    results: Vec<ResultTab>,
    /// `None` shows the messages.
    selected: Option<usize>,
    messages: Vec<Message>,
    results_height: Pixels,
    /// Where the pointer took the line between the editor and the results.
    resizing: Option<(Pixels, Pixels)>,
    running: Option<CancellationToken>,
    save_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// What a result says about itself.
pub(crate) fn summary(result: &QueryResult, limits: Limits) -> String {
    let time = duration_text(result.elapsed);
    let count = match result.affected {
        Some(1) => "1 row changed".to_owned(),
        Some(count) => format!("{count} rows changed"),
        None if result.columns.is_empty() => "Done".to_owned(),
        None if result.rows.len() == 1 => "1 row".to_owned(),
        None => format!("{} rows", result.rows.len()),
    };
    let cut = match result.truncation {
        Some(Truncation::Rows) => format!(", cut at {} rows", limits.rows),
        Some(Truncation::Bytes) => format!(", cut at {} MB", limits.bytes >> 20),
        Some(Truncation::Results) => ", only the first result is shown".to_owned(),
        None => String::new(),
    };
    format!("{count}{cut} · {time}")
}

fn size_in_memory(result: &QueryResult) -> usize {
    result
        .rows
        .iter()
        .flatten()
        .map(|cell| size_of::<Option<String>>() + cell.as_ref().map_or(0, String::len))
        .sum()
}

/// The first line of a statement, for a tab or a message.
fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    let mut short: String = line.chars().take(80).collect();
    if short.len() < text.len() {
        short.push('…');
    }
    short
}

fn changes_schema(text: &str) -> bool {
    let word = text.split_whitespace().next().unwrap_or_default();
    ["create", "alter", "drop", "rename", "comment"]
        .iter()
        .any(|verb| word.eq_ignore_ascii_case(verb))
}

impl Console {
    /// Shows the console of `source`; there is one for each data source.
    pub fn open(
        workspace: &mut Workspace,
        source: SourceKey,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Option<Entity<Self>> {
        let known = workspace
            .items_of_type::<Self>(cx)
            .find(|console| console.read(cx).source == source);
        if let Some(console) = known {
            workspace.activate_item(&console, true, true, window, cx);
            return Some(console);
        }
        let project = workspace.project().clone();
        let store = DatabaseStore::for_project(&project, cx);
        if let Some(reason) = store.read(cx).unsupported_reason(cx) {
            show_message(workspace, reason, cx);
            return None;
        }
        store.read(cx).entry(&source)?;
        let handle = cx.weak_entity();
        let console = cx.new(|cx| Self::new(handle, project, store, source, window, cx));
        workspace.add_item_to_active_pane(Box::new(console.clone()), None, true, window, cx);
        Some(console)
    }

    fn new(
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        store: Entity<DatabaseStore>,
        source: SourceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (name, driver, is_read_only) = store
            .read(cx)
            .entry(&source)
            .map(|entry| {
                (
                    entry.source.name.clone(),
                    entry.source.driver,
                    entry.source.read_only,
                )
            })
            .unwrap_or_default();
        let connection = cx.new(|cx| Connection::new(store.downgrade(), source.clone(), None, cx));
        let buffer = cx.new(|cx| Buffer::local("", cx));
        let completions = SqlCompletions {
            store: store.downgrade(),
            source: source.clone(),
            connection: connection.downgrade(),
        };
        let editor = cx.new(|cx| {
            let mut editor = Editor::for_buffer(buffer.clone(), None, window, cx);
            editor.set_placeholder_text("select …", window, cx);
            // Statements can hold data that must not leave this computer.
            editor.set_show_edit_predictions(Some(false), window, cx);
            editor.set_completion_provider(Some(Rc::new(completions)));
            editor
        });
        let path = store.read(cx).console_path(&source, cx);
        let subscriptions = vec![
            cx.observe(&connection, |_, _, cx| {
                cx.emit(ItemEvent::UpdateTab);
                cx.notify();
            }),
            cx.observe(&store, Self::source_changed),
            cx.subscribe(&editor, |this, _, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    this.save_later(cx);
                }
            }),
        ];
        let languages = project.read(cx).languages().clone();
        cx.spawn({
            let buffer = buffer.downgrade();
            async move |_, cx| {
                // An extension may bring the language.
                if let Ok(language) = languages.language_for_name("SQL").await {
                    buffer
                        .update(cx, |buffer, cx| buffer.set_language(Some(language), cx))
                        .ok();
                }
            }
        })
        .detach();
        let this = Self {
            workspace,
            store,
            source,
            name: name.into(),
            driver,
            is_read_only,
            connection,
            editor,
            buffer,
            path,
            is_restored: false,
            results: Vec::new(),
            selected: None,
            messages: Vec::new(),
            results_height: px(280.),
            resizing: None,
            running: None,
            save_task: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.restore_text(cx);
        this
    }

    fn source_changed(&mut self, store: Entity<DatabaseStore>, cx: &mut Context<Self>) {
        if let Some(entry) = store.read(cx).entry(&self.source) {
            self.name = entry.source.name.clone().into();
            self.driver = entry.source.driver;
            self.is_read_only = entry.source.read_only;
            cx.notify();
        }
    }

    fn restore_text(&self, cx: &mut Context<Self>) {
        let path = self.path.clone();
        let reading = cx.background_spawn(async move {
            match std::fs::read_to_string(&path) {
                Ok(text) => Ok(text),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
                Err(error) => Err(anyhow::anyhow!("{}: {error}", path.display())),
            }
        });
        cx.spawn(async move |this, cx| {
            let text = reading.await;
            this.update(cx, |this, cx| {
                match text {
                    // What was typed meanwhile is kept.
                    Ok(text) if this.buffer.read(cx).is_empty() => {
                        this.buffer.update(cx, |buffer, cx| {
                            buffer.set_text(text, cx);
                        });
                    }
                    Ok(_) => {}
                    Err(error) => {
                        this.add_message(format!("The saved text cannot be read: {error}"), true)
                    }
                }
                this.is_restored = true;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn save_later(&mut self, cx: &mut Context<Self>) {
        if !self.is_restored {
            return;
        }
        let path = self.path.clone();
        let driver = self.driver;
        self.save_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let Ok(text) = this.read_with(cx, |this, cx| this.buffer.read(cx).text()) else {
                return;
            };
            cx.background_spawn(async move {
                // A password must not get into a file. The last text without one stays.
                if !guard::holds_password(&text, driver) {
                    database::source::write_file(&path, text.as_bytes()).log_err();
                }
            })
            .await;
        });
    }

    fn add_message(&mut self, text: String, is_error: bool) {
        self.messages.push(Message {
            time: Local::now(),
            text,
            is_error,
        });
        let excess = self.messages.len().saturating_sub(MAX_MESSAGES);
        self.messages.drain(..excess);
    }

    /// The statement at the caret, or the ones that are selected.
    fn statements_to_run(&self, cx: &mut Context<Self>) -> Vec<SqlStatement> {
        let text = self.buffer.read(cx).text();
        let selection = self.editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor.selections.newest::<MultiBufferOffset>(&snapshot)
        });
        let (start, end) = (selection.start.0, selection.end.0);
        if start == end {
            statement_at(&text, start, self.driver)
                .into_iter()
                .collect()
        } else {
            statements_in(&text, start, end, self.driver)
        }
    }

    pub fn run(&mut self, _: &RunStatement, window: &mut Window, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let statements = self.statements_to_run(cx);
        if statements.is_empty() {
            return;
        }
        let cancel = CancellationToken::new();
        self.running = Some(cancel.clone());
        cx.notify();
        let question = if self.is_read_only {
            // It is refused before it is sent.
            None
        } else {
            self.question(&statements, cx)
        };
        cx.spawn_in(window, async move |this, cx| {
            let is_confirmed = match question {
                Some((title, detail)) => confirm(&title, &detail, "Run", cx).await,
                None => true,
            };
            if is_confirmed {
                Self::run_statements(&this, statements, cancel, cx)
                    .await
                    .log_err();
            }
            this.update(cx, |this, cx| {
                this.running = None;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// What to ask before `statements` are run, when one of them deletes or changes a lot.
    fn question(&self, statements: &[SqlStatement], cx: &App) -> Option<(String, String)> {
        let connection = self.connection.read(cx);
        let store = self.store.read(cx);
        let default_schema = connection.schema().map(str::to_owned).or_else(|| {
            store
                .known_names(&self.source, None)
                .default_schema
                .or_else(|| {
                    let entry = store.entry(&self.source)?;
                    match self.driver {
                        DbDriver::Sqlite => Some("main".to_owned()),
                        DbDriver::Mysql => Some(entry.source.database.clone()),
                        DbDriver::Postgres => Some(entry.source.default_schema.clone()),
                    }
                    .filter(|schema| !schema.is_empty())
                })
        });
        let default_schema = default_schema.as_deref().unwrap_or("the default schema");
        let mut parts = Vec::new();
        for statement in statements {
            let Some(warning) = guard::warning(&statement.text, self.driver) else {
                continue;
            };
            let schema = warning.schema.as_deref().unwrap_or(default_schema);
            let object = warning
                .object
                .as_ref()
                .map(|object| format!("\nObject: {object}"))
                .unwrap_or_default();
            parts.push(format!(
                "{}.\nSource: {}\nSchema: {schema}{object}\n\n{}",
                warning.message(),
                self.name,
                first_line(&statement.text),
            ));
        }
        if parts.is_empty() {
            return None;
        }
        let title = if parts.len() == 1 {
            format!("Run this statement on “{}”?", self.name)
        } else {
            format!(
                "Run {} dangerous statements on “{}”?",
                parts.len(),
                self.name
            )
        };
        Some((title, parts.join("\n\n")))
    }

    async fn run_statements(
        this: &WeakEntity<Self>,
        statements: Vec<SqlStatement>,
        cancel: CancellationToken,
        cx: &mut gpui::AsyncWindowContext,
    ) -> Result<()> {
        this.update(cx, |this, cx| {
            // Many rows can wait here for the next ones otherwise.
            this.results.clear();
            this.selected = None;
            cx.notify();
        })?;
        let mut has_changed_schema = false;
        for statement in statements {
            let text = statement.text;
            let limits = this.read_with(cx, |this, _| this.next_limits())?;
            let work: Work<QueryResult> = Box::new({
                let text = text.clone();
                move |session, cancel| {
                    Box::pin(async move { session.execute(&text, limits, &cancel).await })
                }
            });
            let running = this.update(cx, |this, cx| {
                this.store.update(cx, |store, cx| {
                    store.add_to_history(&this.source, text.clone(), cx)
                });
                this.connection.update(cx, |connection, cx| {
                    connection.run(cancel.clone(), work, cx)
                })
            })?;
            let result = running.await;
            let is_failed = result.is_err();
            has_changed_schema |= !is_failed && changes_schema(&text);
            this.update_in(cx, |this, window, cx| {
                this.add_result(&text, result, limits, window, cx)
            })?;
            if is_failed {
                break;
            }
        }
        if has_changed_schema {
            this.update(cx, |this, cx| {
                this.store.update(cx, |store, cx| {
                    // Only what the user opened in the tree is read again.
                    let is_shown = store
                        .entry(&this.source)
                        .is_some_and(|entry| matches!(entry.schemas, Some(Load::Loaded(_))));
                    if is_shown {
                        store.refresh(&this.source, None, cx);
                    }
                });
            })?;
        }
        Ok(())
    }

    /// What the next result may keep beside the ones that are there.
    fn next_limits(&self) -> Limits {
        let used: usize = self.results.iter().map(|tab| tab.bytes).sum();
        let left = MAX_RESULTS_BYTES.saturating_sub(used);
        Limits {
            bytes: if left < 1 << 20 {
                0
            } else {
                left.min(RESULT_LIMITS.bytes)
            },
            ..RESULT_LIMITS
        }
    }

    fn add_result(
        &mut self,
        text: &str,
        result: Result<QueryResult>,
        limits: Limits,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let line = first_line(text);
        match result {
            Ok(result) => {
                self.add_message(format!("{line}\n{}", summary(&result, limits)), false);
                if result.columns.is_empty() {
                    if self.results.is_empty() {
                        self.selected = None;
                    }
                } else if self.results.len() == MAX_RESULTS {
                    self.add_message(
                        format!("The result is not shown: only the first {MAX_RESULTS} are kept"),
                        false,
                    );
                } else if limits.bytes == 0 && result.truncation.is_some() {
                    self.add_message(
                        format!(
                            "The result is not shown: the results of this console already take {} MB",
                            MAX_RESULTS_BYTES >> 20
                        ),
                        false,
                    );
                } else {
                    let workspace = self.workspace.clone();
                    let driver = self.driver;
                    let bytes = size_in_memory(&result);
                    let grid = cx.new(|cx| {
                        // The name of a table that does not exist, to be filled in.
                        Grid::new(workspace, driver, "table_name".into(), Arc::new(result), cx)
                    });
                    self.results.push(ResultTab {
                        title: format!("Result {}", self.results.len() + 1).into(),
                        grid,
                        limits,
                        bytes,
                    });
                    self.selected = Some(self.results.len() - 1);
                }
            }
            Err(error) => {
                let is_error = !is_cancelled(&error);
                self.add_message(format!("{line}\n{error:#}"), is_error);
                self.selected = None;
            }
        }
        cx.notify();
    }

    fn stop(&mut self, _: &StopStatement, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(running) = &self.running {
            running.cancel();
            cx.notify();
        }
    }

    fn set_mode(&mut self, mode: TransactionMode, cx: &mut Context<Self>) {
        let task = self
            .connection
            .update(cx, |connection, cx| connection.set_mode(mode, cx));
        self.report(task, None, cx);
    }

    fn set_schema(&mut self, schema: String, cx: &mut Context<Self>) {
        let task = self
            .connection
            .update(cx, |connection, cx| connection.set_schema(schema, cx));
        self.report(task, None, cx);
    }

    fn finish_transaction(&mut self, commit: bool, cx: &mut Context<Self>) -> Task<Result<()>> {
        self.connection.update(cx, |connection, cx| {
            connection.finish_transaction(commit, cx)
        })
    }

    fn commit(&mut self, _: &Commit, _: &mut Window, cx: &mut Context<Self>) {
        let task = self.finish_transaction(true, cx);
        self.report(task, Some("Committed"), cx);
    }

    fn rollback(&mut self, _: &Rollback, _: &mut Window, cx: &mut Context<Self>) {
        let task = self.finish_transaction(false, cx);
        self.report(task, Some("Rolled back"), cx);
    }

    fn report(
        &mut self,
        task: Task<Result<()>>,
        success: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                match (result, success) {
                    (Err(error), _) => {
                        this.add_message(format!("{error:#}"), true);
                        this.selected = None;
                    }
                    (Ok(()), Some(success)) => this.add_message(success.to_owned(), false),
                    (Ok(()), None) => {}
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn show_history(&mut self, _: &ShowHistory, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let source = self.source.clone();
        let console = cx.weak_entity();
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    HistoryPicker::new(store, source, console, window, cx)
                });
            })
            .log_err();
    }

    /// Adds a statement from the history below what is there, and puts the caret on it.
    pub fn insert_statement(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.buffer.read(cx).text();
        let separator = if before.trim().is_empty() {
            ""
        } else if before.trim_end().ends_with(';') {
            "\n\n"
        } else {
            ";\n\n"
        };
        let kept = before.trim_end().len();
        let caret = kept + separator.len();
        self.buffer.update(cx, |buffer, cx| {
            buffer.edit(
                [(kept..before.len(), format!("{separator}{text}"))],
                None,
                cx,
            );
        });
        self.editor.update(cx, |editor, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([MultiBufferOffset(caret)..MultiBufferOffset(caret)]);
            });
        });
        window.focus(&self.editor.focus_handle(cx), cx);
    }

    fn export(&mut self, format: ExportFormat, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.selected.and_then(|index| self.results.get(index)) else {
            return;
        };
        let result = tab.grid.read(cx).result().clone();
        let driver = self.driver;
        let is_cut = result.truncation.is_some();
        let text =
            cx.background_spawn(
                async move { Ok(export_result(format, driver, "table_name", &result)) },
            );
        save_text(
            &self.workspace,
            format!("result.{}", format.extension()),
            text,
            is_cut,
            window,
            cx,
        );
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let connection = self.connection.read(cx);
        let is_running = self.running.is_some();
        let is_manual = connection.mode() == TransactionMode::Manual;
        let is_in_transaction = connection.is_in_transaction();
        let schema = connection.schema().map(str::to_owned);
        let store = self.store.read(cx);
        let schemas: Vec<String> = store
            .entry(&self.source)
            .and_then(|entry| entry.schemas.as_ref()?.loaded())
            .map(|list| list.names.clone())
            .unwrap_or_default();
        let this = cx.weak_entity();
        h_flex()
            .flex_none()
            .px_2()
            .py_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(
                IconButton::new("database-run", IconName::PlayFilled)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Success)
                    .disabled(is_running)
                    .aria_label("Run")
                    .tooltip(|_, cx| {
                        Tooltip::for_action(
                            "Run the statement at the caret, or the selection",
                            &RunStatement,
                            cx,
                        )
                    })
                    .on_click(
                        cx.listener(|this, _, window, cx| this.run(&RunStatement, window, cx)),
                    ),
            )
            .child(
                IconButton::new("database-stop", IconName::Stop)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Error)
                    .disabled(!is_running)
                    .aria_label("Stop")
                    .tooltip(Tooltip::text("Stop"))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.stop(&StopStatement, window, cx)),
                    ),
            )
            .child(
                IconButton::new("database-history", IconName::Clock)
                    .icon_size(IconSize::Small)
                    .aria_label("History")
                    .tooltip(Tooltip::text("Statements that were run before"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.show_history(&ShowHistory, window, cx)
                    })),
            )
            .when(!self.is_read_only, |toolbar| {
                let next = if is_manual {
                    TransactionMode::Auto
                } else {
                    TransactionMode::Manual
                };
                toolbar.child(
                    Button::new(
                        "database-transaction-mode",
                        if is_manual {
                            "Transaction: Manual"
                        } else {
                            "Transaction: Auto"
                        },
                    )
                    .label_size(LabelSize::Small)
                    .disabled(is_running || is_in_transaction)
                    .tooltip(Tooltip::text(
                        "Auto commits each statement. Manual keeps the changes until you commit.",
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_mode(next, cx))),
                )
            })
            .when(is_in_transaction, |toolbar| {
                toolbar
                    .child(
                        Button::new("database-commit", "Commit")
                            .label_size(LabelSize::Small)
                            .disabled(is_running)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.commit(&Commit, window, cx)),
                            ),
                    )
                    .child(
                        Button::new("database-rollback", "Roll Back")
                            .label_size(LabelSize::Small)
                            .disabled(is_running)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.rollback(&Rollback, window, cx)
                            })),
                    )
            })
            .child(div().flex_1())
            .when(is_running, |toolbar| toolbar.child(SpinnerLabel::new()))
            .when(self.is_read_only, |toolbar| {
                toolbar.child(
                    Label::new("Read-only")
                        .size(LabelSize::Small)
                        .color(Color::Warning),
                )
            })
            .when(schemas.len() > 1, |toolbar| {
                toolbar.child(
                    PopoverMenu::new("database-schema")
                        .trigger(
                            Button::new(
                                "database-schema-trigger",
                                schema.unwrap_or_else(|| "Schema".into()),
                            )
                            .label_size(LabelSize::Small)
                            .end_icon(Icon::new(IconName::ChevronDown).size(IconSize::XSmall)),
                        )
                        .menu(move |window, cx| {
                            let this = this.clone();
                            let schemas = schemas.clone();
                            Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                                for schema in schemas {
                                    let this = this.clone();
                                    menu = menu.entry(schema.clone(), None, move |_, cx| {
                                        this.update(cx, |this, cx| {
                                            this.set_schema(schema.clone(), cx)
                                        })
                                        .log_err();
                                    });
                                }
                                menu
                            }))
                        }),
                )
            })
            .child(
                Label::new(self.name.clone())
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
    }

    fn render_results(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = |index: Option<usize>, title: SharedString, cx: &mut Context<Self>| {
            Button::new(
                SharedString::from(format!("database-result-{index:?}")),
                title,
            )
            .label_size(LabelSize::Small)
            .toggle_state(self.selected == index)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = index;
                cx.notify();
            }))
        };
        let selected = self.selected.and_then(|index| self.results.get(index));
        let status = selected.map(|tab| summary(tab.grid.read(cx).result(), tab.limits));
        let is_cut = selected.is_some_and(|tab| tab.grid.read(cx).result().truncation.is_some());
        let mut tabs = vec![tab(None, "Messages".into(), cx).into_any_element()];
        for (index, result) in self.results.iter().enumerate() {
            tabs.push(tab(Some(index), result.title.clone(), cx).into_any_element());
        }
        let this = cx.weak_entity();
        v_flex()
            .flex_none()
            .h(self.results_height)
            .w_full()
            .child(
                div()
                    .id("database-split")
                    .flex_none()
                    .h(px(4.))
                    .w_full()
                    .border_t_1()
                    .border_color(cx.theme().colors().border)
                    .cursor_row_resize()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &gpui::MouseDownEvent, _, _| {
                            this.resizing = Some((event.position.y, this.results_height));
                        }),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .px_2()
                    .gap_1()
                    .children(tabs)
                    .child(div().flex_1())
                    .children(status.map(|status| {
                        Label::new(status).size(LabelSize::Small).color(if is_cut {
                            Color::Warning
                        } else {
                            Color::Muted
                        })
                    }))
                    .when(selected.is_some(), |this_row| {
                        this_row.child(export_menu("database-export", move |format, window, cx| {
                            this.update(cx, |this, cx| this.export(format, window, cx))
                                .log_err();
                        }))
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .map(|area| match selected {
                        Some(tab) => area.child(tab.grid.clone()),
                        None => area.child(self.render_messages(cx)),
                    }),
            )
    }

    fn render_messages(&self, cx: &App) -> impl IntoElement {
        v_flex()
            .id("database-messages")
            .debug_selector(|| "database-messages".into())
            .size_full()
            .overflow_y_scroll()
            .p_2()
            .gap_2()
            .children(self.messages.iter().rev().map(|message| {
                h_flex()
                    .items_start()
                    .gap_2()
                    .child(
                        Label::new(message.time.format("%H:%M:%S").to_string())
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new(message.text.clone())
                            .size(LabelSize::Small)
                            .buffer_font(cx)
                            .color(if message.is_error {
                                Color::Error
                            } else {
                                Color::Default
                            }),
                    )
            }))
    }

    fn mouse_moved(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some((start, height)) = self.resizing else {
            return;
        };
        if !event.dragging() {
            self.resizing = None;
            return;
        }
        let limit = (window.viewport_size().height - px(200.)).max(px(MIN_RESULTS_HEIGHT));
        self.results_height =
            (height + start - event.position.y).clamp(px(MIN_RESULTS_HEIGHT), limit);
        cx.notify();
    }

    #[cfg(test)]
    pub fn editor(&self) -> &Entity<Editor> {
        &self.editor
    }

    pub fn connection(&self) -> &Entity<Connection> {
        &self.connection
    }

    #[cfg(test)]
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    #[cfg(test)]
    pub fn grids(&self) -> Vec<Entity<Grid>> {
        self.results.iter().map(|tab| tab.grid.clone()).collect()
    }

    #[cfg(test)]
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    #[cfg(test)]
    pub fn set_mode_for_test(&mut self, mode: TransactionMode, cx: &mut Context<Self>) {
        self.set_mode(mode, cx);
    }
}

/// A button with the formats to save rows in.
pub(crate) fn export_menu(
    id: &'static str,
    on_choose: impl Fn(ExportFormat, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let on_choose = Rc::new(on_choose);
    PopoverMenu::new(id)
        .trigger_with_tooltip(
            IconButton::new("database-export-trigger", IconName::Download)
                .icon_size(IconSize::Small)
                .aria_label("Export"),
            Tooltip::text("Export to a File"),
        )
        .menu(move |window, cx| {
            let on_choose = on_choose.clone();
            Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                for format in ExportFormat::ALL {
                    let on_choose = on_choose.clone();
                    menu = menu.entry(format.label(), None, move |window, cx| {
                        on_choose(format, window, cx)
                    });
                }
                menu
            }))
        })
}

impl Drop for Console {
    fn drop(&mut self) {
        if let Some(running) = &self.running {
            running.cancel();
        }
    }
}

impl EventEmitter<ItemEvent> for Console {}

impl Focusable for Console {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for Console {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_results = !self.messages.is_empty() || !self.results.is_empty();
        v_flex()
            .id("database-console")
            .debug_selector(|| "database-console".into())
            .key_context("DatabaseConsole")
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .on_action(cx.listener(Self::run))
            .on_action(cx.listener(Self::stop))
            .on_action(cx.listener(Self::commit))
            .on_action(cx.listener(Self::rollback))
            .on_action(cx.listener(Self::show_history))
            .on_action(cx.listener(|this, _: &ExportResult, window, cx| {
                this.export(ExportFormat::Csv, window, cx)
            }))
            .on_mouse_move(cx.listener(Self::mouse_moved))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.resizing = None),
            )
            .child(self.render_toolbar(cx))
            .child(div().flex_1().min_h_0().w_full().child(self.editor.clone()))
            .when(has_results, |this| this.child(self.render_results(cx)))
    }
}

impl Item for Console {
    type Event = ItemEvent;

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        f(*event)
    }

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        format!("{} [console]", self.name).into()
    }

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Database))
    }

    /// Closing the tab rolls an open transaction back, so it is treated as unsaved.
    fn is_dirty(&self, cx: &App) -> bool {
        self.connection.read(cx).is_in_transaction()
    }

    fn can_save(&self, cx: &App) -> bool {
        self.is_dirty(cx)
    }

    /// Saving commits.
    fn save(
        &mut self,
        _: SaveOptions,
        _: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let title = format!("Commit the open transaction on “{}”?", self.name);
        cx.spawn_in(window, async move |this, cx| {
            let detail = "The changes that were not committed yet become permanent.";
            if !confirm(&title, detail, "Commit", cx).await {
                anyhow::bail!("The transaction was not committed");
            }
            this.update(cx, |this, cx| this.finish_transaction(true, cx))?
                .await
        })
    }
}

/// Opens the console of `source` and reports when that is not possible.
pub(crate) fn open_console(
    workspace: &WeakEntity<Workspace>,
    source: SourceKey,
    window: &mut Window,
    cx: &mut App,
) {
    let result = workspace.update(cx, |workspace, cx| {
        Console::open(workspace, source, window, cx);
    });
    show_error(workspace, "Cannot open the console", result, cx);
}
