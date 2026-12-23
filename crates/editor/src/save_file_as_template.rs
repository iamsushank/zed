//! Save File as Template…: turns the text of a file into a file template.

use ::live_templates::{FileTemplate, FileTemplateKind, FileTemplateStore, TemplateScheme};
use gpui::{DismissEvent, FontWeight};
use settings::Settings as _;
use theme_settings::ThemeSettings;
use workspace::ModalView;

use super::*;

/// The name and extension a file suggests for its template. A leading dot belongs to the name of a
/// dotfile, not to an extension.
fn template_identity(file_name: &str) -> (&str, &str) {
    match file_name.rsplit_once('.') {
        Some((name, extension)) if !name.is_empty() => (name, extension),
        _ => (file_name, ""),
    }
}

impl Editor {
    /// The name of the file a template can be made of: the one file of the project being edited.
    pub(crate) fn file_template_source(&self, cx: &App) -> Option<String> {
        if !self.mode.is_full() {
            return None;
        }
        let buffer = self.buffer.read(cx).as_singleton()?;
        let file = project::File::from_dyn(buffer.read(cx).file())?;
        Some(language::File::file_name(file, cx).to_string())
    }

    pub fn save_file_as_template(
        &mut self,
        _: &SaveFileAsTemplate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file_name) = self.file_template_source(cx) else {
            cx.propagate();
            return;
        };
        let Some(workspace) = self.workspace() else {
            return;
        };
        let (name, extension) = template_identity(&file_name);
        let (name, extension) = (name.to_string(), extension.to_string());
        // What is in the buffer, saved or not.
        let body = self.text(cx);
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    SaveFileAsTemplateModal::new(name, extension, body, window, cx)
                });
            });
        });
    }
}

pub struct SaveFileAsTemplateModal {
    name: Entity<Editor>,
    extension: Entity<Editor>,
    body: Entity<Editor>,
    error: Option<SharedString>,
    is_saving: bool,
    _name_edited: Subscription,
}

impl SaveFileAsTemplateModal {
    fn new(
        name: String,
        extension: String,
        body: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_text(name, window, cx);
            editor.select_all(&SelectAll, window, cx);
            editor
        });
        let extension = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("none", window, cx);
            editor.set_text(extension, window, cx);
            editor
        });
        let font_family = ThemeSettings::get_global(cx).buffer_font.family.clone();
        let body = cx.new(|cx| {
            let mut editor = Editor::auto_height(10, 20, window, cx);
            editor.set_text_style_refinement(TextStyleRefinement {
                font_family: Some(font_family),
                ..Default::default()
            });
            editor.set_text(body, window, cx);
            editor
        });
        let name_edited = cx.subscribe(&name, |this: &mut Self, _, event, cx| {
            if matches!(event, EditorEvent::BufferEdited) && this.error.take().is_some() {
                cx.notify();
            }
        });
        Self {
            name,
            extension,
            body,
            error: None,
            is_saving: false,
            _name_edited: name_edited,
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, _: &mut Window, cx: &mut Context<Self>) {
        self.save(cx);
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.is_saving {
            return;
        }
        let name = self.name.read(cx).text(cx).trim().to_string();
        if name.is_empty() {
            self.error = Some("Enter a name".into());
            cx.notify();
            return;
        }
        let Some(store) = FileTemplateStore::try_global(cx) else {
            self.error = Some("File templates are not available".into());
            cx.notify();
            return;
        };
        let extension = self.extension.read(cx).text(cx);
        let template = FileTemplate {
            id: FileTemplateStore::new_template_id(),
            name,
            extension: extension.trim().trim_start_matches('.').to_string(),
            enabled: true,
            kinds: vec![FileTemplateKind {
                id: "default".to_string(),
                label: "Default".to_string(),
                body: self.body.read(cx).text(cx),
                ..FileTemplateKind::default()
            }],
            ..FileTemplate::default()
        };
        self.is_saving = true;
        let save = store.update(cx, |store, cx| {
            store.save_template(None, Some(TemplateScheme::Default), template, cx)
        });
        cx.spawn(async move |this, cx| {
            let result = save.await;
            this.update(cx, |this, cx| {
                this.is_saving = false;
                match result {
                    Ok(()) => cx.emit(DismissEvent),
                    Err(error) => {
                        this.error = Some(format!("{error:#}").into());
                        cx.notify();
                    }
                }
            })
        })
        .detach_and_log_err(cx);
    }

    /// Moves to the next field, or with `is_forward` false to the previous one.
    fn focus_field(&mut self, is_forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let fields = [&self.name, &self.extension, &self.body];
        let current = fields
            .iter()
            .position(|field| field.focus_handle(cx).is_focused(window))
            .unwrap_or_default();
        let step = if is_forward { 1 } else { fields.len() - 1 };
        if let Some(field) = fields.get((current + step) % fields.len()) {
            window.focus(&field.focus_handle(cx), cx);
        }
    }

    fn field(label: &'static str, editor: &Entity<Editor>, cx: &App) -> Div {
        let colors = cx.theme().colors();
        v_flex()
            .gap_0p5()
            .child(Label::new(label).size(LabelSize::Small).color(Color::Muted))
            .child(
                div()
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.editor_background)
                    .child(editor.clone()),
            )
    }
}

impl EventEmitter<DismissEvent> for SaveFileAsTemplateModal {}
impl ModalView for SaveFileAsTemplateModal {}

impl Focusable for SaveFileAsTemplateModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl Render for SaveFileAsTemplateModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = Self::field("Template body", &self.body, cx).capture_action(cx.listener(
            // Enter starts a new line in the body rather than saving.
            |this, _: &menu::Confirm, window, cx| {
                cx.stop_propagation();
                this.body
                    .update(cx, |body, cx| body.newline(&Newline, window, cx));
            },
        ));
        v_flex()
            .key_context("SaveFileAsTemplateModal")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .capture_action(cx.listener(|this, _: &Tab, window, cx| {
                cx.stop_propagation();
                this.focus_field(true, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &Backtab, window, cx| {
                cx.stop_propagation();
                this.focus_field(false, window, cx);
            }))
            .elevation_2(cx)
            .w(rems(30.))
            .p_3()
            .gap_2()
            .child(Label::new("Save File as Template…").weight(FontWeight::SEMIBOLD))
            .child(
                h_flex()
                    .gap_2()
                    .child(Self::field("Name", &self.name, cx).flex_1())
                    .child(Self::field("Extension", &self.extension, cx).w(rems(8.))),
            )
            .child(body)
            .children(
                self.error
                    .clone()
                    .map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel-file-template", "Cancel")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("save-file-template", "Save")
                            .style(ButtonStyle::Filled)
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use fs::FakeFs;
    use gpui::{TestAppContext, VisualTestContext};
    use project::Project;
    use serde_json::json;
    use util::{path, rel_path::rel_path};
    use workspace::MultiWorkspace;

    use super::*;
    use crate::editor_tests::init_test;

    async fn set_up(
        file_name: &str,
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, Entity<Editor>, VisualTestContext) {
        init_test(cx, |_| {});
        let fs = FakeFs::new(cx.executor());
        cx.update(|cx| ::live_templates::init(fs.clone(), cx));
        fs.insert_tree(path!("/root"), json!({ file_name: "saved\n" }))
            .await;
        let project = Project::test(fs, [path!("/root").as_ref()], cx).await;
        let window =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let mut visual_context = VisualTestContext::from_window(*window, cx);
        let worktree_id = project.read_with(&visual_context, |project, cx| {
            project.worktrees(cx).next().unwrap().read(cx).id()
        });
        let editor = workspace
            .update_in(&mut visual_context, |workspace, window, cx| {
                workspace.open_path((worktree_id, rel_path(file_name)), None, true, window, cx)
            })
            .await
            .unwrap()
            .downcast::<Editor>()
            .unwrap();
        visual_context.run_until_parked();
        (workspace, editor, visual_context)
    }

    #[test]
    fn test_template_identity() {
        assert_eq!(template_identity("main.test.rs"), ("main.test", "rs"));
        assert_eq!(template_identity("Makefile"), ("Makefile", ""));
        assert_eq!(template_identity(".gitignore"), (".gitignore", ""));
    }

    #[gpui::test]
    async fn test_saving_the_buffer_as_a_template(cx: &mut TestAppContext) {
        let (workspace, editor, mut cx) = set_up("widget.tsx", cx).await;
        let cx = &mut cx;
        editor.update_in(cx, |editor, window, cx| {
            editor.set_text("unsaved $NAME$\n", window, cx)
        });
        let store = cx.update(|_, cx| FileTemplateStore::try_global(cx).unwrap());
        store
            .update(cx, |store, cx| {
                store.set_scheme("/root".to_string(), TemplateScheme::Project, cx)
            })
            .await
            .unwrap();

        cx.dispatch_action(SaveFileAsTemplate);
        cx.run_until_parked();
        let modal = workspace
            .read_with(cx, |workspace, cx| {
                workspace.active_modal::<SaveFileAsTemplateModal>(cx)
            })
            .unwrap();
        modal.read_with(cx, |modal, cx| {
            assert_eq!(modal.name.read(cx).text(cx), "widget");
            assert_eq!(modal.extension.read(cx).text(cx), "tsx");
        });

        modal.update_in(cx, |modal, window, cx| {
            modal
                .name
                .update(cx, |name, cx| name.set_text("  ", window, cx));
        });
        cx.dispatch_action(menu::Confirm);
        modal.read_with(cx, |modal, _| {
            assert_eq!(modal.error.as_deref(), Some("Enter a name"));
        });

        modal.update_in(cx, |modal, window, cx| {
            modal
                .name
                .update(cx, |name, cx| name.set_text("Widget", window, cx));
            modal
                .extension
                .update(cx, |extension, cx| extension.set_text(".jsx", window, cx));
        });
        cx.dispatch_action(menu::Confirm);
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, cx| {
            assert!(
                workspace
                    .active_modal::<SaveFileAsTemplateModal>(cx)
                    .is_none()
            );
        });
        store.read_with(cx, |store, _| {
            // In the Default scheme, though the project uses its own.
            let template = store
                .templates(None)
                .into_iter()
                .find(|template| template.name == "Widget")
                .unwrap();
            assert_eq!(template.extension, "jsx");
            assert_eq!(template.kinds[0].body, "unsaved $NAME$\n");
        });
    }

    #[gpui::test]
    async fn test_only_files_can_be_saved_as_templates(cx: &mut TestAppContext) {
        let (_workspace, editor, mut cx) = set_up("a.txt", cx).await;
        let cx = &mut cx;
        cx.update(|window, cx| {
            assert!(window.is_action_available(&SaveFileAsTemplate, cx));
        });
        editor.read_with(cx, |editor, cx| {
            assert_eq!(editor.file_template_source(cx).as_deref(), Some("a.txt"));
        });

        let untitled = cx.new_window_entity(|window, cx| Editor::single_line(window, cx));
        untitled.read_with(cx, |editor, cx| {
            assert_eq!(editor.file_template_source(cx), None);
        });
    }
}
