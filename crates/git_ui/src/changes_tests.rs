//! The Changes list, Rollback and Commit with real files and the real Git.

use crate::rollback_dialog::RollbackDialog;
use crate::shelf_tests::{Fixture, git, open, open_prepared, wait_until};
use ::git::{RestoreTrackedFiles, repository::RepoPath};
use gpui::{
    Entity, Focusable as _, Modifiers, TestAppContext, UpdateGlobal as _, VisualTestContext,
};
use language::Buffer;
use settings::SettingsStore;
use std::path::Path;
use ui::ToggleState::{self, Indeterminate, Selected, Unselected};

const FILES: &[(&str, &str)] = &[
    ("docs/c.txt", "one\n"),
    ("src/ui/a.txt", "one\n"),
    ("src/ui/b.txt", "one\n"),
];

const CHANGES: &[(&str, &str)] = &[
    ("docs/c.txt", "two\n"),
    ("new/d.txt", "new\n"),
    ("new/e.txt", "new\n"),
    ("src/ui/a.txt", "two\n"),
    ("src/ui/b.txt", "two\n"),
];

fn set_tree_view(tree_view: bool, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.git_panel.get_or_insert_default().tree_view = Some(tree_view);
            });
        });
    });
    cx.run_until_parked();
}

impl Fixture {
    fn click_checkbox(&self, row: &str, cx: &mut VisualTestContext) {
        self.click_checkbox_with(row, Modifiers::default(), cx);
    }

    fn click_checkbox_with(&self, row: &str, modifiers: Modifiers, cx: &mut VisualTestContext) {
        let selector: &'static str = Box::leak(format!("git-panel-checkbox-{row}").into());
        cx.run_until_parked();
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), modifiers);
        cx.run_until_parked();
    }

    fn click_rollback(&self, cx: &mut VisualTestContext) {
        cx.run_until_parked();
        let bounds = cx.debug_bounds("ICON-Undo").expect("the Rollback button");
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.run_until_parked();
    }

    /// The dialog must offer exactly these files.
    async fn rollback_dialog(
        &self,
        files: &[&str],
        cx: &mut VisualTestContext,
    ) -> Entity<RollbackDialog> {
        let dialog = self.modal::<RollbackDialog>(cx).await;
        dialog.read_with(cx, |dialog, cx| {
            assert_eq!(dialog.checklist.read(cx).checked_paths(), files);
        });
        dialog
    }

    async fn confirm_rollback(&self, files: &[&str], cx: &mut VisualTestContext) {
        self.rollback_dialog(files, cx).await;
        crate::shelf_tests::click("dialog-button-rollback", cx);
        cx.run_until_parked();
        assert!(!self.has_modal(cx));
    }

    async fn cancel_rollback(&self, files: &[&str], cx: &mut VisualTestContext) {
        self.rollback_dialog(files, cx).await;
        cx.dispatch_action(menu::Cancel);
        cx.run_until_parked();
        assert!(!self.has_modal(cx));
    }

    fn rows(&self, cx: &mut VisualTestContext) -> Vec<(String, ToggleState)> {
        cx.run_until_parked();
        self.panel
            .read_with(cx, |panel, cx| panel.checkbox_states(cx))
    }

    async fn wait_for_rows(
        &self,
        expected: &[(&str, ToggleState)],
        what: &str,
        cx: &mut VisualTestContext,
    ) {
        for _ in 0..100 {
            let rows = self.rows(cx);
            if rows
                .iter()
                .map(|(name, state)| (name.as_str(), *state))
                .eq(expected.iter().copied())
            {
                return;
            }
            cx.background_executor
                .timer(std::time::Duration::from_millis(50))
                .await;
        }
        panic!("{what}: {:#?}", self.rows(cx));
    }

    fn status(&self) -> String {
        // Must not lock the index, since the panel uses Git at the same time.
        git(
            &self.root,
            &[
                "--no-optional-locks",
                "status",
                "--porcelain",
                "--no-renames",
                "-uall",
            ],
        )
    }

    async fn wait_for_status(&self, expected: &str, cx: &mut VisualTestContext) {
        for _ in 0..200 {
            cx.run_until_parked();
            if self.status() == expected {
                return;
            }
            cx.background_executor
                .timer(std::time::Duration::from_millis(50))
                .await;
        }
        assert_eq!(self.status(), expected);
    }

    /// Waits for the row, since the list follows the status with a delay.
    async fn select(&self, path: &str, cx: &mut VisualTestContext) {
        wait_until(path, cx, |cx| {
            self.rows(cx).iter().any(|(name, _)| name == path)
        })
        .await;
        self.panel.update_in(cx, |panel, window, cx| {
            assert!(panel.select_row(path, window, cx), "no row {path}");
        });
        cx.run_until_parked();
    }

    async fn open_buffer(&self, path: &str, cx: &mut VisualTestContext) -> Entity<Buffer> {
        self.project
            .update(cx, |project, cx| {
                project.open_local_buffer(self.root.join(path), cx)
            })
            .await
            .unwrap()
    }

    fn set_message(&self, message: &str, cx: &mut VisualTestContext) {
        cx.run_until_parked();
        self.panel.update(cx, |panel, cx| {
            panel
                .commit_message_buffer(cx)
                .update(cx, |buffer, cx| buffer.set_text(message, cx));
        });
        cx.run_until_parked();
    }

    fn commit_button(&self, cx: &mut VisualTestContext) -> (bool, &'static str) {
        cx.run_until_parked();
        self.panel
            .update(cx, |panel, cx| panel.configure_commit_button(cx))
    }

    fn commit(&self, cx: &mut VisualTestContext) {
        self.panel.update_in(cx, |panel, window, cx| {
            panel.commit_changes(panel.commit_options(), window, cx)
        });
    }

    async fn wait_for_commit(&self, subject: &str, cx: &mut VisualTestContext) {
        for _ in 0..200 {
            cx.run_until_parked();
            let log = git(&self.root, &["log", "--all", "--format=%s"]);
            let is_shown = self.panel.read_with(cx, |panel, cx| {
                !panel.amend_pending()
                    && panel
                        .head_commit(cx)
                        .is_some_and(|commit| commit.message.trim() == subject)
            });
            if is_shown && log.lines().any(|line| line == subject) {
                return;
            }
            cx.background_executor
                .timer(std::time::Duration::from_millis(50))
                .await;
        }
        panic!("no commit {subject:?}: {:?}", self.messages(cx));
    }

    fn committed_files(&self) -> String {
        git(
            &self.root,
            &["show", "--name-only", "--format=", "--no-renames", "HEAD"],
        )
    }
}

/// `paths` that are not tracked are collapsed at first, and rows need to be drawn to be clicked.
async fn open_with_changes(
    tree_view: bool,
    cx: &mut TestAppContext,
) -> (Fixture, VisualTestContext) {
    let (fixture, mut cx) = open(FILES, CHANGES, cx).await;
    set_tree_view(tree_view, &mut cx);
    fixture.panel.update_in(&mut cx, |panel, window, cx| {
        panel.expand_all_sections(window, cx);
    });
    wait_until("the list", &mut cx, |cx| !fixture.rows(cx).is_empty()).await;
    (fixture, cx)
}

fn tree_rows(
    changes: ToggleState,
    [c, a, b]: [ToggleState; 3],
    ui: ToggleState,
    new: ToggleState,
) -> Vec<(&'static str, ToggleState)> {
    vec![
        ("Changes", changes),
        ("docs/", c),
        ("docs/c.txt", c),
        ("src/ui/", ui),
        ("src/ui/a.txt", a),
        ("src/ui/b.txt", b),
        ("Unversioned Files", new),
        ("new/", new),
        ("new/d.txt", new),
        ("new/e.txt", new),
    ]
}

fn without_folders(rows: Vec<(&'static str, ToggleState)>) -> Vec<(&'static str, ToggleState)> {
    rows.into_iter()
        .filter(|(name, _)| !name.ends_with('/'))
        .collect()
}

#[gpui::test]
async fn the_header_checkbox_toggles_its_group(cx: &mut TestAppContext) {
    for tree_view in [true, false] {
        let cx = &mut cx.new_app();
        let (fixture, mut cx) = open_with_changes(tree_view, cx).await;
        let cx = &mut cx;
        let expected = |changes, new| {
            let rows = tree_rows(changes, [changes; 3], changes, new);
            if tree_view {
                rows
            } else {
                without_folders(rows)
            }
        };

        fixture
            .wait_for_rows(&expected(Selected, Unselected), "at first", cx)
            .await;
        fixture.click_checkbox("Changes", cx);
        fixture
            .wait_for_rows(&expected(Unselected, Unselected), "Changes unchecked", cx)
            .await;
        fixture.click_checkbox("Changes", cx);
        fixture
            .wait_for_rows(&expected(Selected, Unselected), "Changes checked", cx)
            .await;

        fixture.click_checkbox("Unversioned Files", cx);
        fixture
            .wait_for_rows(&expected(Selected, Selected), "all checked", cx)
            .await;
        fixture.click_checkbox("Changes", cx);
        fixture
            .wait_for_rows(&expected(Unselected, Selected), "only new files", cx)
            .await;
        fixture.click_checkbox("Unversioned Files", cx);
        fixture
            .wait_for_rows(&expected(Unselected, Unselected), "nothing checked", cx)
            .await;
    }
}

#[gpui::test]
async fn the_folder_checkbox_toggles_the_files_below(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_with_changes(true, cx).await;
    let cx = &mut cx;

    fixture.click_checkbox("src/ui/", cx);
    fixture
        .wait_for_rows(
            &tree_rows(
                Indeterminate,
                [Selected, Unselected, Unselected],
                Unselected,
                Unselected,
            ),
            "the folder unchecked",
            cx,
        )
        .await;
    fixture.click_checkbox("src/ui/a.txt", cx);
    fixture
        .wait_for_rows(
            &tree_rows(
                Indeterminate,
                [Selected, Selected, Unselected],
                Indeterminate,
                Unselected,
            ),
            "one file of the folder checked",
            cx,
        )
        .await;
    fixture.click_checkbox("src/ui/", cx);
    let all_changes = tree_rows(Selected, [Selected; 3], Selected, Unselected);
    fixture
        .wait_for_rows(&all_changes, "a partial folder is checked", cx)
        .await;

    fixture.click_checkbox("new/", cx);
    fixture
        .wait_for_rows(
            &tree_rows(Selected, [Selected; 3], Selected, Selected),
            "the new folder checked",
            cx,
        )
        .await;
    fixture.click_checkbox("new/", cx);
    fixture
        .wait_for_rows(&all_changes, "the new folder unchecked", cx)
        .await;
}

#[gpui::test]
async fn unchecking_the_last_file_leaves_everything_unchecked(cx: &mut TestAppContext) {
    for tree_view in [true, false] {
        let cx = &mut cx.new_app();
        let (fixture, mut cx) = open_with_changes(tree_view, cx).await;
        let cx = &mut cx;
        let expected = |changes, files, ui| {
            let rows = tree_rows(changes, files, ui, Unselected);
            if tree_view {
                rows
            } else {
                without_folders(rows)
            }
        };
        fixture.click_checkbox("docs/c.txt", cx);
        fixture
            .wait_for_rows(
                &expected(Indeterminate, [Unselected, Selected, Selected], Selected),
                "one unchecked",
                cx,
            )
            .await;
        fixture.click_checkbox("src/ui/a.txt", cx);
        fixture
            .wait_for_rows(
                &expected(
                    Indeterminate,
                    [Unselected, Unselected, Selected],
                    Indeterminate,
                ),
                "two unchecked",
                cx,
            )
            .await;
        fixture.click_checkbox("src/ui/b.txt", cx);
        fixture
            .wait_for_rows(
                &expected(Unselected, [Unselected; 3], Unselected),
                "three unchecked",
                cx,
            )
            .await;
        fixture.set_message("nothing", cx);
        assert!(!fixture.commit_button(cx).0, "nothing is checked");

        fixture.click_checkbox("src/ui/b.txt", cx);
        fixture
            .wait_for_rows(
                &expected(
                    Indeterminate,
                    [Unselected, Unselected, Selected],
                    Indeterminate,
                ),
                "one checked again",
                cx,
            )
            .await;
        // A partly checked group becomes checked.
        fixture.click_checkbox("Changes", cx);
        fixture
            .wait_for_rows(
                &expected(Selected, [Selected; 3], Selected),
                "all checked",
                cx,
            )
            .await;
        assert!(fixture.commit_button(cx).0);
    }
}

#[gpui::test]
async fn checking_a_new_file_keeps_the_changes_checked(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_with_changes(false, cx).await;
    let cx = &mut cx;
    fixture.click_checkbox("docs/c.txt", cx);
    fixture.click_checkbox("new/d.txt", cx);
    let rows = [
        ("Changes", Indeterminate),
        ("docs/c.txt", Unselected),
        ("src/ui/a.txt", Selected),
        ("src/ui/b.txt", Selected),
        ("Unversioned Files", Indeterminate),
        ("new/d.txt", Selected),
        ("new/e.txt", Unselected),
    ];
    fixture.wait_for_rows(&rows, "one new file", cx).await;

    fixture.set_message("some", cx);
    fixture.commit(cx);
    fixture.wait_for_commit("some", cx).await;
    assert_eq!(
        fixture.committed_files(),
        "new/d.txt\nsrc/ui/a.txt\nsrc/ui/b.txt\n"
    );
    // What was left out stays left out, and a later change is taken along again.
    fixture.write("src/ui/a.txt", "three\n");
    fixture
        .wait_for_rows(
            &[
                ("Changes", Indeterminate),
                ("docs/c.txt", Unselected),
                ("src/ui/a.txt", Selected),
                ("Unversioned Files", Unselected),
                ("new/e.txt", Unselected),
            ],
            "after the commit",
            cx,
        )
        .await;
}

#[gpui::test]
async fn a_partly_staged_file_makes_the_header_partial(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(&[("a.txt", "one\n")], &[("a.txt", "two\n")], cx).await;
    let cx = &mut cx;
    git(&fixture.root, &["add", "a.txt"]);
    fixture.write("a.txt", "three\n");
    let partial = [("Changes", Indeterminate), ("a.txt", Indeterminate)];
    fixture.wait_for_rows(&partial, "partly staged", cx).await;
    fixture.click_checkbox("Changes", cx);
    fixture
        .wait_for_rows(&[("Changes", Selected), ("a.txt", Selected)], "staged", cx)
        .await;
    fixture.wait_for_status("M  a.txt\n", cx).await;
    fixture.click_checkbox("Changes", cx);
    fixture
        .wait_for_rows(
            &[("Changes", Unselected), ("a.txt", Unselected)],
            "unstaged",
            cx,
        )
        .await;
    fixture.wait_for_status(" M a.txt\n", cx).await;
}

#[gpui::test]
async fn the_changes_checkbox_leaves_conflicts_alone(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(prepare_conflicts, cx).await;
    let cx = &mut cx;
    fixture.panel.update_in(cx, |panel, window, cx| {
        panel.expand_all_sections(window, cx);
    });
    set_tree_view(false, cx);
    let rows = |other| {
        [
            ("Conflicts", Unselected),
            ("both.txt", Unselected),
            ("gone.txt", Unselected),
            ("kept.txt", Unselected),
            ("Changes", other),
            ("other.txt", other),
        ]
    };
    fixture
        .wait_for_rows(&rows(Unselected), "at first", cx)
        .await;
    fixture.click_checkbox("Changes", cx);
    fixture.wait_for_rows(&rows(Selected), "checked", cx).await;
    fixture
        .wait_for_status("UU both.txt\nDU gone.txt\nUD kept.txt\nM  other.txt\n", cx)
        .await;
}

fn write(root: &Path, path: &str, content: &str) {
    std::fs::write(root.join(path), content).unwrap();
}

/// `both.txt` is changed on both sides, `gone.txt` is deleted here and changed there, `kept.txt`
/// the other way round. `other.txt` is a change that has nothing to do with the merge.
fn prepare_conflicts(root: &Path) {
    for path in ["both.txt", "gone.txt", "kept.txt", "other.txt"] {
        write(root, path, "one\n");
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "one"]);
    git(root, &["checkout", "-q", "-b", "theirs"]);
    write(root, "both.txt", "theirs\n");
    write(root, "gone.txt", "theirs\n");
    git(root, &["rm", "-q", "kept.txt"]);
    git(root, &["commit", "-q", "-a", "-m", "theirs"]);
    git(root, &["checkout", "-q", "main"]);
    write(root, "both.txt", "ours\n");
    write(root, "kept.txt", "ours\n");
    git(root, &["rm", "-q", "gone.txt"]);
    git(root, &["commit", "-q", "-a", "-m", "ours"]);
    write(root, "other.txt", "two\n");
    crate::shelf_tests::git_fails(root, &["merge", "-q", "theirs"]);
}

#[gpui::test]
async fn the_rollback_button_takes_the_checked_changes(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_with_changes(true, cx).await;
    let cx = &mut cx;
    fixture.workspace.update_in(cx, |workspace, window, cx| {
        use gpui::Focusable as _;
        workspace.focus_handle(cx).focus(window, cx);
    });

    // Nothing is staged, but every tracked change is shown as checked.
    fixture.click_rollback(cx);
    let before = fixture.status();
    fixture
        .cancel_rollback(&["docs/c.txt", "src/ui/a.txt", "src/ui/b.txt"], cx)
        .await;
    assert_eq!(fixture.status(), before);

    fixture.click_checkbox("docs/c.txt", cx);
    fixture.click_rollback(cx);
    fixture
        .confirm_rollback(&["src/ui/a.txt", "src/ui/b.txt"], cx)
        .await;
    fixture
        .wait_for_status(" M docs/c.txt\n?? new/d.txt\n?? new/e.txt\n", cx)
        .await;
    assert_eq!(fixture.read("src/ui/a.txt"), "one\n");
    fixture
        .wait_for_rows(
            &[
                ("Changes", Unselected),
                ("docs/", Unselected),
                ("docs/c.txt", Unselected),
                ("Unversioned Files", Unselected),
                ("new/", Unselected),
                ("new/d.txt", Unselected),
                ("new/e.txt", Unselected),
            ],
            "the rest",
            cx,
        )
        .await;

    // Nothing is checked, so there is nothing to ask about, but the button must not be silent.
    fixture.click_rollback(cx);
    assert!(!fixture.has_modal(cx));
    fixture
        .wait_for_message("No changes to roll back", cx)
        .await;

    fixture.click_checkbox("docs/c.txt", cx);
    fixture.click_rollback(cx);
    fixture.confirm_rollback(&["docs/c.txt"], cx).await;
    fixture
        .wait_for_status("?? new/d.txt\n?? new/e.txt\n", cx)
        .await;
}

#[gpui::test]
async fn the_rollback_button_takes_the_selected_rows(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_with_changes(true, cx).await;
    let cx = &mut cx;

    fixture.select("src/ui/", cx).await;
    fixture.click_rollback(cx);
    fixture
        .cancel_rollback(&["src/ui/a.txt", "src/ui/b.txt"], cx)
        .await;

    // Files that Git does not know are not rolled back; the checked changes are, as in the menu.
    fixture.select("new/d.txt", cx).await;
    fixture.click_rollback(cx);
    fixture
        .cancel_rollback(&["docs/c.txt", "src/ui/a.txt", "src/ui/b.txt"], cx)
        .await;

    // The action is about the checked files, whatever is selected.
    cx.dispatch_action(RestoreTrackedFiles);
    cx.run_until_parked();
    fixture
        .cancel_rollback(&["docs/c.txt", "src/ui/a.txt", "src/ui/b.txt"], cx)
        .await;

    fixture.select("src/ui/b.txt", cx).await;
    fixture.click_rollback(cx);
    fixture.confirm_rollback(&["src/ui/b.txt"], cx).await;
    wait_until("the rollback", cx, |_| {
        fixture.read("src/ui/b.txt") == "one\n"
    })
    .await;
    assert_eq!(fixture.read("src/ui/a.txt"), "two\n");
}

/// Every kind of change that Git reports, rolled back one by one through the menu of its row.
#[gpui::test]
async fn rolling_back_a_file_restores_the_last_commit(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            for name in ["changed", "deleted", "moved", "partly", "removed", "staged"] {
                write(root, name, "one\n");
            }
            git(root, &["add", "-A"]);
            git(root, &["commit", "-q", "-m", "one"]);
            write(root, "changed", "two\n");
            std::fs::remove_file(root.join("deleted")).unwrap();
            git(root, &["mv", "moved", "moved-here"]);
            write(root, "partly", "two\n");
            git(root, &["add", "partly"]);
            write(root, "partly", "three\n");
            git(root, &["rm", "-q", "removed"]);
            write(root, "staged", "two\n");
            git(root, &["add", "staged"]);
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    fixture.panel.update_in(cx, |panel, window, cx| {
        panel.expand_all_sections(window, cx);
    });
    let mut left = vec![
        " M changed",
        " D deleted",
        "D  moved",
        "A  moved-here",
        "MM partly",
        "D  removed",
        "M  staged",
    ];
    for name in ["changed", "deleted", "moved", "partly", "removed", "staged"] {
        wait_until(name, cx, |cx| {
            fixture.rows(cx).iter().any(|(row, _)| row == name)
        })
        .await;
        fixture.select(name, cx).await;
        cx.dispatch_action(::git::RestoreFile { skip_prompt: false });
        fixture.confirm_rollback(&[name], cx).await;
        left.retain(|line| line.get(3..) != Some(name));
        let expected = left
            .iter()
            .map(|line| format!("{line}\n"))
            .collect::<String>();
        fixture.wait_for_status(&expected, cx).await;
        assert_eq!(fixture.read(name), "one\n");
    }
    assert_eq!(fixture.messages(cx), Vec::<String>::new());
}

#[gpui::test]
async fn rolling_back_conflicts_restores_the_last_commit(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(prepare_conflicts, cx).await;
    let cx = &mut cx;
    for (name, content, status) in [
        (
            "both.txt",
            "ours\n",
            "DU gone.txt\nUD kept.txt\n M other.txt\n",
        ),
        ("kept.txt", "ours\n", "DU gone.txt\n M other.txt\n"),
    ] {
        wait_until(name, cx, |cx| {
            fixture.rows(cx).iter().any(|(row, _)| row == name)
        })
        .await;
        fixture.select(name, cx).await;
        cx.dispatch_action(::git::RestoreFile { skip_prompt: false });
        fixture.confirm_rollback(&[name], cx).await;
        fixture.wait_for_status(status, cx).await;
        assert_eq!(fixture.read(name), content, "{name}");
    }

    // The last commit does not have this file, so it cannot be restored. The answer is not given
    // here, because that would use the real trash.
    fixture.select("gone.txt", cx).await;
    cx.dispatch_action(::git::RestoreFile { skip_prompt: false });
    fixture.cancel_rollback(&["gone.txt"], cx).await;
    assert_eq!(fixture.status(), "DU gone.txt\n M other.txt\n");
}

#[gpui::test]
async fn rolling_back_replaces_unsaved_edits(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(
        &[
            ("clean", "one\n"),
            ("staged", "one\n"),
            ("unstaged", "one\n"),
        ],
        &[
            ("clean", "two\n"),
            ("staged", "two\n"),
            ("unstaged", "two\n"),
        ],
        cx,
    )
    .await;
    let cx = &mut cx;
    git(&fixture.root, &["add", "staged"]);
    fixture
        .wait_for_rows(
            &[
                ("Changes", Indeterminate),
                ("clean", Unselected),
                ("staged", Selected),
                ("unstaged", Unselected),
            ],
            "one staged",
            cx,
        )
        .await;
    let mut buffers = Vec::new();
    for name in ["clean", "staged", "unstaged"] {
        let buffer = fixture.open_buffer(name, cx).await;
        if name != "clean" {
            buffer.update(cx, |buffer, cx| buffer.set_text("unsaved\n", cx));
        }
        buffers.push(buffer);
    }
    for name in ["clean", "staged", "unstaged"] {
        fixture.panel.update(cx, |panel, _| panel.mark_path(name));
    }
    fixture.panel.update_in(cx, |panel, window, cx| {
        panel.focus_list(window, cx);
    });
    cx.dispatch_action(::git::RestoreFile { skip_prompt: false });
    fixture
        .confirm_rollback(&["clean", "staged", "unstaged"], cx)
        .await;
    fixture.wait_for_status("", cx).await;
    for (name, buffer) in ["clean", "staged", "unstaged"].into_iter().zip(&buffers) {
        wait_until(name, cx, |cx| {
            buffer.read_with(cx, |buffer, _| {
                buffer.text() == "one\n" && !buffer.is_dirty()
            })
        })
        .await;
    }
    // Nothing writes the discarded text back later.
    cx.background_executor
        .timer(std::time::Duration::from_millis(300))
        .await;
    fixture.wait_for_status("", cx).await;
    assert_eq!(fixture.read("staged"), "one\n");
}

#[gpui::test]
async fn a_failed_rollback_says_why_and_keeps_the_edits(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(&[("a", "one\n")], &[("a", "two\n")], cx).await;
    let cx = &mut cx;
    let buffer = fixture.open_buffer("a", cx).await;
    buffer.update(cx, |buffer, cx| buffer.set_text("unsaved\n", cx));
    write(&fixture.root, ".git/index.lock", "");
    fixture.select("a", cx).await;
    cx.dispatch_action(::git::RestoreFile { skip_prompt: false });
    fixture.confirm_rollback(&["a"], cx).await;
    fixture.wait_for_message("checkout", cx).await;
    buffer.read_with(cx, |buffer, _| assert_eq!(buffer.text(), "unsaved\n"));
    assert_eq!(fixture.read("a"), "two\n");
    fixture
        .wait_for_rows(
            &[("Changes", Selected), ("a", Selected)],
            "still listed",
            cx,
        )
        .await;
}

#[gpui::test]
async fn a_file_can_change_again_after_a_rollback(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(&[("a", "one\n")], &[("a", "two\n")], cx).await;
    let cx = &mut cx;
    for _ in 0..2 {
        fixture
            .wait_for_rows(&[("Changes", Selected), ("a", Selected)], "changed", cx)
            .await;
        fixture.select("a", cx).await;
        cx.dispatch_action(::git::RestoreFile { skip_prompt: false });
        fixture.confirm_rollback(&["a"], cx).await;
        fixture.wait_for_status("", cx).await;
        fixture.wait_for_rows(&[], "rolled back", cx).await;
        fixture.write("a", "again\n");
    }
}

#[gpui::test]
async fn a_repository_without_commits(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            write(root, "a", "one\n");
            write(root, "b", "one\n");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    fixture.panel.update_in(cx, |panel, window, cx| {
        panel.expand_all_sections(window, cx);
    });
    let rows = |a, b, header| [("Unversioned Files", header), ("a", a), ("b", b)];
    fixture
        .wait_for_rows(&rows(Unselected, Unselected, Unselected), "at first", cx)
        .await;
    fixture.click_rollback(cx);
    assert!(!fixture.has_modal(cx));
    fixture
        .wait_for_message("No changes to roll back", cx)
        .await;

    fixture.click_checkbox("Unversioned Files", cx);
    fixture.wait_for_status("A  a\nA  b\n", cx).await;
    fixture.click_checkbox("b", cx);
    fixture.wait_for_status("A  a\n?? b\n", cx).await;
    fixture
        .wait_for_rows(&rows(Selected, Unselected, Indeterminate), "a checked", cx)
        .await;
    fixture.set_message("first", cx);
    assert!(fixture.commit_button(cx).0);
    fixture.commit(cx);
    fixture.wait_for_commit("first", cx).await;
    assert_eq!(fixture.committed_files(), "a\n");
}

#[gpui::test]
async fn committing_takes_what_is_checked(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_with_changes(true, cx).await;
    let cx = &mut cx;
    fixture.click_checkbox("src/ui/", cx);
    fixture.set_message("docs", cx);
    fixture.commit(cx);
    fixture.wait_for_commit("docs", cx).await;
    assert_eq!(fixture.committed_files(), "docs/c.txt\n");
    fixture
        .wait_for_status(
            " M src/ui/a.txt\n M src/ui/b.txt\n?? new/d.txt\n?? new/e.txt\n",
            cx,
        )
        .await;

    // An amend with nothing checked changes the message only.
    fixture
        .panel
        .update(cx, |panel, cx| panel.toggle_amend_pending(cx));
    wait_until("the last message", cx, |cx| {
        fixture.panel.read_with(cx, |panel, cx| {
            panel.commit_message_buffer(cx).read(cx).text().trim() == "docs"
        })
    })
    .await;
    fixture.set_message("docs, amended", cx);
    assert!(fixture.commit_button(cx).0);
    fixture.commit(cx);
    fixture.wait_for_commit("docs, amended", cx).await;
    assert_eq!(fixture.committed_files(), "docs/c.txt\n");

    fixture.click_checkbox("src/ui/b.txt", cx);
    fixture
        .panel
        .update(cx, |panel, cx| panel.toggle_amend_pending(cx));
    wait_until("the last message", cx, |cx| {
        fixture.panel.read_with(cx, |panel, cx| {
            panel.commit_message_buffer(cx).read(cx).text().trim() == "docs, amended"
        })
    })
    .await;
    fixture.set_message("docs and b", cx);
    fixture.commit(cx);
    fixture.wait_for_commit("docs and b", cx).await;
    assert_eq!(fixture.committed_files(), "docs/c.txt\nsrc/ui/b.txt\n");
    assert_eq!(git(&fixture.root, &["rev-list", "--count", "HEAD"]), "2\n");
}

#[gpui::test]
async fn commit_and_push_then_update(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            write(root, "a", "one\n");
            git(root, &["add", "-A"]);
            git(root, &["commit", "-q", "-m", "one"]);
            let remote = root.parent().unwrap().join("remote.git");
            let remote = remote.to_str().unwrap();
            git(root, &["init", "-q", "--bare", "-b", "main", remote]);
            git(root, &["remote", "add", "origin", remote]);
            git(root, &["push", "-q", "-u", "origin", "main"]);
            write(root, "a", "two\n");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    let remote = fixture.root.parent().unwrap().join("remote.git");
    fixture
        .wait_for_rows(&[("Changes", Selected), ("a", Selected)], "changed", cx)
        .await;
    fixture.set_message("two", cx);
    fixture.panel.update_in(cx, |panel, window, cx| {
        panel.commit_changes_then_push(panel.commit_options(), window, cx);
    });
    crate::push_tests::confirm_push(&fixture, cx).await;
    wait_until("the push", cx, |_| {
        git(&remote, &["log", "--format=%s", "main"]) == "two\none\n"
    })
    .await;
    wait_until("the end of the push", cx, |cx| {
        fixture
            .panel
            .read_with(cx, |panel, _| !panel.has_pending_remote_operation())
    })
    .await;

    let other = fixture.root.parent().unwrap().join("other");
    git(
        &fixture.root,
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    write(&other, "b", "three\n");
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-q", "-m", "three"]);
    git(&other, &["push", "-q"]);
    fixture
        .panel
        .update_in(cx, |panel, window, cx| panel.pull(false, window, cx));
    wait_until("the update", cx, |_| fixture.root.join("b").exists()).await;
}

#[gpui::test]
async fn stashing_and_unstashing(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            for name in ["changed", "partly", "removed"] {
                write(root, name, "one\n");
            }
            git(root, &["add", "-A"]);
            git(root, &["commit", "-q", "-m", "one"]);
            write(root, "changed", "two\n");
            write(root, "new", "new\n");
            write(root, "partly", "two\n");
            git(root, &["add", "partly"]);
            write(root, "partly", "three\n");
            git(root, &["rm", "-q", "removed"]);
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    fixture
        .wait_for_status(" M changed\nMM partly\nD  removed\n?? new\n", cx)
        .await;
    wait_until("the list", cx, |cx| fixture.changed_files(cx).len() == 4).await;
    let repository = fixture
        .project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .unwrap();

    let stash = repository.update(cx, |repository, cx| {
        repository.stash_all(Some("all".into()), cx)
    });
    stash.await.unwrap();
    assert_eq!(fixture.status(), "");
    wait_until("an empty list", cx, |cx| {
        fixture.changed_files(cx).is_empty()
    })
    .await;
    let apply = repository.update(cx, |repository, cx| repository.stash_apply(None, cx));
    apply.await.unwrap();
    assert_eq!(fixture.read("changed"), "two\n");
    assert_eq!(fixture.read("partly"), "three\n");
    assert_eq!(fixture.read("new"), "new\n");
    assert!(!fixture.root.join("removed").exists());
    wait_until("the list", cx, |cx| fixture.changed_files(cx).len() == 4).await;

    let stash = repository.update(cx, |repository, cx| repository.stash_tracked(None, cx));
    stash.await.unwrap();
    assert_eq!(fixture.status(), "?? new\n");
    let drop = repository.update(cx, |repository, cx| repository.stash_drop(None, cx));
    drop.await.unwrap().unwrap();
    assert_eq!(git(&fixture.root, &["stash", "list"]).lines().count(), 1);
}

#[gpui::test]
async fn branches_can_be_created_renamed_and_deleted(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(&[("a", "one\n")], &[("a", "two\n")], cx).await;
    let cx = &mut cx;
    let repository = fixture
        .project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .unwrap();
    let head = |fixture: &Fixture| git(&fixture.root, &["branch", "--show-current"]);
    let run = repository.update(cx, |repository, _| {
        repository.create_branch("topic".into(), None)
    });
    run.await.unwrap().unwrap();
    assert_eq!(head(&fixture), "topic\n");
    let run = repository.update(cx, |repository, _| {
        repository.rename_branch("topic".into(), "renamed".into())
    });
    run.await.unwrap().unwrap();
    assert_eq!(head(&fixture), "renamed\n");
    git(&fixture.root, &["commit", "-q", "-a", "-m", "two"]);
    fixture.write("a", "three\n");
    let run = repository.update(cx, |repository, _| repository.change_branch("main".into()));
    let error = run.await.unwrap().unwrap_err();
    assert!(format!("{error:#}").contains("overwritten"), "{error:#}");
    git(&fixture.root, &["checkout", "-q", "--", "a"]);
    let run = repository.update(cx, |repository, _| repository.change_branch("main".into()));
    run.await.unwrap().unwrap();
    assert_eq!(head(&fixture), "main\n");
    let run = repository.update(cx, |repository, _| {
        repository.delete_branch(false, "renamed".into(), false)
    });
    run.await.unwrap().unwrap_err();
    let run = repository.update(cx, |repository, _| {
        repository.delete_branch(false, "renamed".into(), true)
    });
    run.await.unwrap().unwrap();
    assert_eq!(
        git(&fixture.root, &["branch", "--format=%(refname:short)"]),
        "main\n"
    );
}

#[gpui::test]
async fn names_of_files_are_not_patterns(cx: &mut TestAppContext) {
    let names = ["*.txt", "[a].txt", "a.txt"];
    let (fixture, mut cx) = open(
        &names.map(|name| (name, "one\n")),
        &names.map(|name| (name, "two\n")),
        cx,
    )
    .await;
    let cx = &mut cx;
    wait_until("the list", cx, |cx| fixture.rows(cx).len() == 4).await;
    let repository = fixture
        .project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .unwrap();

    let stash = repository.update(cx, |repository, cx| {
        repository.stash_entries(vec![RepoPath::new("[a].txt").unwrap()], None, cx)
    });
    stash.await.unwrap();
    assert_eq!(fixture.status(), " M *.txt\n M a.txt\n");
    wait_until("the list", cx, |cx| fixture.rows(cx).len() == 3).await;

    fixture.select("*.txt", cx).await;
    cx.dispatch_action(::git::RestoreFile { skip_prompt: false });
    fixture.confirm_rollback(&["*.txt"], cx).await;
    fixture.wait_for_status(" M a.txt\n", cx).await;
    assert_eq!(fixture.read("a.txt"), "two\n");
}

/// What was left out must not get into the next commit because the index became empty.
#[gpui::test]
async fn unchecked_changes_stay_unchecked_when_nothing_is_staged_any_more(cx: &mut TestAppContext) {
    let files = [("a", "one\n"), ("b", "one\n")];
    let changes = [("a", "two\n"), ("b", "two\n")];
    let (fixture, mut cx) = open(&files, &changes, cx).await;
    let cx = &mut cx;
    git(&fixture.root, &["add", "a"]);
    fixture
        .wait_for_rows(
            &[
                ("Changes", Indeterminate),
                ("a", Selected),
                ("b", Unselected),
            ],
            "one staged",
            cx,
        )
        .await;
    fixture.select("a", cx).await;
    fixture.click_rollback(cx);
    fixture.confirm_rollback(&["a"], cx).await;
    fixture
        .wait_for_rows(
            &[("Changes", Unselected), ("b", Unselected)],
            "after the rollback",
            cx,
        )
        .await;
}

#[gpui::test]
async fn the_rest_of_a_partly_committed_file_stays_unchecked(cx: &mut TestAppContext) {
    let files = [("b", "one\n"), ("partly", "one\n")];
    let changes = [("b", "two\n"), ("partly", "two\n")];
    let (fixture, mut cx) = open(&files, &changes, cx).await;
    let cx = &mut cx;
    git(&fixture.root, &["add", "partly"]);
    fixture.write("partly", "three\n");
    fixture
        .wait_for_rows(
            &[
                ("Changes", Indeterminate),
                ("b", Unselected),
                ("partly", Indeterminate),
            ],
            "partly staged",
            cx,
        )
        .await;
    fixture.set_message("part", cx);
    fixture.commit(cx);
    fixture.wait_for_commit("part", cx).await;
    fixture
        .wait_for_rows(
            &[
                ("Changes", Unselected),
                ("b", Unselected),
                ("partly", Unselected),
            ],
            "after the commit",
            cx,
        )
        .await;
    assert_eq!(fixture.status(), " M b\n M partly\n");
}

/// Runs `git add` outside of the panel and waits until the panel lists the file as added.
async fn add_new_file(fixture: &Fixture, cx: &mut VisualTestContext) {
    git(&fixture.root, &["add", "new/d.txt"]);
    wait_until("the added file", cx, |cx| {
        fixture
            .panel
            .read_with(cx, |panel, _| !panel.lists_as_untracked("new/d.txt"))
    })
    .await;
}

#[gpui::test]
async fn rolling_back_an_added_file_keeps_it_unless_told_otherwise(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_with_changes(true, cx).await;
    let cx = &mut cx;
    add_new_file(&fixture, cx).await;
    fixture.select("new/d.txt", cx).await;
    cx.dispatch_action(::git::RestoreFile { skip_prompt: false });
    fixture.confirm_rollback(&["new/d.txt"], cx).await;
    fixture
        .wait_for_status(
            " M docs/c.txt\n M src/ui/a.txt\n M src/ui/b.txt\n?? new/d.txt\n?? new/e.txt\n",
            cx,
        )
        .await;
    assert_eq!(fixture.read("new/d.txt"), "new\n");
}

#[gpui::test]
async fn the_rollback_button_takes_a_selected_added_file(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_with_changes(true, cx).await;
    let cx = &mut cx;
    add_new_file(&fixture, cx).await;
    fixture.select("new/d.txt", cx).await;
    fixture.click_rollback(cx);
    fixture.cancel_rollback(&["new/d.txt"], cx).await;
}

#[gpui::test]
async fn commit_file_checks_only_the_selected_file(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_with_changes(false, cx).await;
    let cx = &mut cx;
    fixture.select("src/ui/a.txt", cx).await;
    cx.dispatch_action(crate::git_panel::CommitFile);
    fixture
        .wait_for_status(
            " M docs/c.txt\nM  src/ui/a.txt\n M src/ui/b.txt\n?? new/d.txt\n?? new/e.txt\n",
            cx,
        )
        .await;
    fixture.panel.update_in(cx, |panel, window, cx| {
        assert!(panel.commit_editor.focus_handle(cx).is_focused(window));
    });
}

#[gpui::test]
async fn the_changes_of_files_can_be_copied_as_a_patch(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_with_changes(false, cx).await;
    let cx = &mut cx;
    let before = fixture.status();
    fixture.select("src/ui/a.txt", cx).await;
    cx.dispatch_action(crate::git_panel::CopyAsPatch);
    fixture
        .wait_for_message("Patch copied to the clipboard", cx)
        .await;
    let patch = cx.read_from_clipboard().unwrap().text().unwrap();
    assert!(
        patch.starts_with("diff --git a/src/ui/a.txt b/src/ui/a.txt\n"),
        "{patch}"
    );
    assert!(patch.ends_with("-one\n+two\n"), "{patch}");
    assert_eq!(fixture.status(), before);

    cx.dispatch_action(crate::git_panel::CopyFileName);
    let name = cx.read_from_clipboard().unwrap().text().unwrap();
    assert_eq!(name, "a.txt");
}

#[gpui::test]
async fn delete_asks_before_it_removes_files(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_with_changes(true, cx).await;
    let cx = &mut cx;
    let before = fixture.status();
    fixture.select("src/ui/", cx).await;
    cx.dispatch_action(crate::git_panel::DeleteFiles);
    cx.run_until_parked();
    let (message, detail) = cx.pending_prompt().expect("a question");
    assert_eq!(message, "Delete 2 items?");
    assert_eq!(
        detail,
        "src/ui/a.txt\nsrc/ui/b.txt\n\nItems are moved to the Trash."
    );
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(fixture.status(), before);
}

#[gpui::test]
async fn only_the_selected_files_are_stashed(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_with_changes(false, cx).await;
    let cx = &mut cx;
    fixture.select("src/ui/a.txt", cx).await;
    cx.dispatch_action(crate::git_panel::StashSelected);
    wait_until("the question for a message", cx, |cx| fixture.has_modal(cx)).await;
    cx.dispatch_action(menu::Confirm);
    fixture
        .wait_for_status(
            " M docs/c.txt\n M src/ui/b.txt\n?? new/d.txt\n?? new/e.txt\n",
            cx,
        )
        .await;
}

#[gpui::test]
async fn conflicts_can_be_accepted_from_the_menu(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(prepare_conflicts, cx).await;
    let cx = &mut cx;
    fixture.select("both.txt", cx).await;
    cx.dispatch_action(crate::git_panel::AcceptTheirs);
    fixture.wait_for_message("both.txt resolved", cx).await;
    assert_eq!(fixture.read("both.txt"), "theirs\n");
    fixture
        .wait_for_status("M  both.txt\nDU gone.txt\nUD kept.txt\n M other.txt\n", cx)
        .await;
}
