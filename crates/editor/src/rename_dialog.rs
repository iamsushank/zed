use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    Render, Subscription, WeakEntity, Window, div, prelude::*, px, rems,
};
use lsp::LanguageServerId;
use project::Project;
use ui::{Button, ButtonStyle, Divider, Icon, IconName, IconSize, Label, LabelSize, prelude::*};
use workspace::{ModalView, Workspace};

use crate::{Editor, EditorEvent, RenameState};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameEditPreview {
    pub start_line: u32,
    pub start_col: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub new_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameFilePreview {
    pub path: String,
    pub edits: Vec<RenameEditPreview>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenameResourceOpPreview {
    Create(String),
    Rename { old_path: String, new_path: String },
    Delete(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenamePreviewSummary {
    pub files: Vec<RenameFilePreview>,
    pub resource_ops: Vec<RenameResourceOpPreview>,
}

impl RenamePreviewSummary {
    pub fn total_edits(&self) -> usize {
        self.files.iter().map(|file| file.edits.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.resource_ops.is_empty()
    }

    pub fn from_workspace_edit(edit: &lsp::WorkspaceEdit) -> Self {
        let mut by_path: BTreeMap<String, Vec<RenameEditPreview>> = BTreeMap::new();
        let mut resource_ops = Vec::new();

        let format_uri = |uri: &lsp::Uri| -> String {
            uri.to_file_path()
                .ok()
                .map(|path: PathBuf| path.display().to_string())
                .unwrap_or_else(|| uri.as_str().to_string())
        };

        let push_edit = |by_path: &mut BTreeMap<String, Vec<RenameEditPreview>>,
                         path: String,
                         edit: &lsp::TextEdit| {
            by_path.entry(path).or_default().push(RenameEditPreview {
                start_line: edit.range.start.line,
                start_col: edit.range.start.character,
                end_line: edit.range.end.line,
                end_col: edit.range.end.character,
                new_text: edit.new_text.clone(),
            });
        };

        let push_lsp_edit = |by_path: &mut BTreeMap<String, Vec<RenameEditPreview>>,
                             path: String,
                             edit: &lsp::Edit| {
            match edit {
                lsp::Edit::Plain(edit) => push_edit(by_path, path, edit),
                lsp::Edit::Annotated(annotated) => push_edit(by_path, path, &annotated.text_edit),
                lsp::Edit::Snippet(snippet) => {
                    by_path.entry(path).or_default().push(RenameEditPreview {
                        start_line: snippet.range.start.line,
                        start_col: snippet.range.start.character,
                        end_line: snippet.range.end.line,
                        end_col: snippet.range.end.character,
                        new_text: snippet.snippet.value.clone(),
                    });
                }
            }
        };

        if let Some(document_changes) = &edit.document_changes {
            match document_changes {
                lsp::DocumentChanges::Edits(text_document_edits) => {
                    for doc_edit in text_document_edits {
                        let path = format_uri(&doc_edit.text_document.uri);
                        for edit in &doc_edit.edits {
                            push_lsp_edit(&mut by_path, path.clone(), edit);
                        }
                    }
                }
                lsp::DocumentChanges::Operations(ops) => {
                    for op in ops {
                        match op {
                            lsp::DocumentChangeOperation::Edit(doc_edit) => {
                                let path = format_uri(&doc_edit.text_document.uri);
                                for edit in &doc_edit.edits {
                                    push_lsp_edit(&mut by_path, path.clone(), edit);
                                }
                            }
                            lsp::DocumentChangeOperation::Op(lsp::ResourceOp::Create(create)) => {
                                resource_ops
                                    .push(RenameResourceOpPreview::Create(format_uri(&create.uri)));
                            }
                            lsp::DocumentChangeOperation::Op(lsp::ResourceOp::Rename(rename)) => {
                                resource_ops.push(RenameResourceOpPreview::Rename {
                                    old_path: format_uri(&rename.old_uri),
                                    new_path: format_uri(&rename.new_uri),
                                });
                            }
                            lsp::DocumentChangeOperation::Op(lsp::ResourceOp::Delete(delete)) => {
                                resource_ops
                                    .push(RenameResourceOpPreview::Delete(format_uri(&delete.uri)));
                            }
                        }
                    }
                }
            }
        } else if let Some(changes) = &edit.changes {
            for (uri, edits) in changes {
                let path = format_uri(uri);
                for edit in edits {
                    push_edit(&mut by_path, path.clone(), edit);
                }
            }
        }

        let files = by_path
            .into_iter()
            .map(|(path, edits)| RenameFilePreview { path, edits })
            .collect();

        Self {
            files,
            resource_ops,
        }
    }
}

enum PreviewState {
    Idle,
    Loading,
    Ready {
        summary: RenamePreviewSummary,
        edit: Option<(lsp::WorkspaceEdit, LanguageServerId)>,
        requested_name: String,
    },
    Error(String),
}

pub struct RenameDialogModal {
    old_name: Arc<str>,
    name_editor: Entity<Editor>,
    buffer: Entity<language::Buffer>,
    position: text::Anchor,
    language_server_id: Option<LanguageServerId>,
    editor: WeakEntity<Editor>,
    project: WeakEntity<Project>,
    workspace: WeakEntity<Workspace>,
    preview_state: PreviewState,
    _editor_subscription: Subscription,
}

impl RenameDialogModal {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        old_name: Arc<str>,
        initial_name: String,
        buffer: Entity<language::Buffer>,
        position: text::Anchor,
        language_server_id: Option<LanguageServerId>,
        editor: WeakEntity<Editor>,
        project: WeakEntity<Project>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name_editor = cx.new(|cx| {
            let mut input = Editor::single_line(window, cx);
            input.set_text(initial_name, window, cx);
            input.select_all(&crate::actions::SelectAll, window, cx);
            input
        });
        let editor_subscription = cx.subscribe(&name_editor, |this, _, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                if !matches!(this.preview_state, PreviewState::Idle) {
                    this.preview_state = PreviewState::Idle;
                }
                cx.notify();
            }
        });
        Self {
            old_name,
            name_editor,
            buffer,
            position,
            language_server_id,
            editor,
            project,
            workspace,
            preview_state: PreviewState::Idle,
            _editor_subscription: editor_subscription,
        }
    }

    fn current_name(&self, cx: &App) -> String {
        self.name_editor.read(cx).text(cx).trim().to_string()
    }

    fn can_submit(&self, cx: &App) -> bool {
        let name = self.current_name(cx);
        !name.is_empty() && name != self.old_name.as_ref()
    }

    fn cancel(&mut self, _: &menu::Cancel, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.refactor(window, cx);
    }

    fn request_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_submit(cx) {
            return;
        }
        let new_name = self.current_name(cx);
        let buffer = self.buffer.clone();
        let position = self.position;
        let language_server_id = self.language_server_id;
        let Ok(preview_task) = self.project.update(cx, |project, cx| {
            project.preview_rename(buffer, position, new_name.clone(), language_server_id, cx)
        }) else {
            return;
        };

        self.preview_state = PreviewState::Loading;
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let result = preview_task.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(Some((edit, server_id))) => {
                        let summary = RenamePreviewSummary::from_workspace_edit(&edit);
                        this.preview_state = PreviewState::Ready {
                            summary,
                            edit: Some((edit, server_id)),
                            requested_name: new_name,
                        };
                    }
                    Ok(None) => {
                        this.preview_state = PreviewState::Ready {
                            summary: RenamePreviewSummary::default(),
                            edit: None,
                            requested_name: new_name,
                        };
                    }
                    Err(err) => {
                        this.preview_state = PreviewState::Error(format!("{err:#}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn refactor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_submit(cx) {
            return;
        }
        let new_name = self.current_name(cx);
        let old_name = self.old_name.clone();
        let editor = self.editor.clone();
        let workspace = self.workspace.clone();

        if let PreviewState::Ready {
            edit: Some((workspace_edit, server_id)),
            requested_name,
            ..
        } = &self.preview_state
            && requested_name == &new_name
        {
            let workspace_edit = workspace_edit.clone();
            let server_id = *server_id;
            let Ok(apply_task) = self.project.update(cx, |project, cx| {
                project.apply_workspace_edit(workspace_edit, server_id, true, cx)
            }) else {
                return;
            };
            cx.emit(DismissEvent);
            cx.spawn_in(window, async move |_, cx| {
                let transaction = apply_task.await?;
                Editor::open_project_transaction(
                    &editor,
                    workspace,
                    transaction,
                    format!("Rename: {old_name} → {new_name}"),
                    cx,
                )
                .await
            })
            .detach_and_log_err(cx);
            return;
        }

        let buffer = self.buffer.clone();
        let position = self.position;
        let language_server_id = self.language_server_id;
        let Ok(rename_task) = self.project.update(cx, |project, cx| {
            project.perform_rename(buffer, position, new_name.clone(), language_server_id, cx)
        }) else {
            return;
        };
        cx.emit(DismissEvent);
        cx.spawn_in(window, async move |_, cx| {
            let transaction = rename_task.await?;
            Editor::open_project_transaction(
                &editor,
                workspace,
                transaction,
                format!("Rename: {old_name} → {new_name}"),
                cx,
            )
            .await
        })
        .detach_and_log_err(cx);
    }

    fn render_preview(&self, cx: &App) -> Option<gpui::AnyElement> {
        let colors = cx.theme().colors();
        match &self.preview_state {
            PreviewState::Idle => None,
            PreviewState::Loading => Some(
                div()
                    .px_3()
                    .py_2()
                    .text_ui(cx)
                    .text_color(colors.text_muted)
                    .child("Computing rename preview…")
                    .into_any_element(),
            ),
            PreviewState::Error(message) => Some(
                div()
                    .px_3()
                    .py_2()
                    .text_ui(cx)
                    .text_color(cx.theme().status().error)
                    .child(format!("Preview failed: {message}"))
                    .into_any_element(),
            ),
            PreviewState::Ready { summary, .. } => {
                if summary.is_empty() {
                    return Some(
                        div()
                            .px_3()
                            .py_2()
                            .text_ui(cx)
                            .text_color(colors.text_muted)
                            .child("No changes returned by the language server.")
                            .into_any_element(),
                    );
                }

                let file_count = summary.files.len();
                let edit_count = summary.total_edits();
                let header = format!(
                    "{edit_count} edit{} in {file_count} file{}",
                    if edit_count == 1 { "" } else { "s" },
                    if file_count == 1 { "" } else { "s" }
                );

                Some(
                    v_flex()
                        .id("rename-preview-list")
                        .max_h(px(220.))
                        .overflow_y_scroll()
                        .border_t_1()
                        .border_color(colors.border_variant)
                        .px_3()
                        .py_2()
                        .gap_1()
                        .child(
                            Label::new(header)
                                .size(LabelSize::Small)
                                .weight(FontWeight::SEMIBOLD)
                                .color(Color::Muted),
                        )
                        .children(summary.files.iter().map(|file| {
                            let file_name = std::path::Path::new(&file.path)
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or(&file.path)
                                .to_string();
                            v_flex()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .child(
                                            Label::new(file_name)
                                                .size(LabelSize::Small)
                                                .weight(FontWeight::MEDIUM),
                                        )
                                        .child(
                                            Label::new(format!(
                                                "{} change{}",
                                                file.edits.len(),
                                                if file.edits.len() == 1 { "" } else { "s" }
                                            ))
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted),
                                        ),
                                )
                                .children(file.edits.iter().take(12).map(|edit| {
                                    div()
                                        .pl_3()
                                        .text_size(rems(0.75))
                                        .text_color(colors.text_muted)
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .child(format!(
                                            "L{}:{} → {}",
                                            edit.start_line + 1,
                                            edit.start_col + 1,
                                            edit.new_text.replace('\n', "↵")
                                        ))
                                }))
                        }))
                        .children(summary.resource_ops.iter().map(|op| {
                            let text = match op {
                                RenameResourceOpPreview::Create(path) => {
                                    format!("Create {path}")
                                }
                                RenameResourceOpPreview::Rename { old_path, new_path } => {
                                    format!("Rename {old_path} → {new_path}")
                                }
                                RenameResourceOpPreview::Delete(path) => {
                                    format!("Delete {path}")
                                }
                            };
                            div()
                                .text_size(rems(0.75))
                                .text_color(colors.text_muted)
                                .child(text)
                        }))
                        .into_any_element(),
                )
            }
        }
    }
}

impl EventEmitter<DismissEvent> for RenameDialogModal {}
impl ModalView for RenameDialogModal {}

impl Focusable for RenameDialogModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name_editor.focus_handle(cx)
    }
}

impl Render for RenameDialogModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let can_submit = self.can_submit(cx);
        let is_loading = matches!(self.preview_state, PreviewState::Loading);

        v_flex()
            .key_context("RenameDialogModal")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .elevation_2(cx)
            .w(rems(32.))
            .overflow_hidden()
            .child(
                h_flex()
                    .h(px(32.))
                    .px_3()
                    .gap_2()
                    .border_b_1()
                    .border_color(colors.border_variant)
                    .child(
                        Icon::new(IconName::Pencil)
                            .size(IconSize::Small)
                            .color(Color::Accent),
                    )
                    .child(
                        Label::new(format!("Rename '{}'", self.old_name))
                            .size(LabelSize::Small)
                            .weight(FontWeight::SEMIBOLD),
                    ),
            )
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .child(
                        Label::new("New name:")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        div()
                            .w_full()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(colors.border_focused)
                            .bg(colors.editor_background)
                            .child(self.name_editor.clone()),
                    ),
            )
            .children(self.render_preview(cx))
            .child(Divider::horizontal())
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("rename-cancel", "Cancel")
                            .style(ButtonStyle::Subtle)
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(DismissEvent);
                            })),
                    )
                    .child(
                        Button::new("rename-preview", "Preview")
                            .style(ButtonStyle::Outlined)
                            .disabled(!can_submit || is_loading)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.request_preview(window, cx);
                            })),
                    )
                    .child(
                        Button::new("rename-refactor", "Refactor")
                            .style(ButtonStyle::Filled)
                            .disabled(!can_submit || is_loading)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.refactor(window, cx);
                            })),
                    ),
            )
    }
}

pub(crate) fn open_rename_dialog_from_inline(
    editor: &mut Editor,
    rename: RenameState,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let initial_name = rename.editor.read(cx).text(cx);
    let Some((buffer, start)) = editor
        .buffer
        .read(cx)
        .text_anchor_for_position(rename.range.start, cx)
    else {
        return;
    };
    let Some(project) = editor.project() else {
        return;
    };
    let Some(workspace) = editor.workspace() else {
        return;
    };
    let weak_editor = cx.weak_entity();
    let weak_project = project.downgrade();
    let weak_workspace = workspace.downgrade();
    let old_name = rename.old_name;
    let language_server_id = rename.language_server_id;

    workspace.update(cx, |workspace, cx| {
        workspace.toggle_modal(window, cx, |window, cx| {
            RenameDialogModal::new(
                old_name,
                initial_name,
                buffer,
                start,
                language_server_id,
                weak_editor,
                weak_project,
                weak_workspace,
                window,
                cx,
            )
        });
    });
}

pub(crate) fn inline_rename_hint_text() -> &'static str {
    if cfg!(target_os = "macos") {
        "Press ⇧F6 again to open the Rename dialog"
    } else {
        "Press Shift+F6 again to open the Rename dialog"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rename_preview_summary_from_changes() {
        let uri_a = lsp::Uri::from_file_path("/tmp/a.rs").unwrap();
        let uri_b = lsp::Uri::from_file_path("/tmp/b.rs").unwrap();
        let edit = lsp::WorkspaceEdit::new(std::collections::HashMap::from_iter([
            (
                uri_a,
                vec![lsp::TextEdit {
                    range: lsp::Range::new(lsp::Position::new(1, 4), lsp::Position::new(1, 7)),
                    new_text: "bar".to_string(),
                }],
            ),
            (
                uri_b,
                vec![
                    lsp::TextEdit {
                        range: lsp::Range::new(lsp::Position::new(0, 0), lsp::Position::new(0, 3)),
                        new_text: "bar".to_string(),
                    },
                    lsp::TextEdit {
                        range: lsp::Range::new(lsp::Position::new(4, 2), lsp::Position::new(4, 5)),
                        new_text: "bar".to_string(),
                    },
                ],
            ),
        ]));

        let summary = RenamePreviewSummary::from_workspace_edit(&edit);
        assert_eq!(summary.files.len(), 2);
        assert_eq!(summary.total_edits(), 3);
        assert!(summary.resource_ops.is_empty());
        assert_eq!(summary.files[0].path, "/tmp/a.rs");
        assert_eq!(summary.files[0].edits.len(), 1);
        assert_eq!(summary.files[1].path, "/tmp/b.rs");
        assert_eq!(summary.files[1].edits.len(), 2);
    }

    #[test]
    fn test_rename_preview_summary_from_document_changes() {
        let old_uri = lsp::Uri::from_file_path("/tmp/old.rs").unwrap();
        let new_uri = lsp::Uri::from_file_path("/tmp/new.rs").unwrap();
        let edit = lsp::WorkspaceEdit {
            document_changes: Some(lsp::DocumentChanges::Operations(vec![
                lsp::DocumentChangeOperation::Edit(lsp::TextDocumentEdit {
                    text_document: lsp::OptionalVersionedTextDocumentIdentifier {
                        uri: old_uri.clone(),
                        version: None,
                    },
                    edits: vec![lsp::Edit::Plain(lsp::TextEdit {
                        range: lsp::Range::new(lsp::Position::new(2, 0), lsp::Position::new(2, 5)),
                        new_text: "renamed".to_string(),
                    })],
                }),
                lsp::DocumentChangeOperation::Op(lsp::ResourceOp::Rename(lsp::RenameFile {
                    old_uri,
                    new_uri,
                    options: None,
                    annotation_id: None,
                })),
            ])),
            ..Default::default()
        };

        let summary = RenamePreviewSummary::from_workspace_edit(&edit);
        assert_eq!(summary.files.len(), 1);
        assert_eq!(summary.total_edits(), 1);
        assert_eq!(summary.resource_ops.len(), 1);
        assert_eq!(
            summary.resource_ops[0],
            RenameResourceOpPreview::Rename {
                old_path: "/tmp/old.rs".to_string(),
                new_path: "/tmp/new.rs".to_string(),
            }
        );
    }
}
