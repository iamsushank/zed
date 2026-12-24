//! The buttons above a request file: run all, stop, and the environment to run with.

use crate::{
    AddPrivateEnvironment, AddPublicEnvironment, CopyAsCurl, ReloadEnvironments, RequestFile,
    RunAllRequests, client::Target,
};
use editor::Editor;
use gpui::{Action, Entity, EventEmitter, Focusable as _, Subscription, WeakEntity};
use ui::{
    ContextMenu, Icon, IconButton, IconName, IconPosition, IconSize, Label, LabelSize, PopoverMenu,
    Tooltip, prelude::*,
};
use workspace::{ItemHandle, ToolbarItemEvent, ToolbarItemLocation, ToolbarItemView};

const MAX_NAMED_VARIABLES: usize = 3;

#[derive(Default)]
pub struct HttpClientToolbar {
    editor: Option<WeakEntity<Editor>>,
    file: Option<Entity<RequestFile>>,
    editor_subscription: Option<Subscription>,
    file_subscription: Option<Subscription>,
}

impl HttpClientToolbar {
    pub fn new() -> Self {
        Self::default()
    }

    fn update_file(&mut self, cx: &mut Context<Self>) -> ToolbarItemLocation {
        let file = self
            .editor
            .as_ref()
            .and_then(|editor| RequestFile::of(&editor.upgrade()?, cx));
        if file != self.file {
            self.file_subscription = file
                .as_ref()
                .map(|file| cx.observe(file, |_, _, cx| cx.notify()));
            self.file = file;
            cx.notify();
        }
        if self.file.is_some() {
            ToolbarItemLocation::Secondary
        } else {
            ToolbarItemLocation::Hidden
        }
    }

    fn dispatch(&self, action: &dyn Action, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_ref().and_then(|editor| editor.upgrade()) {
            let focus_handle = editor.focus_handle(cx);
            window.focus(&focus_handle, cx);
            focus_handle.dispatch_action(action, window, cx);
        }
    }

    fn render_environments(
        &self,
        file: &Entity<RequestFile>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = file.update(cx, |file, cx| file.environment(cx));
        let label = selected
            .clone()
            .unwrap_or_else(|| "No Environment".to_owned());
        let file = file.downgrade();
        let editor = self.editor.clone();
        PopoverMenu::new("http-client-environment")
            .trigger_with_tooltip(
                Button::new("http-client-environment-trigger", label)
                    .label_size(LabelSize::Small)
                    .end_icon(Icon::new(IconName::ChevronDown).size(IconSize::XSmall)),
                Tooltip::text("The environment whose variables the requests use"),
            )
            .menu(move |window, cx| {
                let file = file.upgrade()?;
                let environments = file.read(cx).environments().to_vec();
                let selected = file.update(cx, |file, cx| file.environment(cx));
                let focus_handle = editor.as_ref()?.upgrade()?.focus_handle(cx);
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    let mut menu = menu.context(focus_handle);
                    let choices = std::iter::once(None).chain(environments.into_iter().map(Some));
                    for environment in choices {
                        let label = environment
                            .clone()
                            .unwrap_or_else(|| "No Environment".to_owned());
                        let is_selected = environment == selected;
                        let file = file.downgrade();
                        menu = menu.toggleable_entry(
                            label,
                            is_selected,
                            IconPosition::Start,
                            None,
                            move |_, cx| {
                                file.update(cx, |file, cx| {
                                    file.set_environment(environment.clone(), cx)
                                })
                                .ok();
                            },
                        );
                    }
                    menu.separator()
                        .action(
                            "Add Public Environment File",
                            AddPublicEnvironment.boxed_clone(),
                        )
                        .action(
                            "Add Private Environment File",
                            AddPrivateEnvironment.boxed_clone(),
                        )
                        .action("Reload Environments", ReloadEnvironments.boxed_clone())
                }))
            })
    }
}

impl EventEmitter<ToolbarItemEvent> for HttpClientToolbar {}

impl ToolbarItemView for HttpClientToolbar {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> ToolbarItemLocation {
        let editor = active_pane_item.and_then(|item| item.downcast::<Editor>());
        // The name or the language of the file can change while it is open.
        self.editor_subscription = editor.as_ref().map(|editor| {
            cx.observe(editor, |this, _, cx| {
                let was_shown = this.file.is_some();
                let location = this.update_file(cx);
                if this.file.is_some() != was_shown {
                    cx.emit(ToolbarItemEvent::ChangeLocation(location));
                }
            })
        });
        self.editor = editor.map(|editor| editor.downgrade());
        self.update_file(cx)
    }
}

impl Render for HttpClientToolbar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(file) = self.file.clone() else {
            return div().into_any_element();
        };
        let (is_running, unsupported, error, unresolved) = {
            let file = file.read(cx);
            let unresolved = file.unresolved();
            let mut names = unresolved
                .iter()
                .take(MAX_NAMED_VARIABLES)
                .map(|name| name.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            if unresolved.len() > MAX_NAMED_VARIABLES {
                names.push_str(&format!(
                    " and {} more",
                    unresolved.len() - MAX_NAMED_VARIABLES
                ));
            }
            (
                file.is_running(cx),
                file.client().read(cx).unsupported_reason(cx),
                file.error(),
                (!unresolved.is_empty()).then_some(names),
            )
        };
        let is_disabled = unsupported.is_some();
        let button = |id: &'static str, icon: IconName, tooltip: &'static str| {
            IconButton::new(id, icon)
                .icon_size(IconSize::Small)
                .aria_label(tooltip)
        };
        let client = file.read(cx).client().clone();
        let run_file = file.downgrade();
        h_flex()
            .w_full()
            .gap_1()
            .child(
                button(
                    "http-client-run-all",
                    IconName::PlayFilled,
                    "Run All Requests in File",
                )
                .disabled(is_disabled)
                .tooltip(move |_, cx| {
                    Tooltip::for_action(
                        unsupported.unwrap_or("Run All Requests in File"),
                        &RunAllRequests,
                        cx,
                    )
                })
                .on_click(move |_, _, cx| {
                    run_file
                        .update(cx, |file, cx| file.run(Target::All, cx))
                        .ok();
                }),
            )
            .child(
                button("http-client-stop", IconName::Stop, "Stop")
                    .disabled(!is_running)
                    .tooltip(Tooltip::text("Stop"))
                    .on_click(move |_, _, cx| client.update(cx, |client, cx| client.stop(cx))),
            )
            .child(
                Label::new("Run with:")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(self.render_environments(&file, cx))
            .child(
                button(
                    "http-client-copy-as-curl",
                    IconName::Copy,
                    "Convert to cURL and Copy",
                )
                .disabled(is_disabled)
                .tooltip(|_, cx| Tooltip::for_action("Convert to cURL and Copy", &CopyAsCurl, cx))
                .on_click(
                    cx.listener(|this, _, window, cx| this.dispatch(&CopyAsCurl, window, cx)),
                ),
            )
            .when_some(unresolved, |this, names| {
                this.child(
                    Label::new(format!("No value for: {names}"))
                        .size(LabelSize::Small)
                        .color(Color::Warning)
                        .truncate(),
                )
            })
            .when_some(error, |this, error| {
                this.child(
                    Label::new(error)
                        .size(LabelSize::Small)
                        .color(Color::Error)
                        .truncate(),
                )
            })
            .into_any_element()
    }
}
