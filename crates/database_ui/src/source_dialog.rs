//! New and Edit Data Source.

use crate::{
    dialogs::{focus_neighbor, frame, hint, input},
    show_error, show_message,
    store::{DatabaseStore, SourceKey},
};
use anyhow::{Context as _, Result};
use database::{DataSource, DbDriver, DbSslMode, ServerInfo, source::parse_url};
use gpui::{
    App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, PathPromptOptions,
    Subscription, Task, WeakEntity,
};
use std::path::PathBuf;
use ui::{
    Checkbox, ContextMenu, PopoverMenu, ToggleButtonGroup, ToggleButtonSimple, Tooltip, prelude::*,
};
use ui_input::{ErasedEditorEvent, InputField};
use workspace::{ModalView, Workspace};

enum TestState {
    None,
    Running,
    Succeeded(String),
    Failed(String),
}

pub(crate) struct SourceDialog {
    workspace: WeakEntity<Workspace>,
    store: Entity<DatabaseStore>,
    previous: Option<SourceKey>,
    /// Holds what the dialog has no field for.
    source: DataSource,
    /// The folder of the project, when it is stored there.
    folder: Option<PathBuf>,
    project_folder: Option<PathBuf>,
    pub url: Entity<InputField>,
    url_length: usize,
    pub name: Entity<InputField>,
    pub host: Entity<InputField>,
    pub port: Entity<InputField>,
    pub user: Entity<InputField>,
    pub password: Entity<InputField>,
    pub database: Entity<InputField>,
    pub file: Entity<InputField>,
    pub schema: Entity<InputField>,
    pub time_zone: Entity<InputField>,
    pub ca_file: Entity<InputField>,
    pub certificate_file: Entity<InputField>,
    pub key_file: Entity<InputField>,
    saves_password: bool,
    has_password: bool,
    error: Option<String>,
    test: TestState,
    test_task: Task<()>,
    save_task: Option<Task<()>>,
    _password_task: Task<()>,
    _url_subscription: Subscription,
}

impl SourceDialog {
    pub fn open(
        workspace: &mut Workspace,
        previous: Option<SourceKey>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let store = DatabaseStore::for_project(&workspace.project().clone(), cx);
        if let Some(reason) = store.read(cx).unsupported_reason(cx) {
            show_message(workspace, reason, cx);
            return;
        }
        store.update(cx, |store, cx| store.load_once(cx));
        let handle = cx.weak_entity();
        workspace.toggle_modal(window, cx, |window, cx| {
            Self::new(handle, store, previous, window, cx)
        });
    }

    fn new(
        workspace: WeakEntity<Workspace>,
        store: Entity<DatabaseStore>,
        previous: Option<SourceKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let known = previous
            .as_ref()
            .and_then(|key| store.read(cx).entry(key))
            .map(|entry| entry.source.clone());
        let source = known.clone().unwrap_or_else(|| DataSource {
            id: uuid::Uuid::new_v4().to_string(),
            driver: DbDriver::Postgres,
            host: "localhost".into(),
            ..DataSource::default()
        });
        let port = source.port.map(|port| port.to_string()).unwrap_or_default();
        let file = source
            .file
            .as_ref()
            .map(|file| file.display().to_string())
            .unwrap_or_default();
        let url = input(
            "Paste a URL to fill in the fields",
            "postgresql://user@host:5432/database",
            "",
            0,
            window,
            cx,
        );
        let this = cx.weak_entity();
        let url_editor = url.read(cx).editor().clone();
        let url_subscription = url_editor.subscribe(
            Box::new(move |event, window, cx| {
                this.update(cx, |this, cx| this.url_changed(event, window, cx))
                    .ok();
            }),
            window,
            cx,
        );
        let mut field = |label, placeholder: &str, text: &str, tab_index| {
            input(label, placeholder, text, tab_index, window, cx)
        };
        let name = field("Name", "Optional", &source.name, 1);
        let file = field("Database file", "data/app.db", &file, 2);
        let host = field("Host", "localhost", &source.host, 2);
        let port = field("Port", "Default", &port, 3);
        let user = field("User", "", &source.user, 4);
        let database = field("Database", "Default", &source.database, 6);
        let ca_file = field(
            "CA certificate file",
            "~/certificates/ca.pem",
            &source.ssl_ca_file,
            7,
        );
        let certificate_file = field("Client certificate file", "", &source.ssl_cert_file, 8);
        let key_file = field("Client key file", "", &source.ssl_key_file, 9);
        let schema = field("Default schema", "", &source.default_schema, 10);
        let time_zone = field("Time zone", "The one of the server", &source.time_zone, 11);
        let password = cx.new(|cx| {
            InputField::new(window, cx, "")
                .label("Password")
                .tab_index(5)
                .masked(true)
        });
        let project_folder = store.read(cx).project_folder(cx);
        let folder = previous.as_ref().and_then(|key| key.folder.clone());
        let password_task = match (&previous, &known) {
            (Some(key), Some(source)) => {
                let known = store.update(cx, |store, cx| store.has_password(key, source, cx));
                cx.spawn(async move |this, cx| {
                    let has_password = known.await;
                    this.update(cx, |this, cx| {
                        this.has_password = has_password;
                        cx.notify();
                    })
                    .ok();
                })
            }
            _ => Task::ready(()),
        };
        Self {
            workspace,
            store,
            previous,
            source,
            folder,
            project_folder,
            url,
            url_length: 0,
            name,
            host,
            port,
            user,
            password,
            database,
            file,
            schema,
            time_zone,
            ca_file,
            certificate_file,
            key_file,
            saves_password: true,
            has_password: false,
            error: None,
            test: TestState::None,
            test_task: Task::ready(()),
            save_task: None,
            _password_task: password_task,
            _url_subscription: url_subscription,
        }
    }

    fn url_changed(
        &mut self,
        event: ErasedEditorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let length = self.url.read(cx).text(cx).len();
        let is_pasted = length > self.url_length + 1;
        self.url_length = length;
        // A URL that is typed is finished when the field loses the focus.
        if is_pasted || event == ErasedEditorEvent::Blurred {
            // Changing the field in its own event would start another event inside it.
            cx.defer_in(window, |this, window, cx| {
                this.apply_url(window, cx);
            });
        }
    }

    /// Moves the parts of the URL into the fields, where a password cannot be read. Gives
    /// whether the URL was understood.
    fn apply_url(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let text = self.url.read(cx).text(cx);
        if text.trim().is_empty() {
            return true;
        }
        let parsed = match parse_url(text.trim()) {
            Ok(parsed) => parsed,
            Err(error) => {
                self.url.update(cx, |field, cx| {
                    field.set_error(Some(error.to_string()), cx);
                });
                return false;
            }
        };
        let set = |field: &Entity<InputField>, text: &str, window: &mut Window, cx: &mut App| {
            field.update(cx, |field, cx| field.set_text(text, window, cx));
        };
        let source = parsed.source;
        set(&self.host, &source.host, window, cx);
        set(
            &self.port,
            &source.port.map(|port| port.to_string()).unwrap_or_default(),
            window,
            cx,
        );
        set(&self.user, &source.user, window, cx);
        set(&self.database, &source.database, window, cx);
        set(&self.schema, &source.default_schema, window, cx);
        set(&self.time_zone, &source.time_zone, window, cx);
        set(&self.ca_file, &source.ssl_ca_file, window, cx);
        set(&self.certificate_file, &source.ssl_cert_file, window, cx);
        set(&self.key_file, &source.ssl_key_file, window, cx);
        let file = source.file.as_ref().map(|file| file.display().to_string());
        set(&self.file, &file.unwrap_or_default(), window, cx);
        if let Some(password) = parsed.password {
            set(&self.password, &password, window, cx);
        }
        self.source = DataSource {
            id: self.source.id.clone(),
            read_only: self.source.read_only,
            startup_script: self.source.startup_script.clone(),
            ..source
        };
        self.url.update(cx, |field, cx| {
            field.set_error(None::<SharedString>, cx);
            field.clear(window, cx);
        });
        self.changed(cx);
        true
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self.test = TestState::None;
        cx.notify();
    }

    fn text(field: &Entity<InputField>, cx: &App) -> String {
        field.read(cx).text(cx).trim().to_owned()
    }

    pub fn source(&self, cx: &App) -> Result<DataSource> {
        let is_file = self.source.driver == DbDriver::Sqlite;
        let mut source = DataSource {
            id: self.source.id.clone(),
            driver: self.source.driver,
            read_only: self.source.read_only,
            startup_script: self.source.startup_script.clone(),
            properties: self.source.properties.clone(),
            ssl: self.source.ssl,
            name: Self::text(&self.name, cx),
            ..DataSource::default()
        };
        if is_file {
            let file = Self::text(&self.file, cx);
            source.file = (!file.is_empty()).then(|| PathBuf::from(file));
        } else {
            let port = Self::text(&self.port, cx);
            source.port = if port.is_empty() {
                None
            } else {
                Some(
                    port.parse()
                        .context("The port must be a number up to 65535")?,
                )
            };
            source.host = Self::text(&self.host, cx);
            source.user = Self::text(&self.user, cx);
            source.database = Self::text(&self.database, cx);
            source.default_schema = Self::text(&self.schema, cx);
            source.time_zone = Self::text(&self.time_zone, cx);
            source.ssl_ca_file = Self::text(&self.ca_file, cx);
            source.ssl_cert_file = Self::text(&self.certificate_file, cx);
            source.ssl_key_file = Self::text(&self.key_file, cx);
        }
        if source.name.is_empty() {
            let address = match &source.file {
                Some(file) if source.driver == DbDriver::Sqlite => file
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                _ => source.address(),
            };
            source.name = if address.is_empty() {
                source.driver.display_name().to_owned()
            } else {
                address
            };
        }
        source.validate()?;
        Ok(source)
    }

    fn typed_password(&self, cx: &App) -> Option<String> {
        // Spaces can belong to a password.
        let password = self.password.read(cx).text(cx);
        (!password.is_empty() && self.source.needs_password()).then_some(password)
    }

    fn fields(&self) -> Vec<&Entity<InputField>> {
        let mut fields = vec![&self.url, &self.name];
        if self.source.driver == DbDriver::Sqlite {
            fields.push(&self.file);
            return fields;
        }
        fields.extend([
            &self.host,
            &self.port,
            &self.user,
            &self.password,
            &self.database,
        ]);
        if self.source.ssl != DbSslMode::Disable {
            fields.extend([&self.ca_file, &self.certificate_file, &self.key_file]);
        }
        if self.source.driver == DbDriver::Postgres {
            fields.push(&self.schema);
        }
        fields.push(&self.time_zone);
        fields
    }

    pub fn set_driver(&mut self, driver: DbDriver, cx: &mut Context<Self>) {
        self.source.driver = driver;
        self.changed(cx);
    }

    fn set_ssl(&mut self, ssl: DbSslMode, cx: &mut Context<Self>) {
        self.source.ssl = ssl;
        self.changed(cx);
    }

    fn test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.apply_url(window, cx) {
            return;
        }
        let source = match self.source(cx) {
            Ok(source) => source,
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                cx.notify();
                return;
            }
        };
        self.error = None;
        self.test = TestState::Running;
        let is_encryption_expected = source.needs_password();
        let password = self.typed_password(cx);
        let result = self.store.update(cx, |store, cx| {
            store.test(
                self.previous.clone(),
                self.folder.clone(),
                source,
                password,
                cx,
            )
        });
        self.test_task = cx.spawn(async move |this, cx| {
            let result = result.await;
            this.update(cx, |this, cx| {
                this.test = match result {
                    Ok(info) => TestState::Succeeded(describe(&info, is_encryption_expected)),
                    Err(error) => TestState::Failed(format!("{error:#}")),
                };
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    fn save(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.save_task.is_some() || !self.apply_url(window, cx) {
            return;
        }
        let source = match self.source(cx) {
            Ok(source) => source,
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                cx.notify();
                return;
            }
        };
        let password = self.typed_password(cx);
        let saving = self.store.update(cx, |store, cx| {
            store.save(
                self.previous.clone(),
                self.folder.clone(),
                source,
                password,
                self.saves_password,
                cx,
            )
        });
        self.save_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = saving.await;
            this.update(cx, |this, cx| {
                this.save_task = None;
                match result {
                    Ok(_) => cx.emit(DismissEvent),
                    Err(error) => {
                        this.error = Some(format!("{error:#}"));
                        cx.notify();
                    }
                }
            })
            .ok();
        }));
        cx.notify();
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn choose_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let path = match paths.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Err(error)) => {
                    let workspace = this.read_with(cx, |this, _| this.workspace.clone());
                    if let Ok(workspace) = workspace {
                        show_error::<()>(&workspace, "Cannot choose a file", Err(error), cx);
                    }
                    None
                }
                Ok(Ok(None)) | Err(_) => None,
            };
            if let Some(path) = path {
                this.update_in(cx, |this, window, cx| {
                    this.file.update(cx, |field, cx| {
                        field.set_text(&path.display().to_string(), window, cx)
                    });
                    this.changed(cx);
                })
                .ok();
            }
        })
        .detach();
    }

    fn render_server(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let row = || h_flex().w_full().gap_2().items_start();
        let password_hint = if !self.password.read(cx).text(cx).is_empty() {
            None
        } else if self.has_password {
            Some("A password is saved. Leave the field empty to keep it.")
        } else {
            None
        };
        let source = &self.source;
        let is_remote = !DataSource {
            host: Self::text(&self.host, cx),
            ..DataSource::default()
        }
        .is_local();
        let warning = match source.ssl {
            _ if !is_remote => None,
            DbSslMode::Disable => {
                Some("The password and all data can be read by others on the network.")
            }
            DbSslMode::Prefer => Some(
                "Without TLS on the server, the password and all data can be read by others on the network.",
            ),
            DbSslMode::Require => Some(
                "The connection is encrypted, but another server could pretend to be this one.",
            ),
            DbSslMode::VerifyCa | DbSslMode::VerifyFull => None,
        };
        v_flex()
            .gap_3()
            .child(
                row().child(div().flex_1().child(self.host.clone())).child(
                    div()
                        .w(px(110.))
                        .debug_selector(|| "database-port".into())
                        .child(self.port.clone()),
                ),
            )
            .child(
                row()
                    .child(div().flex_1().child(self.user.clone()))
                    .child(div().flex_1().child(self.password.clone())),
            )
            .children(password_hint.map(hint))
            .child(
                Checkbox::new("database-save-password", self.saves_password.into())
                    .label("Save the password in the keychain")
                    .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                        this.saves_password = state.selected();
                        cx.notify();
                    })),
            )
            .child(self.database.clone())
            .child(
                h_flex()
                    .gap_2()
                    .child(Label::new("TLS").size(LabelSize::Small))
                    .child(
                        PopoverMenu::new("database-tls")
                            .trigger(
                                Button::new("database-tls-trigger", source.ssl.label())
                                    .style(ButtonStyle::Outlined)
                                    .end_icon(
                                        Icon::new(IconName::ChevronDown).size(IconSize::XSmall),
                                    ),
                            )
                            .menu(move |window, cx| {
                                let this = this.clone();
                                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                                    for mode in DbSslMode::ALL {
                                        let this = this.clone();
                                        menu = menu.entry(mode.label(), None, move |_, cx| {
                                            this.update(cx, |this, cx| this.set_ssl(mode, cx)).ok();
                                        });
                                    }
                                    menu
                                }))
                            }),
                    ),
            )
            .children(warning.map(|warning| {
                Label::new(warning)
                    .size(LabelSize::Small)
                    .color(Color::Warning)
            }))
            .when(source.ssl != DbSslMode::Disable, |this| {
                this.child(self.ca_file.clone()).child(
                    row()
                        .child(div().flex_1().child(self.certificate_file.clone()))
                        .child(div().flex_1().child(self.key_file.clone())),
                )
            })
            .child(
                row()
                    .when(source.driver == DbDriver::Postgres, |this| {
                        this.child(div().flex_1().child(self.schema.clone()))
                    })
                    .child(div().flex_1().child(self.time_zone.clone())),
            )
    }

    fn render_file(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .w_full()
            .gap_2()
            .items_end()
            .child(div().flex_1().child(self.file.clone()))
            .child(
                Button::new("database-choose-file", "Browse…")
                    .on_click(cx.listener(|this, _, window, cx| this.choose_file(window, cx))),
            )
    }

    fn render_scope(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let project_folder = self.project_folder.clone().or(self.folder.clone())?;
        let button = |label: &'static str, folder: Option<PathBuf>, cx: &mut Context<Self>| {
            ToggleButtonSimple::new(
                label,
                cx.listener(move |this, _, _, cx| {
                    this.folder = folder.clone();
                    this.changed(cx);
                }),
            )
        };
        Some(
            v_flex()
                .flex_none()
                .gap_1()
                .child(
                    ToggleButtonGroup::single_row(
                        "database-scope",
                        [
                            button("For all projects", None, cx),
                            button("In this project's files", Some(project_folder), cx),
                        ],
                    )
                    .selected_index(usize::from(self.folder.is_some())),
                )
                .when(self.folder.is_some(), |this| {
                    this.child(hint(
                        "Everyone who gets the project sees the data source, but never the password.",
                    ))
                }),
        )
    }

    #[cfg(test)]
    pub fn test_result(&self) -> Option<Result<String, String>> {
        match &self.test {
            TestState::Succeeded(text) => Some(Ok(text.clone())),
            TestState::Failed(text) => Some(Err(text.clone())),
            TestState::None | TestState::Running => None,
        }
    }

    #[cfg(test)]
    pub fn test_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.test(window, cx);
    }

    #[cfg(test)]
    pub fn store_in_project_for_test(&mut self) {
        self.folder = self.project_folder.clone();
    }

    #[cfg(test)]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    #[cfg(test)]
    pub fn keep_password_in_memory_for_test(&mut self) {
        self.saves_password = false;
    }
}

fn describe(info: &ServerInfo, is_encryption_expected: bool) -> String {
    let encryption = match info.is_encrypted {
        Some(true) => " The connection is encrypted.",
        Some(false) if is_encryption_expected => " The connection is not encrypted.",
        _ => "",
    };
    format!("Connected to {}.{encryption}", info.version)
}

impl EventEmitter<DismissEvent> for SourceDialog {}
impl ModalView for SourceDialog {}

impl Focusable for SourceDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.url.focus_handle(cx)
    }
}

impl Render for SourceDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = if self.previous.is_some() {
            "Edit Data Source"
        } else {
            "New Data Source"
        };
        let selected = DbDriver::ALL
            .iter()
            .position(|driver| *driver == self.source.driver)
            .unwrap_or_default();
        let drivers = DbDriver::ALL.map(|driver| {
            ToggleButtonSimple::new(
                driver.display_name(),
                cx.listener(move |this, _, _, cx| this.set_driver(driver, cx)),
            )
        });
        let is_file = self.source.driver == DbDriver::Sqlite;
        let is_testing = matches!(self.test, TestState::Running);
        let message = match (&self.error, &self.test) {
            (Some(error), _) | (None, TestState::Failed(error)) => {
                Some((error.clone(), Color::Error))
            }
            (None, TestState::Succeeded(text)) => Some((text.clone(), Color::Success)),
            (None, TestState::Running) => Some(("Connecting…".to_owned(), Color::Muted)),
            (None, TestState::None) => None,
        };
        let server = (!is_file).then(|| self.render_server(cx).into_any_element());
        let file = is_file.then(|| self.render_file(cx).into_any_element());
        let scope = self.render_scope(cx).map(IntoElement::into_any_element);
        frame(title, cx)
            .id("database-source-dialog")
            .debug_selector(|| "database-source-dialog".into())
            .key_context("DatabaseDialog")
            .max_h(window.viewport_size().height * 0.85)
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::cancel))
            .capture_action(cx.listener(|this, _: &editor::actions::Tab, window, cx| {
                focus_neighbor(&this.fields(), true, window, cx);
                cx.stop_propagation();
            }))
            .capture_action(
                cx.listener(|this, _: &editor::actions::Backtab, window, cx| {
                    focus_neighbor(&this.fields(), false, window, cx);
                    cx.stop_propagation();
                }),
            )
            .child(
                v_flex()
                    .id("database-source-fields")
                    .min_h_0()
                    .gap_3()
                    .overflow_y_scroll()
                    // The group hides what overflows, so it would shrink to nothing when the
                    // fields are higher than the window.
                    .child(
                        div()
                            .flex_none()
                            .debug_selector(|| "database-driver".into())
                            .child(
                                ToggleButtonGroup::single_row("database-driver", drivers)
                                    .selected_index(selected),
                            ),
                    )
                    .child(self.url.clone())
                    .child(self.name.clone())
                    .children(server)
                    .children(file)
                    .child(
                        Checkbox::new("database-read-only", self.source.read_only.into())
                            .label("Read-only: refuse everything that changes data")
                            .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                                this.source.read_only = state.selected();
                                this.changed(cx);
                            })),
                    )
                    .children(scope),
            )
            .children(
                message.map(|(text, color)| Label::new(text).size(LabelSize::Small).color(color)),
            )
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        ui::DialogButton::new("database-test", "Test Connection")
                            .disabled(is_testing)
                            .tooltip(Tooltip::text(
                                "Connects once with these settings, without saving them",
                            ))
                            .on_click(cx.listener(|this, _, window, cx| this.test(window, cx))),
                    )
                    .child(
                        h_flex()
                            .debug_selector(|| "database-save".into())
                            .gap_2()
                            .child(
                                ui::DialogButton::new("cancel", "Cancel").on_click(cx.listener(
                                    |this, _, window, cx| this.cancel(&menu::Cancel, window, cx),
                                )),
                            )
                            .child(
                                ui::DialogButton::new("save", "Save")
                                    .primary()
                                    .disabled(self.save_task.is_some())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save(&menu::Confirm, window, cx)
                                    })),
                            ),
                    ),
            )
    }
}
