//! What an editor of a request file shows: run buttons, colors, and the variables without a value.

use crate::{
    AddPrivateEnvironment, AddPublicEnvironment, CopyAsCurl, FILE_EXTENSIONS, HttpClient,
    LANGUAGE_NAME, ReloadEnvironments, RunAllRequests, RunRequest, body_format,
    client::{self, Target},
    completion::RequestCompletions,
    navigation::RequestNavigation,
    references, show_error, show_message,
    syntax::{self, Token},
};
use anyhow::Context as _;
use collections::HashSet;
use editor::{Addon, Editor, GutterRunButton, HighlightKey, RunnableTaskStatus};
use gpui::{
    App, AppContext as _, ClipboardItem, Context, Entity, HighlightStyle, KeyContext, Subscription,
    Task, UnderlineStyle, WeakEntity, Window, px,
};
use http_requests::{CancellationToken, RunInput, Source, env, parse};
use language::{Buffer, BufferEvent};
use multi_buffer::{Anchor, MultiBufferOffset, MultiBufferSnapshot, ToPoint as _};
use project::Project;
use settings::SettingsStore;
use std::{ops::Range, rc::Rc, time::Duration};
use theme::ActiveTheme as _;
use ui::SharedString;
use workspace::Workspace;

const UPDATE_DELAY: Duration = Duration::from_millis(100);
/// Larger files have no colors.
const MAX_HIGHLIGHTED_BYTES: usize = 1 << 20;
/// Larger files have no run buttons either; the actions still run their requests.
const MAX_PARSED_BYTES: usize = 4 << 20;
const UNRESOLVED_KEY: HighlightKey = HighlightKey::RequestFile(Token::ALL.len());

const DYNAMIC_VARIABLES: [&str; 6] = [
    "$uuid",
    "$timestamp",
    "$isoTimestamp",
    "$randomInt",
    "$random.uuid",
    "$random.integer",
];

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|editor: &mut Editor, _, cx| {
        if !editor.mode().is_full() || editor.project().is_none() {
            return;
        }
        let Some(buffer) = editor.buffer().read(cx).as_singleton() else {
            return;
        };
        cx.subscribe(&buffer, |editor, buffer, event, cx| {
            if matches!(
                event,
                BufferEvent::LanguageChanged(_) | BufferEvent::FileHandleChanged
            ) {
                sync_editor(editor, &buffer, cx);
            }
        })
        .detach();
        sync_editor(editor, &buffer, cx);
    })
    .detach();
}

fn is_request_file(buffer: &Buffer) -> bool {
    let has_extension = buffer
        .file()
        .and_then(|file| file.path().extension())
        .is_some_and(|extension| FILE_EXTENSIONS.contains(&extension));
    has_extension
        || buffer
            .language()
            .is_some_and(|language| language.name().as_ref() == LANGUAGE_NAME)
}

/// Makes `editor` one for request files, or a plain one again, when its file changed.
fn sync_editor(editor: &mut Editor, buffer: &Entity<Buffer>, cx: &mut Context<Editor>) {
    let is_request_file = is_request_file(buffer.read(cx));
    if let Some(addon) = editor.addon::<RequestFileAddon>() {
        if is_request_file {
            addon.file.clone().update(cx, |file, cx| {
                file.load_environments(cx);
                file.schedule_update(Duration::ZERO, cx);
            });
        } else {
            let completion_provider = addon.completions.inner.clone();
            let semantics_provider = addon.navigation.inner.clone();
            editor.set_completion_provider(completion_provider);
            editor.set_semantics_provider(semantics_provider);
            editor.unregister_addon::<RequestFileAddon>();
            editor.set_gutter_run_buttons(Vec::new(), cx);
            editor
                .clear_highlights_with(&mut |key| matches!(key, HighlightKey::RequestFile(_)), cx);
        }
        return;
    }
    let Some(project) = editor.project().cloned().filter(|_| is_request_file) else {
        return;
    };
    let editor_handle = cx.weak_entity();
    let file = cx.new(|cx| RequestFile::new(editor_handle, buffer.clone(), &project, cx));
    let completions = Rc::new(RequestCompletions {
        inner: editor.completion_provider(),
        file: file.downgrade(),
    });
    let navigation = Rc::new(RequestNavigation {
        inner: editor.semantics_provider(),
        project: project.downgrade(),
        file: file.downgrade(),
    });
    editor.set_completion_provider(Some(completions.clone()));
    editor.set_semantics_provider(Some(navigation.clone()));
    let actions = register_actions(editor, &file);
    editor.register_addon(RequestFileAddon {
        file,
        completions,
        navigation,
        _actions: actions,
    });
    cx.notify();
}

fn register_actions(editor: &mut Editor, file: &Entity<RequestFile>) -> Vec<Subscription> {
    fn on<A: gpui::Action>(
        editor: &mut Editor,
        file: &Entity<RequestFile>,
        run: impl Fn(&mut RequestFile, &mut Window, &mut Context<RequestFile>) + 'static,
    ) -> Subscription {
        let file = file.downgrade();
        editor.register_action::<A>(move |_, window, cx| {
            // The file is gone when the editor is, and then there is nothing to act on.
            file.update(cx, |file, cx| run(file, window, cx)).ok();
        })
    }
    vec![
        on::<RunRequest>(editor, file, |file, _, cx| {
            if let Some(row) = file.caret_row(cx) {
                file.run(Target::Caret(row), cx);
            }
        }),
        on::<RunAllRequests>(editor, file, |file, _, cx| file.run(Target::All, cx)),
        on::<CopyAsCurl>(editor, file, |file, _, cx| file.copy_as_curl(cx)),
        on::<ReloadEnvironments>(editor, file, |file, _, cx| file.load_environments(cx)),
        on::<AddPublicEnvironment>(editor, file, |file, window, cx| {
            file.open_environment_file(false, window, cx)
        }),
        on::<AddPrivateEnvironment>(editor, file, |file, window, cx| {
            file.open_environment_file(true, window, cx)
        }),
    ]
}

pub struct RequestFileAddon {
    pub file: Entity<RequestFile>,
    completions: Rc<RequestCompletions>,
    navigation: Rc<RequestNavigation>,
    _actions: Vec<Subscription>,
}

impl Addon for RequestFileAddon {
    fn extend_key_context(&self, key_context: &mut KeyContext, _: &App) {
        key_context.add("http_request_file");
    }

    fn transform_pasted_text(&self, text: &str, _: &App) -> Option<String> {
        text.trim_start()
            .strip_prefix("curl")?
            .starts_with(char::is_whitespace)
            .then(|| http_requests::curl::from_curl(text))
            .flatten()
    }

    fn format_edits(
        &self,
        snapshot: &MultiBufferSnapshot,
        cx: &App,
    ) -> Option<Vec<(Range<Anchor>, String)>> {
        let settings = snapshot.language_settings_at(MultiBufferOffset(0), cx);
        let indent = if settings.hard_tabs {
            "\t".to_owned()
        } else {
            " ".repeat(settings.tab_size.get() as usize)
        };
        Some(
            body_format::request_body_edits(&snapshot.text(), &indent)
                .into_iter()
                .map(|(range, text)| (anchors(snapshot, range), text))
                .collect(),
        )
    }

    fn to_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn anchors(snapshot: &MultiBufferSnapshot, range: Range<usize>) -> Range<Anchor> {
    snapshot.anchor_after(MultiBufferOffset(range.start))
        ..snapshot.anchor_before(MultiBufferOffset(range.end))
}

struct RunButton {
    position: Anchor,
    tooltip: SharedString,
}

/// What the text says, computed in the background.
struct Analysis {
    buttons: Vec<RunButton>,
    highlights: Vec<Vec<Range<Anchor>>>,
    /// `{{name}}` in the text, without the ones that are computed.
    variables: Vec<(String, Range<Anchor>)>,
    /// The names of `@name = value` lines, and the ones that the scripts in the text set.
    defined: HashSet<String>,
    error: Option<SharedString>,
}

impl Analysis {
    fn new(snapshot: &MultiBufferSnapshot) -> Self {
        let mut this = Self {
            buttons: Vec::new(),
            highlights: vec![Vec::new(); Token::ALL.len()],
            variables: Vec::new(),
            defined: HashSet::default(),
            error: None,
        };
        let length = snapshot.len().0;
        if length > MAX_PARSED_BYTES {
            this.error = Some("The file is too large for run buttons".into());
            return this;
        }
        let text = snapshot.text();
        match parse::parse(&text) {
            Ok(file) => {
                this.defined = file.variables.into_iter().map(|(name, _)| name).collect();
                for entry in file.entries {
                    if let parse::Entry::Request(request) = &entry {
                        for script in request.pre_scripts.iter().chain(&request.handlers) {
                            if let parse::Script::Inline(source) = script {
                                let names = references::script_variables(source);
                                this.defined.extend(names.map(str::to_owned));
                            }
                        }
                    }
                    let block = match entry {
                        parse::Entry::Request(request) => request.block,
                        parse::Entry::Run(run) => run.block,
                    };
                    let name = if block.kind == "run" {
                        block.url
                    } else {
                        block
                            .name
                            .unwrap_or_else(|| format!("{} {}", block.method, block.url))
                    };
                    let row = block.line.min(snapshot.max_point().row);
                    this.buttons.push(RunButton {
                        position: snapshot.anchor_before(language::Point::new(row, 0)),
                        tooltip: format!("Run '{name}'").into(),
                    });
                }
            }
            Err(error) => this.error = Some(error.message.into()),
        }
        if length > MAX_HIGHLIGHTED_BYTES {
            return this;
        }
        for (range, token) in syntax::tokens(&text) {
            if token == Token::Variable
                && let Some((_, name)) = text.get(range.clone()).and_then(syntax::variable_name)
                && !env::is_dynamic(name)
            {
                this.variables
                    .push((name.to_owned(), anchors(snapshot, range.clone())));
            }
            let index = Token::ALL.iter().position(|other| *other == token);
            if let Some(ranges) = index.and_then(|index| this.highlights.get_mut(index)) {
                ranges.push(anchors(snapshot, range));
            }
        }
        this
    }
}

pub struct RequestFile {
    editor: WeakEntity<Editor>,
    buffer: Entity<Buffer>,
    client: Entity<HttpClient>,
    analysis: Option<Analysis>,
    environments: Vec<String>,
    /// The variables of the selected environment.
    environment_variables: HashSet<String>,
    environment_error: Option<SharedString>,
    /// The variables that scripts have set in this project.
    global_names: HashSet<String>,
    unresolved: Vec<SharedString>,
    shown_run: Option<Option<u32>>,
    update_task: Task<()>,
    environment_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl RequestFile {
    pub fn of(editor: &Entity<Editor>, cx: &App) -> Option<Entity<Self>> {
        let addon = editor.read(cx).addon::<RequestFileAddon>()?;
        Some(addon.file.clone())
    }

    fn new(
        editor: WeakEntity<Editor>,
        buffer: Entity<Buffer>,
        project: &Entity<Project>,
        cx: &mut Context<Self>,
    ) -> Self {
        let client = HttpClient::for_project(project, cx);
        let global_names = client.read(cx).globals().names().into_iter().collect();
        let subscriptions = vec![
            cx.subscribe(&buffer, |this, _, event, cx| {
                if matches!(event, BufferEvent::Edited { .. }) {
                    this.schedule_update(UPDATE_DELAY, cx);
                }
            }),
            cx.subscribe(project, |this, _, event, cx| {
                if let project::Event::WorktreeUpdatedEntries(_, entries) = event
                    && entries.iter().any(|(path, _, _)| {
                        matches!(path.file_name(), Some(env::PUBLIC_FILE | env::PRIVATE_FILE))
                    })
                {
                    this.load_environments(cx);
                }
            }),
            cx.observe(&client, |this, client, cx| {
                this.show_run_buttons(cx);
                let names = client.read(cx).globals().names().into_iter().collect();
                if this.global_names != names {
                    this.global_names = names;
                    this.show_highlights(cx);
                }
            }),
            cx.observe_global::<SettingsStore>(|this, cx| this.show_highlights(cx)),
            cx.observe_global::<theme::GlobalTheme>(|this, cx| this.show_highlights(cx)),
        ];
        let mut this = Self {
            editor,
            buffer,
            client,
            analysis: None,
            environments: Vec::new(),
            environment_variables: HashSet::default(),
            environment_error: None,
            global_names,
            unresolved: Vec::new(),
            shown_run: None,
            update_task: Task::ready(()),
            environment_task: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.schedule_update(Duration::ZERO, cx);
        this.load_environments(cx);
        this
    }

    pub fn client(&self) -> &Entity<HttpClient> {
        &self.client
    }

    pub fn environments(&self) -> &[String] {
        &self.environments
    }

    /// The names of the variables that have no value in the selected environment.
    pub fn unresolved(&self) -> &[SharedString] {
        &self.unresolved
    }

    /// The names that `{{` can be completed with.
    pub(crate) fn variable_names(&self) -> Vec<String> {
        let defined = self
            .analysis
            .iter()
            .flat_map(|analysis| analysis.defined.iter());
        let mut names: Vec<String> = defined
            .chain(&self.environment_variables)
            .chain(&self.global_names)
            .cloned()
            .chain(DYNAMIC_VARIABLES.map(str::to_owned))
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// Why the file or its environments cannot be read.
    pub fn error(&self) -> Option<SharedString> {
        self.environment_error.clone().or_else(|| {
            self.analysis
                .as_ref()
                .and_then(|analysis| analysis.error.clone())
        })
    }

    pub fn has_file(&self, cx: &App) -> bool {
        self.buffer.read(cx).file().is_some()
    }

    pub fn is_running(&self, cx: &App) -> bool {
        self.client
            .read(cx)
            .running()
            .is_some_and(|running| running.buffer == self.buffer.entity_id())
    }

    pub fn source(&self, cx: &App) -> anyhow::Result<Source> {
        Ok(self.client.read(cx).source(&self.buffer, cx)?.0)
    }

    /// The selected environment, if it still exists.
    pub fn environment(&self, cx: &mut App) -> Option<String> {
        let source = self.source(cx).ok()?;
        self.client
            .update(cx, |client, cx| client.environment(&source, cx))
            .filter(|environment| self.environments.contains(environment))
    }

    pub fn set_environment(&mut self, environment: Option<String>, cx: &mut Context<Self>) {
        let Ok(source) = self.source(cx) else {
            return;
        };
        self.client.update(cx, |client, cx| {
            client.set_environment(&source, environment, cx)
        });
        self.load_environments(cx);
    }

    pub fn run(&mut self, target: Target, cx: &mut Context<Self>) {
        self.client
            .update(cx, |client, cx| client.run(&self.buffer, target, cx));
    }

    fn caret_row(&self, cx: &mut App) -> Option<u32> {
        self.editor
            .update(cx, |editor, cx| {
                let snapshot = editor.buffer().read(cx).snapshot(cx);
                editor
                    .selections
                    .newest_anchor()
                    .head()
                    .to_point(&snapshot)
                    .row
            })
            .ok()
    }

    pub(crate) fn schedule_update(&mut self, delay: Duration, cx: &mut Context<Self>) {
        self.update_task = cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let Ok(Ok(snapshot)) = this.update(cx, |this, cx| {
                this.editor
                    .update(cx, |editor, cx| editor.buffer().read(cx).snapshot(cx))
            }) else {
                return;
            };
            let analysis = cx
                .background_spawn(async move { Analysis::new(&snapshot) })
                .await;
            this.update(cx, |this, cx| {
                this.analysis = Some(analysis);
                this.shown_run = None;
                this.show_run_buttons(cx);
                this.show_highlights(cx);
            })
            .ok();
        });
    }

    fn show_run_buttons(&mut self, cx: &mut Context<Self>) {
        let running = self
            .client
            .read(cx)
            .running()
            .filter(|running| running.buffer == self.buffer.entity_id())
            .and_then(|running| running.row);
        cx.notify();
        if self.shown_run == Some(running) {
            return;
        }
        let Some(analysis) = &self.analysis else {
            return;
        };
        self.shown_run = Some(running);
        let this = cx.weak_entity();
        self.editor
            .update(cx, |editor, cx| {
                let snapshot = editor.buffer().read(cx).snapshot(cx);
                let buttons = analysis
                    .buttons
                    .iter()
                    .map(|button| {
                        let position = button.position;
                        let this = this.clone();
                        let row = position.to_point(&snapshot).row;
                        GutterRunButton {
                            position,
                            status: (running == Some(row)).then_some(RunnableTaskStatus::Running),
                            tooltip: button.tooltip.clone(),
                            on_click: Rc::new(move |_, cx| {
                                this.update(cx, |this, cx| this.run_at(position, cx)).ok();
                            }),
                        }
                    })
                    .collect();
                editor.set_gutter_run_buttons(buttons, cx);
            })
            .ok();
    }

    /// Runs the request whose line is at `position` now, wherever edits moved it.
    fn run_at(&mut self, position: Anchor, cx: &mut Context<Self>) {
        let row = self.editor.update(cx, |editor, cx| {
            position
                .to_point(&editor.buffer().read(cx).snapshot(cx))
                .row
        });
        if let Ok(row) = row {
            self.run(Target::Line(row), cx);
        }
    }

    fn show_highlights(&mut self, cx: &mut Context<Self>) {
        let Some(analysis) = &self.analysis else {
            return;
        };
        let has_grammar = self
            .buffer
            .read(cx)
            .language()
            .is_some_and(|language| language.grammar().is_some());
        let mut unresolved_ranges = Vec::new();
        self.unresolved.clear();
        for (name, range) in &analysis.variables {
            if analysis.defined.contains(name)
                || self.environment_variables.contains(name)
                || self.global_names.contains(name)
            {
                continue;
            }
            unresolved_ranges.push(range.clone());
            if !self.unresolved.iter().any(|other| other == name) {
                self.unresolved.push(name.clone().into());
            }
        }
        let syntax = cx.theme().syntax().clone();
        let unresolved_style = HighlightStyle {
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(cx.theme().status().error),
                wavy: true,
            }),
            ..HighlightStyle::default()
        };
        self.editor
            .update(cx, |editor, cx| {
                for (index, (token, ranges)) in
                    Token::ALL.iter().zip(&analysis.highlights).enumerate()
                {
                    let ranges = if has_grammar {
                        Vec::new()
                    } else {
                        ranges.clone()
                    };
                    let style = syntax
                        .style_for_name(token.theme_name())
                        .unwrap_or_default();
                    editor.highlight_text(HighlightKey::RequestFile(index), ranges, style, cx);
                }
                editor.highlight_text(UNRESOLVED_KEY, unresolved_ranges, unresolved_style, cx);
            })
            .ok();
        cx.notify();
    }

    pub fn load_environments(&mut self, cx: &mut Context<Self>) {
        let Ok(source) = self.source(cx) else {
            return;
        };
        let environment = self
            .client
            .update(cx, |client, cx| client.environment(&source, cx));
        let load = cx.background_spawn(async move {
            http_requests::launch::environment_names(
                source.file.as_deref(),
                source.root.as_deref(),
                environment.as_deref(),
            )
        });
        self.environment_task = cx.spawn(async move |this, cx| {
            let result = load.await;
            this.update(cx, |this, cx| {
                let (environments, variables, error) = match result {
                    Ok((environments, variables)) => (environments, variables, None),
                    Err(error) => (Vec::new(), Vec::new(), Some(error.message.into())),
                };
                this.environments = environments;
                this.environment_variables = variables.into_iter().collect();
                this.environment_error = error;
                this.show_highlights(cx);
                cx.notify();
            })
            .ok();
        });
    }

    fn workspace(&self, cx: &App) -> Option<WeakEntity<Workspace>> {
        let workspace = self.editor.upgrade()?.read(cx).workspace()?;
        Some(workspace.downgrade())
    }

    fn copy_as_curl(&mut self, cx: &mut Context<Self>) {
        let (Some(row), Some(workspace)) = (self.caret_row(cx), self.workspace(cx)) else {
            return;
        };
        let source = self.source(cx);
        let environment = self.environment(cx);
        let globals = self.client.read(cx).globals().snapshot();
        cx.spawn(async move |_, cx| {
            let result = async {
                let source = source?;
                cx.background_spawn(async move {
                    let (index, _) = client::find_request(&source.text, Target::Caret(row))?;
                    let input = RunInput::new(
                        &source.text,
                        index,
                        source.file.as_deref(),
                        source.root.as_deref(),
                        environment.as_deref(),
                    );
                    anyhow::Ok(http_requests::curl(
                        &input,
                        &globals,
                        &CancellationToken::new(),
                    )?)
                })
                .await
            }
            .await;
            let title = "Cannot convert the request to cURL";
            if let Some(command) = show_error(&workspace, title, result, cx) {
                workspace
                    .update(cx, |workspace, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(command));
                        show_message(workspace, "The request was copied as a cURL command", cx);
                    })
                    .ok();
            }
        })
        .detach();
    }

    fn open_environment_file(
        &mut self,
        is_private: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace(cx) else {
            return;
        };
        let source = self.source(cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let source = source?;
                let file = source
                    .file
                    .context("save the request file first, so that its folder is known")?;
                let path = cx
                    .background_spawn(async move {
                        env::environment_file(&file, source.root.as_deref(), is_private)
                    })
                    .await?;
                workspace
                    .update_in(cx, |workspace, window, cx| {
                        workspace.open_abs_path(path, Default::default(), window, cx)
                    })?
                    .await?;
                this.update(cx, |this, cx| this.load_environments(cx))
            }
            .await;
            show_error(&workspace, "Cannot open the environment file", result, cx);
        })
        .detach();
    }
}
