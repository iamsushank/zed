//! The dialogs and the tab with real files and the real Git.

use crate::{
    git_panel::GitPanel,
    shelf_tab::ShelfTab,
    shelf_tree::DiffPreview,
    shelf_ui::{RenameShelfDialog, ShelveDialog, UnshelveDialog},
};
use fs::RealFs;
use gpui::{
    ClipboardItem, Entity, Focusable as _, TestAppContext, UpdateGlobal as _, VisualTestContext,
};
use merge_editor::{ConflictsDialog, SideBySideDiffView};
use project::Project;
use settings::SettingsStore;
use shelf::{ShelfList, ShelfStore};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::TempDir;
use workspace::{Item as _, MultiWorkspace, Workspace};
use zed_actions::shelf::{
    CompareWithLocal, CopyAsPatch, CreatePatch, Delete, ImportPatches, Rename, ShelveChanges,
    ShelveSilently, ShowDiff, ShowShelf, Unshelve, UnshelveSilently,
};

pub(crate) struct Fixture {
    _directory: TempDir,
    pub(crate) root: PathBuf,
    pub(crate) project: Entity<Project>,
    pub(crate) workspace: Entity<Workspace>,
    pub(crate) panel: Entity<GitPanel>,
}

fn run_git(directory: &Path, arguments: &[&str]) -> std::process::Output {
    gpui::block_on(
        util::command::new_command("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(arguments)
            .current_dir(directory)
            .output(),
    )
    .unwrap()
}

pub(crate) fn git(directory: &Path, arguments: &[&str]) -> String {
    let output = run_git(directory, arguments);
    assert!(output.status.success(), "{arguments:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

pub(crate) fn git_fails(directory: &Path, arguments: &[&str]) {
    let output = run_git(directory, arguments);
    assert!(!output.status.success(), "{arguments:?}: {output:?}");
}

pub(crate) async fn wait_until(
    what: &str,
    cx: &mut VisualTestContext,
    mut is_done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    for _ in 0..200 {
        cx.run_until_parked();
        if is_done(cx) {
            return;
        }
        cx.background_executor
            .timer(Duration::from_millis(50))
            .await;
    }
    panic!("timed out: {what}");
}

pub(crate) fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx.debug_bounds(selector).expect(selector);
    cx.simulate_click(bounds.center(), Default::default());
}

/// Opens a repository with the committed `files` and then writes `changes`.
pub(crate) async fn open(
    files: &[(&str, &str)],
    changes: &[(&str, &str)],
    cx: &mut TestAppContext,
) -> (Fixture, VisualTestContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            let write = |files: &[(&str, &str)]| {
                for (path, content) in files {
                    let path = root.join(path);
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(path, content).unwrap();
                }
            };
            write(files);
            git(root, &["add", "-A"]);
            git(root, &["commit", "-q", "-m", "one"]);
            write(changes);
        },
        cx,
    )
    .await;
    let count = changes.len();
    wait_until("the status", &mut cx, |cx| {
        fixture.changed_files(cx).len() == count
    })
    .await;
    (fixture, cx)
}

/// Opens a new repository after `prepare` has filled it.
pub(crate) async fn open_prepared(
    prepare: impl FnOnce(&Path),
    cx: &mut TestAppContext,
) -> (Fixture, VisualTestContext) {
    zlog::init_test();
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap().join("repo");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "Test"]);
    git(&root, &["config", "user.email", "test@example.com"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    prepare(&root);

    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        project::trusted_worktrees::init(Default::default(), cx);
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.session.get_or_insert_default().trust_all_worktrees = Some(true);
                content.workspace.use_system_path_prompts = Some(true);
            });
        });
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        language_model::init(cx);
        editor::init(cx);
        merge_editor::init(cx);
        crate::init(cx);
        shelf::init(directory.path().join("shelf"), cx);
        let bindings = settings::KeymapFile::load_asset_allow_partial_failure(
            settings::DEFAULT_KEYMAP_PATH,
            cx,
        )
        .unwrap();
        cx.bind_keys(bindings);
    });
    let project = Project::test(RealFs::new(None, cx.executor()), [root.as_path()], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    let panel = workspace.update_in(&mut cx, GitPanel::new_test);
    cx.update(|window, _| window.activate_window());
    workspace.update_in(&mut cx, |workspace, window, cx| {
        workspace.add_panel(panel.clone(), window, cx);
        workspace.open_panel::<GitPanel>(window, cx);
    });
    let fixture = Fixture {
        _directory: directory,
        root,
        project,
        workspace,
        panel,
    };
    (fixture, cx)
}

impl Fixture {
    pub(crate) fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.root.join(path)).unwrap()
    }

    pub(crate) fn write(&self, path: &str, content: &str) {
        std::fs::write(self.root.join(path), content).unwrap();
    }

    pub(crate) fn changed_files(&self, cx: &mut VisualTestContext) -> Vec<String> {
        self.project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .map(|repository| {
                    repository
                        .read(cx)
                        .cached_status()
                        .map(|entry| entry.repo_path.as_unix_str().to_string())
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    fn store(&self, cx: &mut VisualTestContext) -> ShelfStore {
        self.project.read_with(cx, |project, cx| {
            let repository = project.active_repository(cx).unwrap();
            shelf::store_of(repository.read(cx), cx).unwrap()
        })
    }

    fn shelves(&self, cx: &mut VisualTestContext) -> ShelfList {
        self.store(cx).list().unwrap()
    }

    /// The names of the shelves, and of the files on them.
    fn shelved(&self, cx: &mut VisualTestContext) -> Vec<(String, Vec<String>)> {
        self.shelves(cx)
            .shelves
            .into_iter()
            .map(|shelf| {
                let files = shelf.files.into_iter().map(|file| file.path).collect();
                (shelf.name, files)
            })
            .collect()
    }

    /// Everything that was shown in a message.
    pub(crate) fn messages(&self, cx: &mut VisualTestContext) -> Vec<String> {
        self.workspace.read_with(cx, |workspace, cx| {
            workspace
                .session_notifications()
                .read(cx)
                .entries()
                .iter()
                .map(|entry| entry.title.to_string())
                .collect()
        })
    }

    pub(crate) async fn wait_for_message(&self, text: &str, cx: &mut VisualTestContext) {
        for _ in 0..200 {
            cx.run_until_parked();
            if self
                .messages(cx)
                .iter()
                .any(|message| message.contains(text))
            {
                return;
            }
            cx.background_executor
                .timer(Duration::from_millis(50))
                .await;
        }
        panic!("no message “{text}” in {:?}", self.messages(cx));
    }

    pub(crate) async fn modal<V: workspace::ModalView>(
        &self,
        cx: &mut VisualTestContext,
    ) -> Entity<V> {
        wait_until(std::any::type_name::<V>(), cx, |cx| {
            self.workspace.read_with(cx, |workspace, cx| {
                workspace.active_modal::<V>(cx).is_some()
            })
        })
        .await;
        self.workspace
            .read_with(cx, |workspace, cx| workspace.active_modal::<V>(cx).unwrap())
    }

    pub(crate) fn has_modal(&self, cx: &mut VisualTestContext) -> bool {
        self.workspace.update_in(cx, |workspace, window, cx| {
            workspace.has_active_modal(window, cx)
        })
    }

    async fn shelve_everything(&self, cx: &mut VisualTestContext) {
        let count = self.messages(cx).len();
        self.workspace.update_in(cx, |workspace, window, cx| {
            workspace.focus_handle(cx).focus(window, cx);
        });
        let repository = self
            .project
            .read_with(cx, |project, cx| project.active_repository(cx))
            .unwrap();
        self.workspace.update_in(cx, |workspace, window, cx| {
            crate::shelf_ui::shelve_silently(workspace, repository, Vec::new(), window, cx);
        });
        wait_until("shelving", cx, |cx| self.messages(cx).len() > count).await;
        self.wait_for_message("Shelved ", cx).await;
        wait_until("a clean status", cx, |cx| self.changed_files(cx).is_empty()).await;
    }

    /// Opens the tab and waits for the rows.
    async fn show_tab(&self, rows: usize, cx: &mut VisualTestContext) -> Entity<ShelfTab> {
        cx.dispatch_action(ShowShelf);
        cx.run_until_parked();
        let tab = self
            .panel
            .read_with(cx, |panel, _| panel.shelf_tab().cloned())
            .unwrap();
        wait_until("the rows of the shelf", cx, |cx| {
            tab.read_with(cx, |tab, _| tab.row_labels().len() == rows)
        })
        .await;
        tab
    }
}

#[gpui::test]
async fn the_dialog_shelves_the_checked_files(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(
        &[("src/ui/a.txt", "one\n"), ("src/ui/b.txt", "one\n")],
        &[
            ("src/ui/a.txt", "two\n"),
            ("src/ui/b.txt", "two\n"),
            ("new.txt", "new\n"),
        ],
        cx,
    )
    .await;
    let cx = &mut cx;
    fixture.workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_handle(cx).focus(window, cx);
    });
    cx.dispatch_action(ShelveChanges);
    let dialog = fixture.modal::<ShelveDialog>(cx).await;

    // Untracked files are listed but not checked.
    dialog.read_with(cx, |dialog, cx| {
        assert_eq!(
            dialog.summary(cx),
            "2 of 3 files will be shelved and reverted in the working tree."
        );
        assert_eq!(dialog.name_editor.read(cx).text(cx), "Uncommitted changes");
    });
    let checklist = dialog.read_with(cx, |dialog, _| dialog.checklist.clone());
    // The rows are the root, "src/ui", its two files, and the new file.
    click("shelf-checkbox-3", cx);
    checklist.read_with(cx, |checklist, _| {
        assert_eq!(checklist.checked_paths(), ["src/ui/a.txt"]);
    });
    click("shelf-checkbox-1", cx);
    checklist.read_with(cx, |checklist, _| {
        assert_eq!(checklist.checked_paths(), ["src/ui/a.txt", "src/ui/b.txt"]);
    });
    checklist.update(cx, |checklist, cx| checklist.toggle_row(3, cx));

    // Only outside of the list does Enter close the dialog.
    cx.simulate_keystrokes("tab");

    dialog.update_in(cx, |dialog, window, cx| {
        dialog
            .name_editor
            .update(cx, |editor, cx| editor.set_text("  ", window, cx));
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(fixture.has_modal(cx), "a shelf needs a name");
    dialog.update_in(cx, |dialog, window, cx| {
        dialog
            .name_editor
            .update(cx, |editor, cx| editor.set_text("half", window, cx));
    });
    cx.simulate_keystrokes("enter");
    fixture.wait_for_message("Shelved 1 file: half", cx).await;

    assert!(!fixture.has_modal(cx));
    assert_eq!(fixture.read("src/ui/a.txt"), "one\n");
    assert_eq!(fixture.read("src/ui/b.txt"), "two\n");
    assert_eq!(fixture.read("new.txt"), "new\n");
    assert_eq!(
        fixture.shelved(cx),
        [("half".to_string(), vec!["src/ui/a.txt".to_string()])]
    );
}

#[gpui::test]
async fn the_dialog_shows_a_diff_and_can_be_used_with_the_keyboard(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(
        &[("a.txt", "one\n"), ("b.txt", "one\n")],
        &[("a.txt", "two\n"), ("b.txt", "two\n")],
        cx,
    )
    .await;
    let cx = &mut cx;
    fixture.workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_handle(cx).focus(window, cx);
    });
    cx.dispatch_action(ShelveChanges);
    let dialog = fixture.modal::<ShelveDialog>(cx).await;
    let (checklist, previewer) = dialog.read_with(cx, |dialog, _| {
        (dialog.checklist.clone(), dialog.previewer.clone())
    });

    cx.simulate_keystrokes("tab down space");
    checklist.read_with(cx, |checklist, _| {
        assert_eq!(checklist.checked_paths(), ["b.txt"]);
    });
    cx.simulate_keystrokes("enter");
    wait_until("the diff", cx, |cx| {
        previewer.read_with(cx, |previewer, _| {
            matches!(previewer.content, DiffPreview::Diff { .. })
        })
    })
    .await;
    assert!(
        fixture.has_modal(cx),
        "Enter only shows the diff in the list"
    );

    cx.simulate_keystrokes("tab");
    dialog.update_in(cx, |dialog, window, cx| {
        assert!(dialog.name_editor.focus_handle(cx).is_focused(window));
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!fixture.has_modal(cx));
    assert_eq!(fixture.read("a.txt"), "two\n");
    assert!(fixture.shelves(cx).shelves.is_empty());
}

#[gpui::test]
async fn silent_shelving_takes_unsaved_but_no_untracked_files(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(
        &[
            ("a.txt", "one\n"),
            ("b.txt", "one\n"),
            (".gitignore", "ignored.txt\n"),
        ],
        &[("a.txt", "two\n"), ("new.txt", "new\n")],
        cx,
    )
    .await;
    let cx = &mut cx;
    fixture.write("ignored.txt", "ignored\n");
    let mut open_buffers = Vec::new();
    for path in ["b.txt", "ignored.txt"] {
        let buffer = fixture
            .project
            .update(cx, |project, cx| {
                project.open_local_buffer(fixture.root.join(path), cx)
            })
            .await
            .unwrap();
        buffer.update(cx, |buffer, cx| buffer.set_text("unsaved\n", cx));
        open_buffers.push(buffer);
    }
    fixture.workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_handle(cx).focus(window, cx);
    });
    cx.dispatch_action(ShelveSilently);
    fixture
        .wait_for_message("Shelved 2 files: Uncommitted changes", cx)
        .await;

    assert_eq!(
        fixture.shelved(cx),
        [(
            "Uncommitted changes".to_string(),
            vec!["a.txt".to_string(), "b.txt".to_string()]
        )]
    );
    assert_eq!(fixture.read("a.txt"), "one\n");
    assert_eq!(fixture.read("b.txt"), "one\n");
    assert_eq!(fixture.read("new.txt"), "new\n");
    assert_eq!(fixture.read("ignored.txt"), "ignored\n");
    open_buffers[1].read_with(cx, |buffer, _| assert!(buffer.is_dirty()));

    wait_until("the status", cx, |cx| {
        fixture.changed_files(cx) == ["new.txt"]
    })
    .await;
    cx.dispatch_action(ShelveSilently);
    fixture.wait_for_message("No changes to shelve", cx).await;
    assert_eq!(fixture.shelves(cx).shelves.len(), 1);
}

#[gpui::test]
async fn the_commit_list_shelves_its_selection(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(
        &[("a.txt", "one\n"), ("b.txt", "one\n")],
        &[("a.txt", "two\n"), ("b.txt", "two\n"), ("new.txt", "new\n")],
        cx,
    )
    .await;
    let cx = &mut cx;
    wait_until("the list of changes", cx, |cx| {
        fixture.panel.update_in(cx, |panel, window, cx| {
            panel.select_file("new.txt", window, cx)
        })
    })
    .await;
    cx.dispatch_action(ShelveSilently);
    fixture.wait_for_message("Shelved 1 file", cx).await;
    assert!(!fixture.root.join("new.txt").exists());
    assert_eq!(fixture.read("a.txt"), "two\n");
    assert_eq!(
        fixture.shelved(cx),
        [(
            "Uncommitted changes".to_string(),
            vec!["new.txt".to_string()]
        )]
    );
}

#[gpui::test]
async fn the_toolbar_button_shelves_the_selection(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(
        &[("a.txt", "one\n"), ("b.txt", "one\n")],
        &[("a.txt", "two\n"), ("b.txt", "two\n")],
        cx,
    )
    .await;
    let cx = &mut cx;
    wait_until("the list of changes", cx, |cx| {
        fixture.panel.update_in(cx, |panel, window, cx| {
            panel.select_file("b.txt", window, cx)
        })
    })
    .await;
    let bounds = cx
        .debug_bounds("ICON-Download")
        .expect("the Shelve Silently button");
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    fixture.wait_for_message("Shelved 1 file", cx).await;
    assert_eq!(
        fixture.shelved(cx),
        [("Uncommitted changes".to_string(), vec!["b.txt".to_string()])]
    );
    assert_eq!(fixture.read("a.txt"), "two\n");
    assert_eq!(fixture.read("b.txt"), "one\n");
}

#[gpui::test]
async fn the_shelf_tab_counts_the_shelves(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(&[("a.txt", "one\n")], &[("a.txt", "two\n")], cx).await;
    let cx = &mut cx;
    assert_eq!(
        fixture.panel.read_with(cx, |panel, _| panel.shelf_count()),
        0
    );
    click("ICON-Download", cx);
    wait_until("the number of shelves", cx, |cx| {
        fixture.panel.read_with(cx, |panel, _| panel.shelf_count()) == 1
    })
    .await;
}

#[gpui::test]
async fn the_shelf_tab_has_a_button_that_shelves(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(&[("a.txt", "one\n")], &[("a.txt", "two\n")], cx).await;
    let cx = &mut cx;
    fixture.show_tab(0, cx).await;
    click("ICON-Download", cx);
    let dialog = fixture.modal::<ShelveDialog>(cx).await;
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.focus_handle(cx).focus(window, cx)
    });
    cx.dispatch_action(menu::Confirm);
    fixture.wait_for_message("Shelved 1 file", cx).await;
    assert_eq!(fixture.read("a.txt"), "one\n");
    assert_eq!(fixture.shelved(cx).len(), 1);
}

#[gpui::test]
async fn a_click_only_selects_a_stash(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            std::fs::write(root.join("a.txt"), "one\n").unwrap();
            git(root, &["add", "-A"]);
            git(root, &["commit", "-q", "-m", "one"]);
            std::fs::write(root.join("a.txt"), "two\n").unwrap();
            git(root, &["stash", "push", "-q", "-m", "first"]);
            std::fs::write(root.join("a.txt"), "three\n").unwrap();
            std::fs::write(root.join("new.txt"), "new\n").unwrap();
            git(root, &["stash", "push", "-q", "-u", "-m", "second"]);
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    let stash_list = fixture
        .panel
        .update_in(cx, |panel, window, cx| panel.show_stash_tab(window, cx));
    let stashes = |fixture: &Fixture| git(&fixture.root, &["stash", "list"]).lines().count();
    wait_until("the files of the newest stash", cx, |cx| {
        stash_list.read_with(cx, |list, _| list.file_paths()) == ["a.txt", "new.txt"]
    })
    .await;

    click("stash-row-1", cx);
    wait_until("the files of the other stash", cx, |cx| {
        stash_list.read_with(cx, |list, _| list.file_paths()) == ["a.txt"]
    })
    .await;
    let row = cx.debug_bounds("stash-row-1").unwrap().center();
    cx.simulate_click(row, gpui::Modifiers::command());
    cx.simulate_mouse_down(row, gpui::MouseButton::Right, Default::default());
    cx.simulate_mouse_up(row, gpui::MouseButton::Right, Default::default());
    cx.run_until_parked();
    assert!(stash_list.read_with(cx, |list, _| list.has_context_menu()));
    assert_eq!(fixture.read("a.txt"), "one\n");
    assert_eq!(stashes(&fixture), 2);
    cx.dispatch_action(menu::Cancel);

    click("ICON-Trash", cx);
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(stashes(&fixture), 2);

    click("ICON-Check", cx);
    wait_until("the stash to be applied", cx, |cx| {
        fixture.changed_files(cx) == ["a.txt"]
    })
    .await;
    assert_eq!(fixture.read("a.txt"), "two\n");
    assert_eq!(stashes(&fixture), 2);

    click("ICON-Trash", cx);
    cx.run_until_parked();
    cx.simulate_prompt_answer("Drop");
    wait_until("the stash to be dropped", cx, |_| stashes(&fixture) == 1).await;
    assert!(git(&fixture.root, &["stash", "list"]).contains("second"));
}

#[gpui::test]
async fn the_stash_tab_has_a_button_that_stashes(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(&[("a.txt", "one\n")], &[("a.txt", "two\n")], cx).await;
    let cx = &mut cx;
    fixture
        .panel
        .update_in(cx, |panel, window, cx| panel.show_stash_tab(window, cx));
    cx.run_until_parked();
    click("ICON-Plus", cx);
    wait_until("the question for a message", cx, |cx| fixture.has_modal(cx)).await;
    cx.dispatch_action(menu::Confirm);
    wait_until("the changes to be stashed", cx, |cx| {
        fixture.changed_files(cx).is_empty()
    })
    .await;
    assert_eq!(git(&fixture.root, &["stash", "list"]).lines().count(), 1);
    assert_eq!(fixture.read("a.txt"), "one\n");
}

#[gpui::test]
async fn the_preview_follows_the_selection(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(
        &[("a.txt", "one\n"), ("b.txt", "one\n")],
        &[("a.txt", "changed a\n"), ("b.txt", "changed b\n")],
        cx,
    )
    .await;
    let cx = &mut cx;
    assert!(cx.debug_bounds("git-panel-diff-preview").is_none());
    click("ICON-EditorPreview", cx);
    for (path, text) in [("a.txt", "changed a\n"), ("b.txt", "changed b\n")] {
        wait_until("the list of changes", cx, |cx| {
            fixture.panel.update_in(cx, |panel, window, cx| {
                cx.notify();
                panel.select_file(path, window, cx)
            })
        })
        .await;
        wait_until("the preview", cx, |cx| {
            fixture
                .panel
                .read_with(cx, |panel, cx| panel.previewed_text(cx))
                .as_deref()
                == Some(text)
        })
        .await;
    }
    assert!(cx.debug_bounds("git-panel-diff-preview").is_some());
    click("ICON-EditorPreview", cx);
    cx.run_until_parked();
    assert!(cx.debug_bounds("git-panel-diff-preview").is_none());
}

#[gpui::test]
async fn the_opened_file_is_selected_in_a_collapsed_list(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(
        &[("a.txt", "one\n"), ("folder/b.txt", "one\n")],
        &[("a.txt", "two\n"), ("folder/b.txt", "two\n")],
        cx,
    )
    .await;
    let cx = &mut cx;
    let workspace = fixture.workspace.clone();
    workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_abs_path(
                fixture.root.join("folder/b.txt"),
                Default::default(),
                window,
                cx,
            )
        })
        .await
        .unwrap();
    fixture.panel.update_in(cx, |panel, window, cx| {
        panel.select_file("a.txt", window, cx);
        panel.collapse_all_rows(window, cx);
    });
    cx.run_until_parked();
    click("ICON-Crosshair", cx);
    assert_eq!(
        fixture
            .panel
            .read_with(cx, |panel, _| panel.selected_path())
            .as_deref(),
        Some("folder/b.txt")
    );
}

#[gpui::test]
async fn committing_without_a_message_asks_for_one(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(
        &[("a.txt", "one\n"), ("b.txt", "one\n")],
        &[("a.txt", "two\n"), ("b.txt", "two\n")],
        cx,
    )
    .await;
    let cx = &mut cx;
    wait_until("the list of changes", cx, |cx| {
        fixture.panel.update_in(cx, |panel, window, cx| {
            panel.select_file("a.txt", window, cx)
        })
    })
    .await;
    assert!(cx.debug_bounds("git-panel-missing-message").is_none());
    click("git-panel-commit-button", cx);
    cx.run_until_parked();
    assert!(cx.debug_bounds("git-panel-missing-message").is_some());
    assert_eq!(fixture.changed_files(cx).len(), 2);

    cx.simulate_input("A message");
    cx.run_until_parked();
    assert!(cx.debug_bounds("git-panel-missing-message").is_none());
}

#[gpui::test]
async fn the_messages_of_commits_can_be_used_again(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(&[("a.txt", "one\n")], &[("a.txt", "two\n")], cx).await;
    let cx = &mut cx;
    let commit = |message: &'static str, cx: &mut VisualTestContext| {
        fixture.panel.update_in(cx, |panel, window, cx| {
            panel.set_commit_message(message, cx);
            panel.commit_changes(Default::default(), window, cx);
        });
    };
    for (index, message) in ["First\n\nMore", "Second", "First\n\nMore"]
        .into_iter()
        .enumerate()
    {
        fixture.write("a.txt", &format!("change {index}\n"));
        wait_until("the change", cx, |cx| {
            fixture.panel.update_in(cx, |panel, window, cx| {
                panel.select_file("a.txt", window, cx)
            })
        })
        .await;
        commit(message, cx);
        wait_until("the commit", cx, |cx| {
            fixture.panel.read_with(cx, |panel, cx| {
                panel.recent_messages(cx).first().map(String::as_str) == Some(message)
            }) && fixture.changed_files(cx).is_empty()
        })
        .await;
    }
    fixture.panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.recent_messages(cx), ["First\n\nMore", "Second"]);
    });

    click("ICON-Clock", cx);
    cx.run_until_parked();
    click("MENU_ITEM-Second", cx);
    cx.run_until_parked();
    fixture.panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.commit_message_text(cx), "Second");
    });
}

#[gpui::test]
async fn files_that_are_no_longer_staged_are_staged_again_for_a_commit(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(&[("a.txt", "one\n")], &[("a.txt", "two\n")], cx).await;
    let cx = &mut cx;
    git(&fixture.root, &["add", "-A"]);
    wait_until("the staged file", cx, |cx| {
        fixture
            .panel
            .read_with(cx, |panel, _| panel.has_staged_changes())
    })
    .await;

    git(&fixture.root, &["reset", "-q"]);
    fixture.panel.update_in(cx, |panel, window, cx| {
        assert!(panel.has_staged_changes());
        panel.set_commit_message("Second", cx);
        panel.commit_changes(Default::default(), window, cx);
    });
    wait_until("the commit", cx, |cx| fixture.changed_files(cx).is_empty()).await;
    assert_eq!(git(&fixture.root, &["show", "HEAD:a.txt"]), "two\n");
}

#[gpui::test]
async fn long_names_can_be_scrolled_to(cx: &mut TestAppContext) {
    let long_path = format!("folder/{}.txt", "long_name_".repeat(20));
    let (fixture, mut cx) = open(
        &[(&long_path, "one\n"), ("z.txt", "one\n")],
        &[(&long_path, "two\n"), ("z.txt", "two\n")],
        cx,
    )
    .await;
    let cx = &mut cx;
    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.git_panel.get_or_insert_default().tree_view = Some(true);
            })
        })
    });
    cx.run_until_parked();
    wait_until("the list of changes", cx, |cx| {
        fixture.panel.update_in(cx, |panel, window, cx| {
            panel.select_file(&long_path, window, cx)
        })
    })
    .await;
    let overflow = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        fixture
            .panel
            .read_with(cx, |panel, _| panel.horizontal_overflow())
    };
    assert!(overflow(cx) > gpui::px(0.));
    // Nothing long is left in the list.
    fixture
        .panel
        .update_in(cx, |panel, window, cx| panel.collapse_all_rows(window, cx));
    assert_eq!(overflow(cx), gpui::px(0.));
}

#[gpui::test]
async fn the_tab_lists_and_unshelves(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(
        &[("src/ui/a.txt", "one\n"), ("src/ui/b.txt", "one\n")],
        &[("src/ui/a.txt", "two\n"), ("src/ui/b.txt", "two\n")],
        cx,
    )
    .await;
    let cx = &mut cx;
    fixture.shelve_everything(cx).await;
    let tab = fixture.show_tab(3, cx).await;
    tab.read_with(cx, |tab, _| {
        assert_eq!(
            tab.row_labels(),
            ["Uncommitted changes", "src/ui/a.txt", "src/ui/b.txt"]
        );
    });

    // The diff is only loaded for the selected file.
    let previewer = tab.read_with(cx, |tab, _| tab.previewer().clone());
    previewer.read_with(cx, |previewer, _| {
        assert!(matches!(previewer.content, DiffPreview::Message(_)));
    });
    click("shelf-row-1", cx);
    wait_until("the preview", cx, |cx| {
        previewer.read_with(cx, |previewer, _| {
            matches!(previewer.content, DiffPreview::Diff { .. })
        })
    })
    .await;

    tab.update(cx, |tab, cx| tab.set_grouped(true, cx));
    tab.read_with(cx, |tab, _| {
        assert_eq!(
            tab.row_labels(),
            [
                "Uncommitted changes",
                "src/ui",
                "src/ui/a.txt",
                "src/ui/b.txt"
            ]
        );
    });
    // The selected file keeps being selected, and can be collapsed with its folder.
    cx.simulate_keystrokes("up left");
    tab.read_with(cx, |tab, _| {
        assert_eq!(tab.row_labels(), ["Uncommitted changes", "src/ui"]);
    });
    cx.dispatch_action(Unshelve);
    cx.run_until_parked();
    assert!(!fixture.has_modal(cx), "a folder cannot be unshelved");
    cx.simulate_keystrokes("right");
    tab.update(cx, |tab, cx| tab.set_grouped(false, cx));

    // One file, which stays on the shelf.
    click("shelf-row-2", cx);
    cx.dispatch_action(Unshelve);
    let dialog = fixture.modal::<UnshelveDialog>(cx).await;
    dialog.read_with(cx, |dialog, cx| {
        assert_eq!(dialog.checklist.read(cx).checked_paths(), ["src/ui/b.txt"]);
        assert!(!dialog.is_applied_removed);
    });
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    });
    fixture
        .wait_for_message("Unshelved “Uncommitted changes”: 1 file changed", cx)
        .await;
    assert_eq!(fixture.read("src/ui/a.txt"), "one\n");
    assert_eq!(fixture.read("src/ui/b.txt"), "two\n");
    assert_eq!(fixture.shelved(cx)[0].1.len(), 2);

    // The other one is removed from the shelf, which the tab notices.
    cx.dispatch_action(ShowShelf);
    click("shelf-row-1", cx);
    cx.dispatch_action(Unshelve);
    let dialog = fixture.modal::<UnshelveDialog>(cx).await;
    dialog.update(cx, |dialog, _| dialog.is_applied_removed = true);
    cx.dispatch_action(menu::SecondaryConfirm);
    wait_until("the removed file", cx, |cx| {
        tab.read_with(cx, |tab, _| {
            tab.row_labels() == ["Uncommitted changes", "src/ui/b.txt"]
        })
    })
    .await;
    assert_eq!(fixture.read("src/ui/a.txt"), "two\n");
    assert_eq!(fixture.shelved(cx)[0].1, ["src/ui/b.txt"]);
}

#[gpui::test]
async fn silent_unshelving_follows_the_setting(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(&[("a.txt", "one\n")], &[("a.txt", "two\n")], cx).await;
    let cx = &mut cx;
    fixture.shelve_everything(cx).await;
    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.shelf.get_or_insert_default().remove_applied_files = Some(true);
            });
        });
    });
    let tab = fixture.show_tab(2, cx).await;
    cx.simulate_keystrokes("down");
    cx.dispatch_action(UnshelveSilently);
    wait_until("an empty shelf", cx, |cx| {
        tab.read_with(cx, |tab, _| tab.row_labels().is_empty())
    })
    .await;
    assert_eq!(fixture.read("a.txt"), "two\n");
    assert!(fixture.shelves(cx).shelves.is_empty());
}

#[gpui::test]
async fn conflicts_open_the_list_for_merging(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(&[("a.txt", "one\n")], &[("a.txt", "shelved\n")], cx).await;
    let cx = &mut cx;
    fixture.shelve_everything(cx).await;
    fixture.write("a.txt", "local\n");
    git(&fixture.root, &["commit", "-qam", "two"]);
    let _tab = fixture.show_tab(2, cx).await;
    cx.simulate_keystrokes("down");
    cx.dispatch_action(UnshelveSilently);
    fixture
        .wait_for_message(
            "Unshelved “Uncommitted changes”: 1 file with conflicts (a.txt)",
            cx,
        )
        .await;
    fixture.modal::<ConflictsDialog>(cx).await;
    let text = fixture.read("a.txt");
    assert!(text.contains("local") && text.contains("shelved"), "{text}");
    assert_eq!(fixture.shelves(cx).shelves.len(), 1);
}

#[gpui::test]
async fn a_failed_unshelve_says_why_and_changes_nothing(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(&[("a.txt", "one\n")], &[("a.txt", "shelved\n")], cx).await;
    let cx = &mut cx;
    fixture.shelve_everything(cx).await;
    fixture.write("a.txt", "local\n");
    let _tab = fixture.show_tab(2, cx).await;
    cx.simulate_keystrokes("down");
    cx.dispatch_action(UnshelveSilently);
    fixture
        .wait_for_message("Cannot unshelve changes: ", cx)
        .await;
    assert_eq!(fixture.read("a.txt"), "local\n");
    assert_eq!(fixture.shelves(cx).shelves.len(), 1);
}

#[gpui::test]
async fn shelves_are_renamed_and_deleted(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(
        &[("a.txt", "one\n"), ("b.txt", "one\n")],
        &[("a.txt", "two\n"), ("b.txt", "two\n")],
        cx,
    )
    .await;
    let cx = &mut cx;
    fixture.shelve_everything(cx).await;
    let tab = fixture.show_tab(3, cx).await;

    cx.simulate_keystrokes("down down f2");
    cx.run_until_parked();
    assert!(!fixture.has_modal(cx), "only shelves have a name");
    cx.simulate_keystrokes("up");
    cx.dispatch_action(Rename);
    let dialog = fixture.modal::<RenameShelfDialog>(cx).await;
    dialog.update_in(cx, |dialog, window, cx| {
        dialog
            .name_editor
            .update(cx, |editor, cx| editor.set_text("renamed", window, cx));
    });
    cx.dispatch_action(menu::Confirm);
    wait_until("the new name", cx, |cx| {
        tab.read_with(cx, |tab, _| {
            tab.row_labels().first().map(String::as_str) == Some("renamed")
        })
    })
    .await;

    click("shelf-row-1", cx);
    cx.simulate_keystrokes("delete");
    assert_eq!(
        cx.pending_prompt(),
        Some((
            "Delete Shelved Changes".into(),
            "Delete “a.txt” from the shelf? This cannot be undone.".into()
        ))
    );
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(fixture.shelved(cx)[0].1, ["a.txt", "b.txt"]);
    cx.dispatch_action(Delete);
    cx.simulate_prompt_answer("Delete");
    wait_until("the deleted file", cx, |cx| {
        tab.read_with(cx, |tab, _| tab.row_labels() == ["renamed", "b.txt"])
    })
    .await;

    click("shelf-row-0", cx);
    cx.dispatch_action(Delete);
    assert_eq!(
        cx.pending_prompt().unwrap().1,
        "Delete “renamed” from the shelf? This cannot be undone."
    );
    cx.simulate_prompt_answer("Delete");
    wait_until("the deleted shelf", cx, |cx| {
        tab.read_with(cx, |tab, _| tab.row_labels().is_empty())
    })
    .await;
    assert!(fixture.shelves(cx).shelves.is_empty());
    assert_eq!(fixture.read("a.txt"), "one\n");
}

#[gpui::test]
async fn patches_are_copied_created_and_imported(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(
        &[("a.txt", "one\n"), ("b.txt", "one\n")],
        &[("a.txt", "two\n"), ("b.txt", "two\n")],
        cx,
    )
    .await;
    let cx = &mut cx;
    fixture.shelve_everything(cx).await;
    let _tab = fixture.show_tab(3, cx).await;

    cx.simulate_keystrokes("down down");
    cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
    cx.dispatch_action(CopyAsPatch);
    fixture
        .wait_for_message("Patch copied to the clipboard", cx)
        .await;
    let copied = cx.read_from_clipboard().unwrap().text().unwrap();
    assert!(copied.contains("+two") && copied.contains("a.txt"));
    assert!(!copied.contains("b.txt"));

    cx.simulate_keystrokes("up");
    cx.dispatch_action(CreatePatch);
    cx.run_until_parked();
    let patch = fixture.root.parent().unwrap().join("both.patch");
    cx.simulate_new_path_selection(|_| Some(patch.clone()));
    fixture.wait_for_message("Created ", cx).await;
    git(
        &fixture.root,
        &["apply", "--check", patch.to_str().unwrap()],
    );
    assert_eq!(fixture.read("a.txt"), "one\n");

    cx.dispatch_action(ImportPatches);
    cx.run_until_parked();
    cx.simulate_path_prompt_response(|_| Some(vec![patch.clone()]));
    fixture
        .wait_for_message("Imported 1 patch to the shelf", cx)
        .await;
    let files = vec!["a.txt".to_string(), "b.txt".to_string()];
    assert_eq!(
        fixture.shelved(cx),
        [
            ("both".to_string(), files.clone()),
            ("Uncommitted changes".to_string(), files)
        ]
    );
    assert_eq!(fixture.read("a.txt"), "one\n");
}

#[gpui::test]
async fn diffs_open_in_the_editor_area(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(
        &[("a.txt", "one\n"), ("image.bin", "\0one")],
        &[("a.txt", "two\n"), ("image.bin", "\0two")],
        cx,
    )
    .await;
    let cx = &mut cx;
    fixture.shelve_everything(cx).await;
    let _tab = fixture.show_tab(3, cx).await;
    let diffs = |cx: &mut VisualTestContext| {
        fixture.workspace.read_with(cx, |workspace, cx| {
            workspace.items_of_type::<SideBySideDiffView>(cx).count()
        })
    };

    cx.simulate_keystrokes("down down");
    cx.dispatch_action(ShowDiff);
    wait_until("the diff", cx, |cx| diffs(cx) == 1).await;
    fixture.show_tab(3, cx).await;
    cx.dispatch_action(CompareWithLocal);
    wait_until("the comparison", cx, |cx| {
        diffs(cx) == 1
            && fixture.workspace.read_with(cx, |workspace, cx| {
                workspace
                    .active_item_as::<SideBySideDiffView>(cx)
                    .is_some_and(|diff| {
                        diff.read(cx).tab_content_text(0, cx) == "Shelf and Local: a.txt"
                    })
            })
    })
    .await;

    fixture.show_tab(3, cx).await;
    cx.simulate_keystrokes("down");
    cx.dispatch_action(ShowDiff);
    fixture
        .wait_for_message("No diff available for image.bin", cx)
        .await;
    assert_eq!(diffs(cx), 1);
}
