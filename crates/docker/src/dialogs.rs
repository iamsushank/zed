use crate::client::RunOptions;
use crate::container_files::container_name;
use crate::operations::Operations;
use crate::{ConnectionSettings, DockerSettings};
use anyhow::{Context as _, Result, bail};
use gpui::{App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, WeakEntity};
use settings::{DockerConnectionContent, Settings as _, update_settings_file};
use ui::{Headline, HeadlineSize, ToggleButtonGroup, ToggleButtonSimple, prelude::*};
use ui_input::InputField;
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

fn frame(title: impl Into<SharedString>, cx: &App) -> gpui::Div {
    v_flex()
        .elevation_3(cx)
        .w(px(520.))
        .p_4()
        .gap_3()
        .child(Headline::new(title.into()).size(HeadlineSize::XSmall))
}

fn hint(text: impl Into<SharedString>) -> Label {
    Label::new(text.into())
        .size(LabelSize::Small)
        .color(Color::Muted)
}

fn error_label(error: &SharedString) -> Label {
    Label::new(error.clone())
        .size(LabelSize::Small)
        .color(Color::Error)
}

fn input(
    label: &'static str,
    placeholder: &str,
    text: &str,
    tab_index: isize,
    window: &mut Window,
    cx: &mut App,
) -> Entity<InputField> {
    cx.new(|cx| {
        let field = InputField::new(window, cx, placeholder)
            .label(label)
            .tab_index(tab_index);
        field.set_text(text, window, cx);
        field
    })
}

fn focus_next_field(fields: &[&Entity<InputField>], window: &mut Window, cx: &mut App) {
    let current = fields
        .iter()
        .position(|field| field.focus_handle(cx).contains_focused(window, cx));
    let next = current.map_or(0, |index| index + 1);
    if let Some(field) = fields.get(next).or_else(|| fields.first()) {
        field.focus_handle(cx).focus(window, cx);
    }
}

fn focus_previous_field(fields: &[&Entity<InputField>], window: &mut Window, cx: &mut App) {
    let current = fields
        .iter()
        .position(|field| field.focus_handle(cx).contains_focused(window, cx));
    let previous = current.and_then(|index| index.checked_sub(1));
    if let Some(field) = previous
        .and_then(|index| fields.get(index))
        .or_else(|| fields.last())
    {
        field.focus_handle(cx).focus(window, cx);
    }
}

type TextHandler = Box<dyn Fn(String, &mut Window, &mut App)>;

/// Asks for one line of text.
pub(crate) struct TextDialog {
    title: &'static str,
    button: &'static str,
    pub field: Entity<InputField>,
    validate: fn(&str) -> Result<()>,
    error: Option<SharedString>,
    on_confirm: TextHandler,
}

impl TextDialog {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        title: &'static str,
        label: &'static str,
        placeholder: &str,
        text: &str,
        button: &'static str,
        validate: fn(&str) -> Result<()>,
        on_confirm: TextHandler,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            title,
            button,
            field: input(label, placeholder, text, 0, window, cx),
            validate,
            error: None,
            on_confirm,
        }
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.field.read(cx).text(cx).trim().to_owned();
        if let Err(error) = (self.validate)(&text) {
            self.error = Some(error.to_string().into());
            cx.notify();
            return;
        }
        cx.emit(DismissEvent);
        (self.on_confirm)(text, window, cx);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for TextDialog {}
impl ModalView for TextDialog {}

impl Focusable for TextDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl Render for TextDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        frame(self.title, cx)
            .key_context("DockerDialog")
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .child(self.field.clone())
            .children(self.error.as_ref().map(error_label))
            .child(buttons(
                self.button,
                cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                cx.listener(|this, _, window, cx| this.confirm(&menu::Confirm, window, cx)),
            ))
    }
}

fn buttons(
    confirm: &'static str,
    on_cancel: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    on_confirm: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    h_flex()
        .justify_end()
        .gap_2()
        .child(Button::new("cancel", "Cancel").on_click(on_cancel))
        .child(
            Button::new("confirm", confirm)
                .style(ButtonStyle::Filled)
                .on_click(on_confirm),
        )
}

/// How to run a container from an image.
pub(crate) struct RunImageDialog {
    operations: Operations,
    image: String,
    pub name: Entity<InputField>,
    pub ports: Entity<InputField>,
    pub volumes: Entity<InputField>,
    pub environment: Entity<InputField>,
    pub command: Entity<InputField>,
    error: Option<SharedString>,
}

/// Splits `a b, c`; a value with spaces is quoted.
fn split_values(text: &str, what: &str) -> Result<Vec<String>> {
    let values =
        shlex::split(text).with_context(|| format!("{what}: a quotation mark is missing"))?;
    Ok(values
        .into_iter()
        .map(|value| value.trim_end_matches(',').to_owned())
        .filter(|value| !value.is_empty())
        .collect())
}

impl RunImageDialog {
    pub fn new(
        operations: Operations,
        image: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = container_name(&image);
        Self {
            name: input("Container name", "my-app", &name, 0, window, cx),
            ports: input("Ports", "8080:80 5432:5432", "", 1, window, cx),
            volumes: input("Volumes", "data:/data /work/src:/src", "", 2, window, cx),
            environment: input(
                "Environment",
                "KEY=value OTHER=\"some value\"",
                "",
                3,
                window,
                cx,
            ),
            command: input("Command", "The default of the image", "", 4, window, cx),
            operations,
            image,
            error: None,
        }
    }

    pub fn options(&self, cx: &App) -> Result<RunOptions> {
        let text = |field: &Entity<InputField>| field.read(cx).text(cx).trim().to_owned();
        let name = text(&self.name);
        let environment = split_values(&text(&self.environment), "Environment")?;
        if environment.iter().any(|value| value.starts_with('=')) {
            bail!("Environment: a name is missing");
        }
        Ok(RunOptions {
            image: self.image.clone(),
            name: (!name.is_empty()).then_some(name),
            ports: split_values(&text(&self.ports), "Ports")?,
            volumes: split_values(&text(&self.volumes), "Volumes")?,
            environment,
            command: shlex::split(&text(&self.command))
                .context("Command: a quotation mark is missing")?,
        })
    }

    fn fields(&self) -> [&Entity<InputField>; 5] {
        [
            &self.name,
            &self.ports,
            &self.volumes,
            &self.environment,
            &self.command,
        ]
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let options = self
            .options(cx)
            .and_then(|options| crate::client::run_args(&options).map(|_| options));
        match options {
            Ok(options) => {
                cx.emit(DismissEvent);
                self.operations.run_image(options, window, cx);
            }
            Err(error) => {
                self.error = Some(error.to_string().into());
                cx.notify();
            }
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for RunImageDialog {}
impl ModalView for RunImageDialog {}

impl Focusable for RunImageDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl Render for RunImageDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        frame(format!("Run {}", self.image), cx)
            .key_context("DockerDialog")
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .capture_action(cx.listener(|this, _: &editor::actions::Tab, window, cx| {
                focus_next_field(&this.fields(), window, cx);
                cx.stop_propagation();
            }))
            .capture_action(
                cx.listener(|this, _: &editor::actions::Backtab, window, cx| {
                    focus_previous_field(&this.fields(), window, cx);
                    cx.stop_propagation();
                }),
            )
            .children(self.fields().map(Clone::clone))
            .child(hint(
                "Separate several values with spaces. The container runs in the background.",
            ))
            .children(self.error.as_ref().map(error_label))
            .child(buttons(
                "Run",
                cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                cx.listener(|this, _, window, cx| this.confirm(&menu::Confirm, window, cx)),
            ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConnectionKind {
    Default,
    Socket,
    Tcp,
    Context,
}

impl ConnectionKind {
    const ALL: [Self; 4] = [Self::Default, Self::Socket, Self::Tcp, Self::Context];

    fn explanation(self) -> &'static str {
        match self {
            Self::Default => {
                "The daemon that the docker command line tool uses: DOCKER_HOST, or the current docker context."
            }
            Self::Socket => "A daemon on this computer.",
            Self::Tcp => {
                "A daemon on another computer. Without TLS anyone who can reach the port controls it. ssh:// addresses use your SSH keys."
            }
            Self::Context => "A context from “docker context ls”.",
        }
    }
}

/// Adds or edits a Docker connection.
pub(crate) struct ConnectionDialog {
    workspace: WeakEntity<Workspace>,
    /// The connection that is edited.
    previous: Option<String>,
    pub kind: ConnectionKind,
    pub name: Entity<InputField>,
    pub socket: Entity<InputField>,
    pub host: Entity<InputField>,
    pub tls_certificates: Entity<InputField>,
    pub context: Entity<InputField>,
    error: Option<SharedString>,
}

impl ConnectionDialog {
    pub fn open(
        workspace: &mut Workspace,
        previous: Option<ConnectionSettings>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let handle = cx.weak_entity();
        workspace.toggle_modal(window, cx, |window, cx| {
            Self::new(handle, previous, window, cx)
        });
    }

    pub fn new(
        workspace: WeakEntity<Workspace>,
        previous: Option<ConnectionSettings>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        use crate::connection::DockerEndpoint;

        let mut kind = ConnectionKind::Default;
        let (mut socket, mut host, mut tls_certificates, mut context) = Default::default();
        match previous
            .as_ref()
            .map(|connection| connection.endpoint.clone())
        {
            None | Some(DockerEndpoint::Default) => {}
            Some(DockerEndpoint::Socket { path }) => {
                kind = ConnectionKind::Socket;
                socket = path;
            }
            Some(DockerEndpoint::Tcp {
                host: address,
                tls_cert_dir,
            }) => {
                kind = ConnectionKind::Tcp;
                host = address;
                tls_certificates = tls_cert_dir.unwrap_or_default();
            }
            Some(DockerEndpoint::Context { name }) => {
                kind = ConnectionKind::Context;
                context = name;
            }
        }
        let previous = previous.map(|connection| connection.name);
        let name = previous.clone().unwrap_or_default();
        Self {
            workspace,
            kind,
            name: input("Name", "Docker", &name, 0, window, cx),
            socket: input("Socket", "/var/run/docker.sock", &socket, 1, window, cx),
            host: input("Address", "tcp://build:2376", &host, 1, window, cx),
            tls_certificates: input(
                "Folder with ca.pem, cert.pem and key.pem (for TLS)",
                "~/.docker/build",
                &tls_certificates,
                2,
                window,
                cx,
            ),
            context: input("Context", "orbstack", &context, 1, window, cx),
            previous,
            error: None,
        }
    }

    pub fn content(&self, cx: &App) -> Result<DockerConnectionContent> {
        let text = |field: &Entity<InputField>| field.read(cx).text(cx).trim().to_owned();
        let mut content = DockerConnectionContent {
            name: text(&self.name),
            ..Default::default()
        };
        if content.name.is_empty() {
            bail!("Enter a name for the connection.");
        }
        let is_taken = self.previous.as_ref() != Some(&content.name)
            && DockerSettings::get_global(cx).is_configured(&content.name);
        if is_taken {
            bail!("There is another connection with this name.");
        }
        match self.kind {
            ConnectionKind::Default => return Ok(content),
            ConnectionKind::Socket => content.socket = Some(text(&self.socket)),
            ConnectionKind::Tcp => {
                content.host = Some(text(&self.host));
                content.tls_certificates =
                    Some(text(&self.tls_certificates)).filter(|folder| !folder.is_empty());
            }
            ConnectionKind::Context => content.context = Some(text(&self.context)),
        }
        let endpoint = ConnectionSettings::from_content(&content).endpoint;
        endpoint.validate()?;
        if endpoint == crate::connection::DockerEndpoint::Default {
            bail!("The Docker connection needs a socket, a host or a context.");
        }
        Ok(content)
    }

    fn fields(&self) -> Vec<&Entity<InputField>> {
        let mut fields = vec![&self.name];
        match self.kind {
            ConnectionKind::Default => {}
            ConnectionKind::Socket => fields.push(&self.socket),
            ConnectionKind::Tcp => fields.extend([&self.host, &self.tls_certificates]),
            ConnectionKind::Context => fields.push(&self.context),
        }
        fields
    }

    fn set_kind(&mut self, kind: ConnectionKind, cx: &mut Context<Self>) {
        self.kind = kind;
        self.error = None;
        cx.notify();
    }

    fn confirm(&mut self, _: &menu::Confirm, _: &mut Window, cx: &mut Context<Self>) {
        match self.content(cx) {
            Ok(content) => {
                save_connection(&self.workspace, self.previous.clone(), Some(content), cx);
                cx.emit(DismissEvent);
            }
            Err(error) => {
                self.error = Some(error.to_string().into());
                cx.notify();
            }
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

/// Writes a connection to the settings in place of `previous`, or removes `previous`.
pub(crate) fn save_connection(
    workspace: &WeakEntity<Workspace>,
    previous: Option<String>,
    content: Option<DockerConnectionContent>,
    cx: &mut App,
) {
    let Some(fs) = workspace
        .read_with(cx, |workspace, _| workspace.app_state().fs.clone())
        .log_err()
    else {
        return;
    };
    let is_new = previous.is_none();
    update_settings_file(fs, cx, move |settings, _| {
        let connections = settings
            .docker
            .get_or_insert_default()
            .connections
            .get_or_insert_default();
        let index = previous.and_then(|previous| {
            connections
                .iter()
                .position(|connection| connection.name.trim() == previous)
        });
        match (index, content) {
            (Some(index), Some(content)) => {
                if let Some(connection) = connections.get_mut(index) {
                    *connection = content;
                }
            }
            (Some(index), None) => {
                connections.remove(index);
            }
            (None, Some(content)) => {
                // Without an entry the standard connection is shown; adding one must not hide it.
                let standard = ConnectionSettings::standard();
                if is_new && connections.is_empty() && content.name != standard.name {
                    connections.push(DockerConnectionContent {
                        name: standard.name,
                        ..Default::default()
                    });
                }
                connections.push(content);
            }
            (None, None) => {}
        }
    });
}

impl EventEmitter<DismissEvent> for ConnectionDialog {}
impl ModalView for ConnectionDialog {}

impl Focusable for ConnectionDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl Render for ConnectionDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = if self.previous.is_some() {
            "Edit Docker Connection"
        } else {
            "Add Docker Connection"
        };
        let selected = ConnectionKind::ALL
            .iter()
            .position(|kind| *kind == self.kind)
            .unwrap_or_default();
        let kind_button = |label: &'static str, kind: ConnectionKind, cx: &mut Context<Self>| {
            ToggleButtonSimple::new(
                label,
                cx.listener(move |this, _, _, cx| this.set_kind(kind, cx)),
            )
        };
        frame(title, cx)
            .key_context("DockerDialog")
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .capture_action(cx.listener(|this, _: &editor::actions::Tab, window, cx| {
                focus_next_field(&this.fields(), window, cx);
                cx.stop_propagation();
            }))
            .capture_action(
                cx.listener(|this, _: &editor::actions::Backtab, window, cx| {
                    focus_previous_field(&this.fields(), window, cx);
                    cx.stop_propagation();
                }),
            )
            .child(
                ToggleButtonGroup::single_row(
                    "docker-connection-kind",
                    [
                        kind_button("Default", ConnectionKind::Default, cx),
                        kind_button("Socket", ConnectionKind::Socket, cx),
                        kind_button("TCP", ConnectionKind::Tcp, cx),
                        kind_button("Context", ConnectionKind::Context, cx),
                    ],
                )
                .selected_index(selected),
            )
            .child(hint(self.kind.explanation()))
            .children(self.fields().into_iter().cloned().collect::<Vec<_>>())
            .children(self.error.as_ref().map(error_label))
            .child(buttons(
                "Save",
                cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                cx.listener(|this, _, window, cx| this.confirm(&menu::Confirm, window, cx)),
            ))
    }
}
