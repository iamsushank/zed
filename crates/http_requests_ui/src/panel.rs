//! The HTTP Client tool window: the requests that were sent, and the selected response.

use crate::{
    HttpClient, ToggleFocus,
    body_format::{self, BodyKind},
    client::HttpClientEvent,
    show_error, show_message,
};
use anyhow::Context as _;
use chrono::{DateTime, Local};
use editor::Editor;
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, ClipboardItem, Entity, EventEmitter, FocusHandle,
    Focusable, Image, ImageFormat, ObjectFit, ScrollStrategy, Subscription, Task,
    UniformListScrollHandle, WeakEntity, Window, actions, img, uniform_list,
};
use http_requests::{HistoryEntry, HttpExchange};
use language::{Buffer, language_settings::SoftWrap};
use project::{DirectoryLister, Project};
use search::{BufferSearchBar, buffer_search};
use std::{ops::Range, sync::Arc};
use ui::{
    Button, Icon, IconButton, IconName, IconSize, Label, LabelSize, ListItem, SpinnerLabel,
    ToggleButtonGroup, ToggleButtonGroupStyle, ToggleButtonSimple, Tooltip, prelude::*,
};
use util::{ResultExt as _, truncate_and_trailoff};
use workspace::{
    Toast, ToggleWorktreeSecurity, ToolbarItemView as _, Workspace,
    dock::{
        DockPosition, Panel, PanelEvent, tool_window_empty_state, tool_window_empty_text,
        tool_window_title,
    },
    item::ItemHandle,
    notifications::NotificationId,
};

actions!(
    http_client,
    [
        /// Copies the shown part of the response: its body, its headers or the request.
        CopyResponse,
        /// Saves the body of the response to a file.
        SaveResponse,
        /// Shows the body as received, or formatted.
        ToggleRawResponse,
    ]
);

const DEFAULT_HEIGHT: f32 = 300.;
const HISTORY_WIDTH: f32 = 300.;
/// The rest of a longer text is not shown, only saved and copied.
const MAX_SHOWN_BYTES: usize = 4 << 20;
/// Longer texts have no colors.
const MAX_HIGHLIGHTED_BYTES: usize = 2 << 20;
const MAX_NOTICE_CHARACTERS: usize = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Response,
    Headers,
    Request,
    /// What the scripts of the request reported.
    Tests,
}

/// What the tab shows of the selected exchange.
enum Content {
    None,
    Text {
        editor: Entity<Editor>,
        /// Only the start is shown.
        is_cut: bool,
    },
    Image(Arc<Image>),
    Message(SharedString),
}

struct ShownText {
    text: String,
    language: Option<&'static str>,
    is_cut: bool,
}

pub struct HttpClientPanel {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    client: Entity<HttpClient>,
    is_loaded: bool,
    tab: Tab,
    is_raw: bool,
    content: Content,
    content_task: Task<()>,
    search_bar: Option<Entity<BufferSearchBar>>,
    list_scroll_handle: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl HttpClientPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> anyhow::Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, window, cx| {
            Self::new(workspace, window, cx)
        })
    }

    pub fn new(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let project = workspace.project().clone();
        let client = HttpClient::for_project(&project, cx);
        let workspace = cx.weak_entity();
        cx.new(|cx| Self {
            focus_handle: cx.focus_handle(),
            workspace,
            project,
            _subscriptions: vec![
                cx.observe(&client, |_, _, cx| cx.notify()),
                cx.subscribe_in(&client, window, Self::on_client_event),
            ],
            client,
            is_loaded: false,
            tab: Tab::default(),
            is_raw: false,
            content: Content::None,
            content_task: Task::ready(()),
            search_bar: None,
            list_scroll_handle: UniformListScrollHandle::new(),
        })
    }

    fn on_client_event(
        &mut self,
        _: &Entity<HttpClient>,
        event: &HttpClientEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            // Opening the panel updates it, which has to wait for the end of this update.
            HttpClientEvent::Started => {
                let workspace = self.workspace.clone();
                window.defer(cx, move |window, cx| {
                    workspace
                        .update(cx, |workspace, cx| {
                            workspace.open_panel::<Self>(window, cx);
                        })
                        .log_err();
                });
            }
            HttpClientEvent::SelectionChanged => {
                self.tab = Tab::Response;
                self.is_raw = false;
                self.update_content(window, cx);
            }
            HttpClientEvent::Failed { title, message } => {
                let error = anyhow::anyhow!("{message}");
                show_error::<()>(&self.workspace, title, Err(error), cx);
            }
            HttpClientEvent::NotTrusted => {
                self.workspace
                    .update(cx, |workspace, cx| {
                        workspace.show_toast(
                            Toast::new(
                                NotificationId::unique::<ToggleWorktreeSecurity>(),
                                "The request was not sent: trust this project first, as its files decide what is sent and where",
                            )
                            .on_click("Manage Trust…", |window, cx| {
                                window.dispatch_action(ToggleWorktreeSecurity.boxed_clone(), cx);
                            }),
                            cx,
                        );
                    })
                    .log_err();
            }
        }
    }

    fn exchange(&self, cx: &App) -> Option<Arc<HttpExchange>> {
        self.client.read(cx).selected_exchange().cloned()
    }

    fn set_content(&mut self, content: Content, cx: &mut Context<Self>) {
        if let Content::Image(image) = std::mem::replace(&mut self.content, content) {
            image.remove_asset(cx);
        }
        cx.notify();
    }

    fn update_content(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.content_task = Task::ready(());
        let Some(exchange) = self.exchange(cx) else {
            self.set_content(Content::None, cx);
            return;
        };
        let content = match self.tab {
            Tab::Response => content_without_text(&exchange),
            Tab::Tests if script_report(&exchange).is_empty() => {
                Some(Content::Message("No tests".into()))
            }
            _ => None,
        };
        if let Some(content) = content {
            self.set_content(content, cx);
            return;
        }
        let tab = self.tab;
        let is_raw = self.is_raw;
        let text = cx.background_spawn(async move { shown_text(&exchange, tab, is_raw) });
        let languages = self.project.read(cx).languages().clone();
        self.content_task = cx.spawn_in(window, async move |this, cx| {
            let ShownText {
                text,
                language,
                is_cut,
            } = text.await;
            let language = match language.filter(|_| text.len() <= MAX_HIGHLIGHTED_BYTES) {
                // A language that comes from an extension may be missing.
                Some(name) => languages.language_for_name(name).await.ok(),
                None => None,
            };
            this.update_in(cx, |this, window, cx| {
                let buffer = cx.new(|cx| {
                    let mut buffer = Buffer::local(text, cx);
                    buffer.set_language(language, cx);
                    buffer
                });
                let editor = cx.new(|cx| {
                    let mut editor = Editor::for_buffer(buffer, None, window, cx);
                    editor.set_read_only(true);
                    editor.set_soft_wrap_mode(SoftWrap::EditorWidth, cx);
                    editor.set_show_edit_predictions(Some(false), window, cx);
                    editor.disable_runnables();
                    editor
                });
                if let Some(search_bar) = &this.search_bar {
                    search_bar.update(cx, |search_bar, cx| {
                        search_bar.set_active_pane_item(
                            Some(&editor as &dyn ItemHandle),
                            window,
                            cx,
                        );
                    });
                }
                let had_focus = matches!(
                    &this.content,
                    Content::Text { editor, .. } if editor.focus_handle(cx).is_focused(window)
                );
                if had_focus {
                    window.focus(&editor.focus_handle(cx), cx);
                }
                this.set_content(Content::Text { editor, is_cut }, cx);
            })
            .ok();
        });
    }

    fn render_tabs<const COUNT: usize>(
        &self,
        tabs: [(String, Tab); COUNT],
        cx: &Context<Self>,
    ) -> AnyElement {
        let selected_tab = tabs
            .iter()
            .position(|(_, tab)| *tab == self.tab)
            .unwrap_or_default();
        ToggleButtonGroup::single_row(
            "http-client-tabs",
            tabs.map(|(label, tab)| {
                ToggleButtonSimple::new(
                    label,
                    cx.listener(move |this, _, window, cx| this.set_tab(tab, window, cx)),
                )
            }),
        )
        .style(ToggleButtonGroupStyle::Outlined)
        .selected_index(selected_tab)
        .auto_width()
        .into_any_element()
    }

    fn set_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.update_content(window, cx);
        }
    }

    fn toggle_raw(&mut self, _: &ToggleRawResponse, window: &mut Window, cx: &mut Context<Self>) {
        self.is_raw = !self.is_raw;
        self.update_content(window, cx);
        cx.notify();
    }

    fn find(
        &mut self,
        action: &buffer_search::Deploy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Content::Text { editor, .. } = &self.content else {
            cx.propagate();
            return;
        };
        let editor = editor.clone();
        let search_bar = match &self.search_bar {
            Some(search_bar) => search_bar.clone(),
            None => {
                let search_bar = cx.new(|cx| BufferSearchBar::new(None, window, cx));
                self._subscriptions
                    .push(cx.observe(&search_bar, |_, _, cx| cx.notify()));
                self.search_bar = Some(search_bar.clone());
                search_bar
            }
        };
        search_bar.update(cx, |search_bar, cx| {
            search_bar.set_active_pane_item(Some(&editor as &dyn ItemHandle), window, cx);
            search_bar.deploy(action, None, window, cx)
        });
        cx.notify();
    }

    fn copy(&mut self, _: &CopyResponse, _: &mut Window, cx: &mut Context<Self>) {
        let text = match &self.content {
            Content::Text {
                editor,
                is_cut: false,
            } => Some(editor.read(cx).text(cx)),
            Content::Text { .. } => self
                .exchange(cx)
                .and_then(|exchange| exchange.response.as_ref()?.body.clone()),
            Content::Image(image) => {
                cx.write_to_clipboard(ClipboardItem::new_image(image));
                None
            }
            Content::None | Content::Message(_) => None,
        };
        if let Some(text) = text {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn save(&mut self, _: &SaveResponse, window: &mut Window, cx: &mut Context<Self>) {
        let Some(exchange) = self.exchange(cx) else {
            return;
        };
        if !has_body(&exchange) {
            return;
        }
        let name = suggested_file_name(&exchange);
        let Ok(path) = self.workspace.update(cx, |workspace, cx| {
            workspace.prompt_for_new_path(
                DirectoryLister::Project(self.project.clone()),
                Some(name),
                window,
                cx,
            )
        }) else {
            return;
        };
        let workspace = self.workspace.clone();
        let fs = self.project.read(cx).fs().clone();
        cx.spawn(async move |_, cx| {
            let Some(path) = path.await.ok().flatten().and_then(|mut paths| paths.pop()) else {
                return;
            };
            let result = async {
                let response = exchange.response.as_ref().context("there is no response")?;
                fs.write(&path, response.body_bytes()).await?;
                anyhow::Ok(response.truncated)
            }
            .await;
            if let Some(is_truncated) =
                show_error(&workspace, "Cannot save the response", result, cx)
            {
                let mut message = format!("Saved the response to {}", path.display());
                if is_truncated {
                    message.push_str(". It is incomplete: the rest was not received");
                }
                workspace
                    .update(cx, |workspace, cx| show_message(workspace, message, cx))
                    .ok();
            }
        })
        .detach();
    }

    fn select_by(&mut self, step: isize, cx: &mut Context<Self>) {
        self.client.update(cx, |client, cx| {
            let entries = client.entries();
            let current = client
                .selected()
                .and_then(|id| entries.iter().position(|entry| entry.id == id));
            let index = match current {
                Some(index) => index.saturating_add_signed(step),
                None => 0,
            };
            if let Some(id) = entries.get(index).map(|entry| entry.id.clone()) {
                client.select(&id, cx);
                self.list_scroll_handle
                    .scroll_to_item(index, ScrollStrategy::Nearest);
            }
        });
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let client = self.client.read(cx);
        let is_running = client.running().is_some();
        let is_empty = client.entries().is_empty();
        let button = |id: &'static str, icon: IconName, tooltip: &'static str| {
            IconButton::new(id, icon)
                .icon_size(IconSize::Small)
                .aria_label(tooltip)
                .tooltip(Tooltip::text(tooltip))
        };
        h_flex()
            .flex_none()
            .h(spec_rems(41.))
            .px(spec_rems(8.))
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(tool_window_title("HTTP Client"))
            .child(div().flex_1())
            .child(
                button("http-client-panel-stop", IconName::Stop, "Stop Request")
                    .disabled(!is_running)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.client.update(cx, |client, cx| client.stop(cx))
                    })),
            )
            .child(
                button("http-client-reload", IconName::RotateCw, "Reload History").on_click(
                    cx.listener(|this, _, _, cx| {
                        this.client
                            .update(cx, |client, cx| client.reload_history(cx))
                    }),
                ),
            )
            .child(
                button("http-client-clear", IconName::Trash, "Clear History")
                    .disabled(is_empty)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.client
                            .update(cx, |client, cx| client.clear_history(cx))
                    })),
            )
    }

    fn render_entries(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let client = self.client.read(cx);
        let selected = client.selected();
        let entries = client.entries().get(range.clone()).unwrap_or_default();
        range
            .zip(entries)
            .map(|(index, entry)| {
                let id = entry.id.clone();
                ListItem::new(("http-client-entry", index))
                    .toggle_state(selected == Some(entry.id.as_str()))
                    .child(render_entry(entry))
                    .tooltip(Tooltip::text(
                        entry.error.clone().unwrap_or_else(|| entry.url.clone()),
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&this.focus_handle, cx);
                        this.client.update(cx, |client, cx| client.select(&id, cx));
                    }))
                    .into_any_element()
            })
            .collect()
    }

    fn render_history(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let client = self.client.read(cx);
        let count = client.entries().len();
        let unsupported = client.unsupported_reason(cx);
        v_flex()
            .flex_none()
            .w(px(HISTORY_WIDTH))
            .h_full()
            .border_r_1()
            .border_color(cx.theme().colors().border)
            .map(|this| {
                if count > 0 {
                    this.child(
                        uniform_list(
                            "http-client-history",
                            count,
                            cx.processor(Self::render_entries),
                        )
                        .track_scroll(&self.list_scroll_handle)
                        .size_full(),
                    )
                } else {
                    this.child(render_message(
                        "No requests yet",
                        unsupported.unwrap_or(
                            "Run a request from an .http file with the button beside it.",
                        ),
                    ))
                }
            })
    }

    fn render_running(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let running = self.client.read(cx).running()?;
        let (method, url) = running.sending.clone().unwrap_or_default();
        Some(
            v_flex()
                .debug_selector(|| "http-client-running".into())
                .size_full()
                .p_4()
                .gap_2()
                .items_start()
                .child(
                    h_flex()
                        .gap_2()
                        .child(SpinnerLabel::new())
                        .child(Label::new("Sending request…")),
                )
                .child(
                    Label::new(format!("{method} {url}"))
                        .color(Color::Muted)
                        .truncate(),
                )
                .child(
                    Button::new("http-client-stop-request", "Stop Request").on_click(cx.listener(
                        |this, _, _, cx| this.client.update(cx, |client, cx| client.stop(cx)),
                    )),
                )
                .into_any_element(),
        )
    }

    fn render_exchange(&self, exchange: &HttpExchange, cx: &mut Context<Self>) -> AnyElement {
        let response = exchange.response.as_ref();
        let can_format = self.tab == Tab::Response && body_kind_of(exchange) != BodyKind::Text;
        let header_label = match response {
            Some(response) => format!("Headers ({})", response.headers.len()),
            None => "Headers".to_owned(),
        };
        let response_tab = ("Response".to_owned(), Tab::Response);
        let header_tab = (header_label, Tab::Headers);
        let request_tab = ("Request".to_owned(), Tab::Request);
        let tabs = match tests_label(exchange) {
            Some(label) => self.render_tabs(
                [response_tab, header_tab, request_tab, (label, Tab::Tests)],
                cx,
            ),
            None => self.render_tabs([response_tab, header_tab, request_tab], cx),
        };
        let is_text = matches!(self.content, Content::Text { .. });
        let search_bar = self
            .search_bar
            .clone()
            .filter(|search_bar| is_text && !search_bar.read(cx).is_dismissed());
        let raw_label = if self.is_raw {
            "Show Formatted"
        } else {
            "Show Raw"
        };
        let button = |id: &'static str, icon: IconName, tooltip: &'static str| {
            IconButton::new(id, icon)
                .icon_size(IconSize::Small)
                .aria_label(tooltip)
                .tooltip(Tooltip::text(tooltip))
        };
        v_flex()
            .size_full()
            .child(render_status(exchange))
            .children(response.into_iter().flat_map(|response| {
                response.redirects.iter().take(5).map(|redirect| {
                    div().px_2().child(
                        Label::new(format!(
                            "{} {} → {}",
                            redirect.status, redirect.status_text, redirect.location
                        ))
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                    )
                })
            }))
            .children(
                notices(exchange, self.tab, &self.content)
                    .into_iter()
                    .map(|notice| {
                        h_flex()
                            .px_2()
                            .gap_1()
                            .child(
                                Icon::new(IconName::Warning)
                                    .size(IconSize::XSmall)
                                    .color(Color::Warning),
                            )
                            .child(Label::new(notice).size(LabelSize::Small).truncate())
                    }),
            )
            .child(
                h_flex()
                    .flex_none()
                    .p_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().colors().border)
                    .child(tabs)
                    .child(div().flex_1())
                    .when(can_format, |this| {
                        this.child(
                            Button::new("http-client-raw", raw_label)
                                .label_size(LabelSize::Small)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_raw(&ToggleRawResponse, window, cx)
                                })),
                        )
                    })
                    .child(
                        button("http-client-find", IconName::MagnifyingGlass, "Find…")
                            .disabled(!is_text)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.find(&buffer_search::Deploy::find(), window, cx)
                            })),
                    )
                    .child(
                        button("http-client-copy", IconName::Copy, "Copy")
                            .disabled(!is_text && !matches!(self.content, Content::Image(_)))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.copy(&CopyResponse, window, cx)
                            })),
                    )
                    .child(
                        button(
                            "http-client-save",
                            IconName::Download,
                            "Save Response Body…",
                        )
                        .disabled(!has_body(exchange))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.save(&SaveResponse, window, cx)),
                        ),
                    ),
            )
            .when_some(search_bar, |this, search_bar| {
                this.child(
                    div()
                        .flex_none()
                        .p_1()
                        .border_b_1()
                        .border_color(cx.theme().colors().border)
                        .child(search_bar),
                )
            })
            .child(
                div()
                    .debug_selector(|| "http-client-content".into())
                    .flex_1()
                    .min_h_0()
                    .child(match &self.content {
                        Content::None => div().into_any_element(),
                        Content::Text { editor, .. } => editor.clone().into_any_element(),
                        Content::Image(image) => img(image.clone())
                            .size_full()
                            .object_fit(ObjectFit::ScaleDown)
                            .into_any_element(),
                        Content::Message(message) => {
                            render_message(message.clone(), "").into_any_element()
                        }
                    }),
            )
            .into_any_element()
    }
}

fn render_message(title: impl Into<SharedString>, detail: impl Into<SharedString>) -> Div {
    let detail: SharedString = detail.into();
    tool_window_empty_state(title).when(!detail.is_empty(), |this| {
        this.child(tool_window_empty_text(detail))
    })
}

fn status_color(status: Option<u16>) -> Color {
    match status {
        Some(200..=299) => Color::Success,
        Some(300..=399) => Color::Warning,
        Some(100..=199) => Color::Muted,
        _ => Color::Error,
    }
}

fn render_entry(entry: &HistoryEntry) -> impl IntoElement {
    let status = entry
        .status
        .map_or_else(|| "ERR".to_owned(), |status| status.to_string());
    let time = DateTime::from_timestamp_millis(entry.time_ms as i64)
        .map(|time| time.with_timezone(&Local).format("%H:%M:%S").to_string())
        .unwrap_or_default();
    h_flex()
        .w_full()
        .gap_2()
        .child(
            Label::new(status)
                .size(LabelSize::Small)
                .color(status_color(entry.status)),
        )
        .child(
            Label::new(entry.method.clone())
                .size(LabelSize::Small)
                .color(Color::Muted),
        )
        .child(
            div().flex_1().min_w_0().child(
                Label::new(entry.name.clone().unwrap_or_else(|| entry.url.clone()))
                    .size(LabelSize::Small)
                    .truncate(),
            ),
        )
        .child(Label::new(time).size(LabelSize::XSmall).color(Color::Muted))
}

fn render_status(exchange: &HttpExchange) -> impl IntoElement {
    let muted = |text: String| Label::new(text).size(LabelSize::Small).color(Color::Muted);
    h_flex()
        .flex_none()
        .w_full()
        .px_2()
        .py_1()
        .gap_2()
        .map(|this| match &exchange.response {
            Some(response) => this
                .child(
                    Label::new(
                        format!("{} {}", response.status, response.status_text)
                            .trim_end()
                            .to_owned(),
                    )
                    .color(status_color(Some(response.status))),
                )
                .child(muted(response.version.clone()))
                .child(
                    div()
                        .id("http-client-time")
                        .child(muted(body_format::format_duration(response.total_ms)))
                        .tooltip(Tooltip::text(format!(
                            "Headers after {}",
                            body_format::format_duration(response.ttfb_ms)
                        ))),
                )
                .child(muted(body_format::format_size(response.size))),
            None => this.child(Label::new("No response").color(Color::Error)),
        })
        .child(
            div().min_w_0().child(
                muted(format!(
                    "{} {}",
                    exchange.request.method, exchange.request.url
                ))
                .truncate(),
            ),
        )
}

/// What the user should know about how the exchange is shown.
fn notices(exchange: &HttpExchange, tab: Tab, content: &Content) -> Vec<SharedString> {
    let mut notices = Vec::new();
    if let Some(response) = &exchange.response {
        if response.truncated {
            notices.push(
                format!(
                    "The response is larger than {}: the rest was not received",
                    body_format::format_size(http_requests::exec::MAX_BODY as f64)
                )
                .into(),
            );
        }
        if let Some(encoding) = &response.undecoded {
            notices.push(format!("The body could not be decoded: {encoding}").into());
        }
        if response.redirects.len() > 5 {
            notices.push(format!("{} redirects were followed", response.redirects.len()).into());
        }
    }
    if let Some(script) = &exchange.script {
        if let Some(error) = &script.error {
            let error = error.lines().next().unwrap_or_default();
            let error = truncate_and_trailoff(error, MAX_NOTICE_CHARACTERS);
            notices.push(format!("Response handler error: {error}").into());
        }
        let failed = script.tests.iter().filter(|test| !test.passed).count();
        match failed {
            0 => {}
            1 => notices.push("1 test failed".into()),
            _ => notices.push(format!("{failed} tests failed").into()),
        }
    }
    if tab == Tab::Response && matches!(content, Content::Text { is_cut: true, .. }) {
        notices.push(
            format!(
                "Only the first {} are shown. Copy or save the response for all of it",
                body_format::format_size(MAX_SHOWN_BYTES as f64)
            )
            .into(),
        );
    }
    notices
}

fn has_body(exchange: &HttpExchange) -> bool {
    exchange
        .response
        .as_ref()
        .is_some_and(|response| !response.body_bytes().is_empty())
}

fn body_kind_of(exchange: &HttpExchange) -> BodyKind {
    let Some(response) = &exchange.response else {
        return BodyKind::Text;
    };
    // The content type and the first bytes decide; a whole body is only parsed to show it.
    match &response.content_type {
        Some(content_type) if response.body.is_some() => {
            body_format::kind_of_content_type(content_type).unwrap_or(BodyKind::Text)
        }
        _ => BodyKind::Text,
    }
}

/// What the Response tab shows when the body is not text.
fn content_without_text(exchange: &HttpExchange) -> Option<Content> {
    let Some(response) = &exchange.response else {
        let error = exchange.entry.error.clone();
        return Some(Content::Message(
            error.unwrap_or_else(|| "No response".to_owned()).into(),
        ));
    };
    let bytes = response.body_bytes();
    if bytes.is_empty() {
        return Some(Content::Message("The response has no body".into()));
    }
    let content_type = response.content_type.as_deref();
    // The picture of an SVG may refer to other files and hosts, so it is shown as text.
    if let Some(format) = content_type.and_then(ImageFormat::from_mime_type)
        && format != ImageFormat::SVG
        && !response.truncated
    {
        return Some(Content::Image(Arc::new(Image::from_bytes(
            format,
            bytes.to_vec(),
        ))));
    }
    if response.body.is_some() {
        return None;
    }
    Some(Content::Message(
        format!(
            "Binary response: {}, {}",
            content_type.unwrap_or("unknown type"),
            body_format::format_size(response.size)
        )
        .into(),
    ))
}

fn shown_text(exchange: &HttpExchange, tab: Tab, is_raw: bool) -> ShownText {
    let header_lines = |headers: &[(String, String)]| {
        headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}\n"))
            .collect::<String>()
    };
    let response = exchange.response.as_ref();
    let (mut text, language) = match tab {
        Tab::Response => {
            let body = response
                .and_then(|response| response.body.as_deref())
                .unwrap_or_default();
            let content_type = response.and_then(|response| response.content_type.as_deref());
            let kind = body_format::body_kind(content_type, body);
            let text = if is_raw {
                body.to_owned()
            } else {
                body_format::pretty_body(kind, body)
            };
            (text, kind.language())
        }
        Tab::Headers => (
            response
                .map(|response| header_lines(&response.headers))
                .unwrap_or_default(),
            None,
        ),
        Tab::Request => {
            let request = &exchange.request;
            let mut text = format!("{} {}\n", request.method, request.url);
            text.push_str(&header_lines(&request.headers));
            if let Some(body) = &request.body {
                text.push('\n');
                text.push_str(&body.display());
            }
            (text, None)
        }
        Tab::Tests => (script_report(exchange), None),
    };
    let is_cut = text.len() > MAX_SHOWN_BYTES;
    if is_cut {
        let end = text.floor_char_boundary(MAX_SHOWN_BYTES);
        text.truncate(end);
    }
    ShownText {
        text,
        language,
        is_cut,
    }
}

/// The label of the tab with the results of scripts. `None` when the request has no script.
fn tests_label(exchange: &HttpExchange) -> Option<String> {
    if exchange.script.is_none() && exchange.pre_script.is_none() {
        return None;
    }
    let tests = exchange
        .script
        .as_ref()
        .map(|script| script.tests.as_slice())
        .unwrap_or_default();
    if tests.is_empty() {
        return Some("Tests".to_owned());
    }
    let passed = tests.iter().filter(|test| test.passed).count();
    Some(format!("Tests ({passed}/{})", tests.len()))
}

/// The error, the tests and the logs of the scripts of a request, as text. Empty when they
/// reported nothing.
fn script_report(exchange: &HttpExchange) -> String {
    let mut sections = Vec::new();
    if let Some(script) = &exchange.pre_script
        && !script.logs.is_empty()
    {
        sections.push(format!("Pre-request script\n{}\n", script.logs.join("\n")));
    }
    if let Some(script) = &exchange.script {
        if let Some(error) = &script.error {
            sections.push(format!("Response handler error\n{error}\n"));
        }
        if !script.tests.is_empty() {
            let tests = script.tests.iter().map(|test| {
                let result = if test.passed { "Passed" } else { "Failed" };
                match &test.message {
                    Some(message) => format!("{result}  {}: {message}\n", test.name),
                    None => format!("{result}  {}\n", test.name),
                }
            });
            sections.push(format!("Tests\n{}", tests.collect::<String>()));
        }
        if !script.logs.is_empty() {
            sections.push(format!("Log\n{}\n", script.logs.join("\n")));
        }
    }
    sections.join("\n")
}

fn suggested_file_name(exchange: &HttpExchange) -> String {
    let path = exchange
        .request
        .url
        .split(['?', '#'])
        .next()
        .unwrap_or_default();
    let last = path
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('/'))
        .and_then(|(_, path)| path.trim_end_matches('/').rsplit('/').next())
        .unwrap_or_default();
    let name: String = last
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || "-_.".contains(*character))
        .take(100)
        .collect();
    let name = name.trim_start_matches('.');
    let name = if name.is_empty() { "response" } else { name };
    if name.contains('.') {
        return name.to_owned();
    }
    let content_type = exchange
        .response
        .as_ref()
        .and_then(|response| response.content_type.as_deref())
        .unwrap_or_default();
    let subtype = content_type
        .split(';')
        .next()
        .and_then(|essence| essence.trim().split_once('/'))
        .map(|(_, subtype)| subtype)
        .unwrap_or_default();
    let extension = match body_format::kind_of_content_type(content_type) {
        Some(BodyKind::Json) => "json",
        Some(BodyKind::Html) => "html",
        Some(BodyKind::Xml) if subtype.starts_with("svg") => "svg",
        Some(BodyKind::Xml) => "xml",
        _ if ["png", "gif", "webp", "bmp", "csv", "pdf", "zip"].contains(&subtype) => subtype,
        _ if subtype == "jpeg" => "jpg",
        _ if content_type.starts_with("text/") => "txt",
        _ => "bin",
    };
    format!("{name}.{extension}")
}

impl EventEmitter<PanelEvent> for HttpClientPanel {}

impl Focusable for HttpClientPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for HttpClientPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = self
            .render_running(cx)
            .or_else(|| {
                let exchange = self.exchange(cx)?;
                Some(self.render_exchange(&exchange, cx))
            })
            .unwrap_or_else(|| render_message("No response selected", "").into_any_element());
        v_flex()
            .key_context("HttpClientPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .on_action(cx.listener(Self::find))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::toggle_raw))
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.select_by(1, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.select_by(-1, cx)))
            .child(self.render_header(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.render_history(cx))
                    .child(div().flex_1().min_w_0().h_full().child(content)),
            )
    }
}

impl Panel for HttpClientPanel {
    fn persistent_name() -> &'static str {
        "HttpClientPanel"
    }

    fn panel_key() -> &'static str {
        "http_client_panel"
    }

    fn tool_window() -> workspace::dock::ToolWindow {
        workspace::dock::ToolWindow::new("HTTP Client", IconName::Send, 9.).on_use()
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Bottom
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position == DockPosition::Bottom
    }

    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(DEFAULT_HEIGHT)
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if active && !self.is_loaded {
            self.is_loaded = true;
            self.client
                .update(cx, |client, cx| client.reload_history(cx));
        }
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::Send)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("HTTP Client")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        18
    }
}

#[cfg(test)]
impl HttpClientPanel {
    pub fn shown_for_test(&self, cx: &App) -> String {
        match &self.content {
            Content::None => String::new(),
            Content::Text { editor, .. } => editor.read(cx).text(cx),
            Content::Image(_) => "<image>".to_owned(),
            Content::Message(message) => message.to_string(),
        }
    }

    pub fn notices_for_test(&self, cx: &App) -> Vec<SharedString> {
        self.exchange(cx)
            .map(|exchange| notices(&exchange, self.tab, &self.content))
            .unwrap_or_default()
    }

    pub fn is_searching_for_test(&self, cx: &App) -> bool {
        self.search_bar
            .as_ref()
            .is_some_and(|search_bar| !search_bar.read(cx).is_dismissed())
    }

    pub fn show_headers_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(Tab::Headers, window, cx);
    }

    pub fn show_tests_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(Tab::Tests, window, cx);
    }

    pub fn tests_label_for_test(&self, cx: &App) -> Option<String> {
        tests_label(&*self.exchange(cx)?)
    }

    pub fn show_request_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(Tab::Request, window, cx);
    }
}
