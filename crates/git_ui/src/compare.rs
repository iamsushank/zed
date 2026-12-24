//! Comparing one file with the clipboard or with a branch, in the side-by-side diff view.

use crate::{shelf_ui::show_message, solo_diff_view::SoloDiffView};
use anyhow::{Context as _, Result};
use editor::actions::DiffClipboardWithSelectionData;
use git::repository::{Branch, RepoPath};
use gpui::{App, AppContext as _, Context, Entity, SharedString, Window};
use language::{Buffer, Capability};
use merge_editor::{DiffRequest, SideBySideDiffView};
use project::{ProjectPath, git_store::Repository};
use workspace::{Workspace, item::ItemBufferKind, notifications::NotifyTaskExt as _};

fn file_name(path: &str) -> SharedString {
    path.rsplit('/').next().unwrap_or(path).to_string().into()
}

/// Compares the clipboard with the selected text or, without a selection, with the whole file,
/// which stays editable.
pub(crate) fn compare_with_clipboard(
    workspace: &mut Workspace,
    action: &DiffClipboardWithSelectionData,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let source = action.editor.read_with(cx, |editor, cx| {
        let multibuffer = editor.buffer().read(cx);
        let snapshot = multibuffer.snapshot(cx);
        let selection = editor.selections.newest_anchor().range();
        let (buffer_snapshot, range) = snapshot.anchor_range_to_buffer_anchor_range(selection)?;
        let buffer = multibuffer.buffer(buffer_snapshot.remote_id())?;
        let selected = buffer_snapshot.text_for_range(range).collect::<String>();
        Some((buffer, selected, editor.read_only(cx)))
    });
    let Some((source_buffer, selected, is_read_only)) = source else {
        show_message(
            workspace,
            "Select text in a single file to compare it with the clipboard",
            cx,
        );
        return;
    };

    let buffer = source_buffer.read(cx);
    let name = match buffer.file() {
        Some(file) => file.file_name(cx).to_string(),
        None => "untitled".to_string(),
    };
    let request = if selected.is_empty() {
        DiffRequest {
            title: format!("Clipboard ↔ {name}").into(),
            repo_path: None,
            left_label: "From Clipboard".into(),
            right_label: name.into(),
            left_text: action.clipboard_text.clone(),
            // A buffer without a file cannot be saved from the diff.
            is_right_editable: buffer.file().is_some() && !buffer.read_only() && !is_read_only,
            right_buffer: source_buffer,
            left_path: None,
        }
    } else {
        let language = buffer.language().cloned();
        let language_registry = buffer.language_registry();
        let selection_buffer = cx.new(|cx| {
            let mut buffer = Buffer::local(selected, cx);
            if let Some(language_registry) = language_registry {
                buffer.set_language_registry(language_registry);
            }
            buffer.set_language(language, cx);
            buffer.set_capability(Capability::ReadOnly, cx);
            buffer
        });
        DiffRequest {
            title: format!("Clipboard ↔ {name} (selection)").into(),
            repo_path: None,
            left_label: "From Clipboard".into(),
            right_label: format!("Selection from {name}").into(),
            left_text: action.clipboard_text.clone(),
            right_buffer: selection_buffer,
            is_right_editable: false,
            left_path: None,
        }
    };
    SideBySideDiffView::open_chain(vec![request], 0, workspace, window, cx);
}

/// The file that the active tab shows, when that is a single file in a Git repository whose
/// revisions can be read.
pub(crate) fn file_to_compare(
    workspace: &Workspace,
    cx: &App,
) -> Option<(Entity<Repository>, RepoPath, ProjectPath)> {
    let project = workspace.project().read(cx);
    if !project.is_local() {
        return None;
    }
    let item = workspace.active_item(cx)?;
    let project_path = if let Some(diff) = item.downcast::<SideBySideDiffView>() {
        diff.read(cx).project_path(cx)?
    } else if item.buffer_kind(cx) == ItemBufferKind::Singleton
        || item.downcast::<SoloDiffView>().is_some()
    {
        item.project_path(cx)?
    } else {
        return None;
    };
    let (repository, repo_path) = project
        .git_store()
        .read(cx)
        .repository_and_path_for_project_path(&project_path, cx)?;
    Some((repository, repo_path, project_path))
}

/// Compares the file at the tip of `branch` with the file of the project.
pub(crate) fn compare_file_with_branch(
    workspace: &mut Workspace,
    repository: &Entity<Repository>,
    repo_path: RepoPath,
    project_path: ProjectPath,
    branch: &Branch,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let branch_name = branch.name().to_string();
    // The full name, since a tag may have the same short one.
    let branch_text = merge_editor::git_ops::load_revision_text(
        repository,
        branch.ref_name.to_string(),
        repo_path.clone(),
        cx,
    );
    let buffer = workspace
        .project()
        .update(cx, |project, cx| project.open_buffer(project_path, cx));
    let workspace_handle = cx.weak_entity();
    let opened = cx.spawn_in(window, async move |workspace, cx| -> Result<()> {
        let branch_text = branch_text
            .await
            .with_context(|| format!("Cannot read the file on {branch_name}"))?;
        let right_buffer = buffer.await?;
        workspace.update_in(cx, |workspace, window, cx| {
            let left_label = match &branch_text {
                Some(_) => branch_name.clone(),
                None => format!("{branch_name} (no such file)"),
            };
            let request = DiffRequest {
                title: format!("{branch_name} ↔ {}", file_name(repo_path.as_unix_str())).into(),
                left_label: left_label.into(),
                right_label: "Working Copy".into(),
                left_text: branch_text.unwrap_or_default(),
                is_right_editable: !right_buffer.read(cx).read_only(),
                right_buffer,
                repo_path: Some(repo_path),
                left_path: None,
            };
            SideBySideDiffView::open_chain(vec![request], 0, workspace, window, cx);
        })
    });
    opened.detach_and_notify_err(workspace_handle, window, cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{branch_diff::BranchDiff, project_diff::CompareWithBranch};
    use editor::{Editor, MultiBuffer, PathKey, actions::DiffClipboardWithSelection};
    use fs::{FakeCommitSnapshot, FakeFs};
    use gpui::{
        Action as _, ClipboardItem, Focusable as _, TestAppContext, VisualContext as _,
        VisualTestContext,
    };
    use language::Point;
    use project::Project;
    use serde_json::json;
    use settings::SettingsStore;
    use std::path::Path;
    use util::path;
    use workspace::{MultiWorkspace, OpenOptions};

    async fn open_project(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            crate::init(cx);
        });
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/project"),
            json!({
                ".git": {},
                "src": { "main.txt": "one\ntwo\nthree\n" },
                "new.txt": "new\n",
            }),
        )
        .await;
        fs.with_git_state(Path::new(path!("/project/.git")), true, |state| {
            state.branches.insert("topic".into());
            state.commit_history.push(FakeCommitSnapshot {
                sha: "refs/heads/topic".into(),
                head_contents: [(
                    RepoPath::new("src/main.txt").unwrap(),
                    b"one\nTWO\nthree\n".to_vec(),
                )]
                .into_iter()
                .collect(),
                index_contents: Default::default(),
            });
        })
        .unwrap();
        let project = Project::test(fs, [Path::new(path!("/project"))], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        cx.run_until_parked();
        (workspace, cx)
    }

    async fn open_file(
        workspace: &Entity<Workspace>,
        path: &str,
        cx: &mut VisualTestContext,
    ) -> Entity<Editor> {
        workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_abs_path(path.into(), OpenOptions::default(), window, cx)
            })
            .await
            .unwrap()
            .downcast::<Editor>()
            .unwrap()
    }

    fn active_request(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> DiffRequest {
        workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item_as::<SideBySideDiffView>(cx)
                .expect("the side-by-side diff should be the active tab")
                .read(cx)
                .current_request()
                .clone()
        })
    }

    fn choose_first_branch(cx: &mut VisualTestContext) {
        cx.update(|window, cx| window.dispatch_action(CompareWithBranch.boxed_clone(), cx));
        cx.run_until_parked();
        cx.dispatch_action(menu::Confirm);
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn test_clipboard_is_compared_with_the_whole_file(cx: &mut TestAppContext) {
        let (workspace, cx) = open_project(cx).await;
        let editor = open_file(&workspace, path!("/project/src/main.txt"), cx).await;
        cx.write_to_clipboard(ClipboardItem::new_string("copied".into()));
        cx.focus(&editor);
        cx.dispatch_action(DiffClipboardWithSelection);
        cx.run_until_parked();

        let request = active_request(&workspace, cx);
        assert_eq!(request.title, "Clipboard ↔ main.txt");
        assert_eq!(request.left_label, "From Clipboard");
        assert_eq!(request.left_text, "copied");
        assert!(request.is_right_editable);
        let file_buffer = editor.read_with(cx, |editor, cx| {
            editor.buffer().read(cx).as_singleton().unwrap()
        });
        assert_eq!(request.right_buffer, file_buffer);
    }

    #[gpui::test]
    async fn test_clipboard_is_compared_with_the_selection(cx: &mut TestAppContext) {
        let (workspace, cx) = open_project(cx).await;
        let editor = open_file(&workspace, path!("/project/src/main.txt"), cx).await;
        editor.update_in(cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([Point::new(1, 0)..Point::new(1, 3)]);
            });
        });
        cx.write_to_clipboard(ClipboardItem::new_string("copied".into()));
        cx.focus(&editor);
        cx.dispatch_action(DiffClipboardWithSelection);
        cx.run_until_parked();

        let request = active_request(&workspace, cx);
        assert_eq!(request.title, "Clipboard ↔ main.txt (selection)");
        assert_eq!(request.right_label, "Selection from main.txt");
        assert!(!request.is_right_editable);
        request
            .right_buffer
            .read_with(cx, |buffer, _| assert_eq!(buffer.text(), "two"));
    }

    #[gpui::test]
    async fn test_clipboard_is_compared_with_a_file_of_a_multibuffer(cx: &mut TestAppContext) {
        let (workspace, cx) = open_project(cx).await;
        let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
        let mut buffers = Vec::new();
        for path in [path!("/project/src/main.txt"), path!("/project/new.txt")] {
            buffers.push(
                project
                    .update(cx, |project, cx| project.open_local_buffer(path, cx))
                    .await
                    .unwrap(),
            );
        }
        let editor = cx.update(|window, cx| {
            cx.new(|cx| {
                let multibuffer = cx.new(|cx: &mut gpui::Context<MultiBuffer>| {
                    let mut multibuffer = MultiBuffer::new(Capability::ReadWrite);
                    for (index, buffer) in buffers.iter().enumerate() {
                        let end = buffer.read(cx).max_point();
                        multibuffer.set_excerpts_for_path(
                            PathKey::sorted(index as u64),
                            buffer.clone(),
                            [Point::zero()..end],
                            0,
                            cx,
                        );
                    }
                    multibuffer
                });
                Editor::for_multibuffer(multibuffer, Some(project.clone()), window, cx)
            })
        });
        let compare = |cx: &mut VisualTestContext| {
            workspace.update_in(cx, |workspace, window, cx| {
                let action = DiffClipboardWithSelectionData {
                    clipboard_text: "copied".into(),
                    editor: editor.clone(),
                };
                compare_with_clipboard(workspace, &action, window, cx);
            });
        };

        editor.update_in(cx, |editor, window, cx| {
            editor.select_all(&Default::default(), window, cx)
        });
        compare(cx);
        workspace.read_with(cx, |workspace, cx| {
            assert!(workspace.active_item(cx).is_none());
        });

        editor.update_in(cx, |editor, window, cx| {
            editor.move_to_end(&Default::default(), window, cx)
        });
        compare(cx);
        assert_eq!(active_request(&workspace, cx).right_buffer, buffers[1]);
    }

    #[gpui::test]
    async fn test_current_file_is_compared_with_a_branch(cx: &mut TestAppContext) {
        let (workspace, cx) = open_project(cx).await;
        let editor = open_file(&workspace, path!("/project/src/main.txt"), cx).await;
        cx.focus(&editor);
        choose_first_branch(cx);

        let request = active_request(&workspace, cx);
        assert_eq!(request.title, "topic ↔ main.txt");
        assert_eq!(request.left_label, "topic");
        assert_eq!(request.left_text, "one\nTWO\nthree\n");
        assert!(request.is_right_editable);
        request.right_buffer.read_with(cx, |buffer, _| {
            assert_eq!(buffer.text(), "one\ntwo\nthree\n")
        });

        let (_, path, _) = workspace
            .read_with(cx, |workspace, cx| file_to_compare(workspace, cx))
            .expect("the file of a diff can be compared again");
        assert_eq!(path.as_unix_str(), "src/main.txt");
    }

    #[gpui::test]
    async fn test_file_that_the_branch_does_not_have(cx: &mut TestAppContext) {
        let (workspace, cx) = open_project(cx).await;
        let editor = open_file(&workspace, path!("/project/new.txt"), cx).await;
        cx.focus(&editor);
        choose_first_branch(cx);

        let request = active_request(&workspace, cx);
        assert_eq!(request.left_label, "topic (no such file)");
        assert_eq!(request.left_text, "");
    }

    #[gpui::test]
    async fn test_project_is_compared_with_a_branch_without_an_open_file(cx: &mut TestAppContext) {
        let (workspace, cx) = open_project(cx).await;
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.focus_handle(cx).focus(window, cx)
        });
        choose_first_branch(cx);

        workspace.read_with(cx, |workspace, cx| {
            assert!(workspace.active_item_as::<BranchDiff>(cx).is_some());
        });
    }
}
