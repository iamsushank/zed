//! Merges, rebases, … that have stopped half-way, with real files and the real Git.

use crate::shelf_tests::{Fixture, click, git, git_fails, open_prepared, wait_until};
use ::git::operation::OperationControl;
use gpui::{TestAppContext, VisualTestContext};
use merge_editor::ConflictsDialog;
use std::path::Path;

fn write(root: &Path, path: &str, content: &str) {
    std::fs::write(root.join(path), content).unwrap();
}

fn commit(root: &Path, path: &str, content: &str, message: &str) {
    write(root, path, content);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
}

/// `main` has the commits "ours" and "later", and "ours" conflicts with "theirs".
fn prepare_sides(root: &Path) {
    let marker = root.parent().unwrap().join("editor-opened");
    let editor = format!("touch '{}'; false", marker.display());
    git(root, &["config", "core.editor", &editor]);
    write(root, "mine", "one\n");
    commit(root, "both", "one\n", "one");
    git(root, &["checkout", "-q", "-b", "theirs"]);
    commit(root, "both", "theirs\n", "theirs");
    git(root, &["checkout", "-q", "main"]);
    commit(root, "both", "ours\n", "ours");
    commit(root, "later", "later\n", "later");
}

async fn open_stopped(command: &[&str], cx: &mut TestAppContext) -> (Fixture, VisualTestContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            prepare_sides(root);
            git_fails(root, command);
        },
        cx,
    )
    .await;
    wait_until("the conflict", &mut cx, |cx| {
        fixture.changed_files(cx).contains(&"both".to_string())
    })
    .await;
    (fixture, cx)
}

impl Fixture {
    fn log(&self) -> String {
        git(&self.root, &["log", "--format=%s"]).replace('\n', " ")
    }

    async fn wait_for_banner(&self, expected: Option<&str>, cx: &mut VisualTestContext) {
        let drawn_text: Option<&'static str> =
            expected.map(|expected| &*Box::leak(expected.to_string().into_boxed_str()));
        let mut shown = None;
        for _ in 0..200 {
            cx.run_until_parked();
            shown = self
                .panel
                .read_with(cx, |panel, cx| panel.operation_banner_text(cx));
            let is_idle = self
                .panel
                .read_with(cx, |panel, _| !panel.has_pending_remote_operation());
            let is_drawn = match drawn_text {
                Some(text) => cx.debug_bounds(text).is_some(),
                None => cx.debug_bounds("git-operation-banner").is_none(),
            };
            if shown.as_deref() == expected && is_drawn && is_idle {
                return;
            }
            cx.background_executor
                .timer(std::time::Duration::from_millis(50))
                .await;
        }
        panic!(
            "expected {expected:?}, got {shown:?}, messages {:?}",
            self.messages(cx)
        );
    }

    async fn resolve(&self, content: &str, banner: &str, cx: &mut VisualTestContext) {
        self.write("both", content);
        git(&self.root, &["add", "both"]);
        self.wait_for_banner(Some(banner), cx).await;
    }

    async fn answer(&self, question: &str, button: &str, cx: &mut VisualTestContext) {
        wait_until("the question", cx, |cx| cx.has_pending_prompt()).await;
        let (message, _) = cx.pending_prompt().unwrap();
        assert_eq!(message, question);
        cx.simulate_prompt_answer(button);
        cx.run_until_parked();
    }

    fn assert_no_editor(&self) {
        assert!(!self.root.parent().unwrap().join("editor-opened").exists());
    }

    fn is_control_shown(&self, control: &'static str, cx: &mut VisualTestContext) -> bool {
        cx.run_until_parked();
        cx.debug_bounds(control).is_some()
    }
}

#[gpui::test]
async fn a_merge_is_concluded_by_a_commit(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_stopped(&["merge", "theirs"], cx).await;
    let cx = &mut cx;
    fixture
        .wait_for_banner(Some("Merging main · 1 conflict"), cx)
        .await;
    assert!(!fixture.is_control_shown("git-operation-continue", cx));
    assert!(!fixture.is_control_shown("git-operation-skip", cx));
    click("git-operation-resolve", cx);
    fixture.modal::<ConflictsDialog>(cx).await;
    cx.dispatch_action(menu::Cancel);

    // Our side is kept, so that there is nothing to commit but the merge.
    fixture
        .resolve("ours\n", "Merging main · commit to conclude", cx)
        .await;
    fixture.panel.update_in(cx, |panel, window, cx| {
        panel.commit_changes(panel.commit_options(), window, cx)
    });
    fixture.wait_for_banner(None, cx).await;
    assert_eq!(
        git(&fixture.root, &["rev-list", "--count", "--merges", "HEAD"]),
        "1\n"
    );
    fixture.assert_no_editor();
}

#[gpui::test]
async fn a_merge_is_aborted(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_stopped(&["merge", "theirs"], cx).await;
    let cx = &mut cx;
    fixture
        .wait_for_banner(Some("Merging main · 1 conflict"), cx)
        .await;
    click("git-operation-abort", cx);
    fixture.wait_for_message("Merge aborted", cx).await;
    fixture.wait_for_banner(None, cx).await;
    assert_eq!(fixture.read("both"), "ours\n");
}

#[gpui::test]
async fn aborting_asks_before_it_drops_work(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_stopped(&["merge", "theirs"], cx).await;
    let cx = &mut cx;
    fixture
        .wait_for_banner(Some("Merging main · 1 conflict"), cx)
        .await;
    fixture.write("mine", "two\n");
    git(&fixture.root, &["add", "mine"]);
    click("git-operation-abort", cx);
    wait_until("the question", cx, |cx| cx.has_pending_prompt()).await;
    let (_, detail) = cx.pending_prompt().unwrap();
    assert_eq!(detail, "Your changes of these files will be lost:\nmine");
    fixture.answer("Abort merge in repo?", "Cancel", cx).await;
    fixture
        .wait_for_banner(Some("Merging main · 1 conflict"), cx)
        .await;
    assert_eq!(fixture.read("mine"), "two\n");

    // A resolved conflict is work as well.
    git(&fixture.root, &["reset", "-q", "mine"]);
    fixture
        .resolve("merged\n", "Merging main · commit to conclude", cx)
        .await;
    click("git-operation-abort", cx);
    fixture.answer("Abort merge in repo?", "Abort", cx).await;
    fixture.wait_for_banner(None, cx).await;
    assert_eq!(fixture.read("both"), "ours\n");
    assert_eq!(fixture.read("mine"), "two\n");
}

#[gpui::test]
async fn a_rebase_is_continued(cx: &mut TestAppContext) {
    for backend in ["--merge", "--apply"] {
        let cx = &mut cx.new_app();
        let (fixture, mut cx) = open_stopped(&["rebase", backend, "theirs"], cx).await;
        let cx = &mut cx;
        fixture
            .wait_for_banner(Some("Rebasing main · 1 conflict"), cx)
            .await;
        fixture.panel.update_in(cx, |panel, window, cx| {
            panel.control_operation(OperationControl::Continue, window, cx)
        });
        fixture
            .wait_for_message("Resolve all conflicts before continuing", cx)
            .await;
        fixture.modal::<ConflictsDialog>(cx).await;
        cx.dispatch_action(menu::Cancel);

        fixture.resolve("merged\n", "Rebasing main", cx).await;
        click("git-operation-continue", cx);
        fixture.wait_for_message("Rebase continued", cx).await;
        fixture.wait_for_banner(None, cx).await;
        assert_eq!(fixture.log(), "later ours theirs one ");
        assert_eq!(fixture.read("both"), "merged\n");
        assert_eq!(git(&fixture.root, &["branch", "--show-current"]), "main\n");
        fixture.assert_no_editor();
    }
}

#[gpui::test]
async fn a_rebase_does_not_continue_with_other_changes(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_stopped(&["rebase", "theirs"], cx).await;
    let cx = &mut cx;
    fixture.resolve("merged\n", "Rebasing main", cx).await;
    fixture.write("mine", "two\n");
    click("git-operation-continue", cx);
    fixture
        .wait_for_message(
            "Continue Rebase failed: There are unstaged changes in tracked files",
            cx,
        )
        .await;
    fixture.wait_for_banner(Some("Rebasing main"), cx).await;
    assert_eq!(fixture.read("mine"), "two\n");
}

#[gpui::test]
async fn continuing_saves_the_open_files(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_stopped(&["rebase", "theirs"], cx).await;
    let cx = &mut cx;
    fixture.resolve("merged\n", "Rebasing main", cx).await;
    let buffer = fixture
        .project
        .update(cx, |project, cx| {
            project.open_local_buffer(fixture.root.join("both"), cx)
        })
        .await
        .unwrap();
    buffer.update(cx, |buffer, cx| buffer.set_text("typed\n", cx));
    click("git-operation-continue", cx);
    fixture.wait_for_banner(None, cx).await;
    assert_eq!(git(&fixture.root, &["show", "HEAD:both"]), "typed\n");
}

#[gpui::test]
async fn a_rebase_that_stops_again_shows_the_conflicts(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            prepare_sides(root);
            commit(root, "both", "ours again\n", "again");
            git_fails(root, &["rebase", "theirs"]);
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    fixture
        .wait_for_banner(Some("Rebasing main · 1 conflict"), cx)
        .await;
    fixture.resolve("merged\n", "Rebasing main", cx).await;
    click("git-operation-continue", cx);
    fixture.modal::<ConflictsDialog>(cx).await;
    fixture
        .wait_for_banner(Some("Rebasing main · 1 conflict"), cx)
        .await;
}

#[gpui::test]
async fn a_commit_of_a_rebase_is_skipped(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_stopped(&["rebase", "theirs"], cx).await;
    let cx = &mut cx;
    fixture
        .wait_for_banner(Some("Rebasing main · 1 conflict"), cx)
        .await;
    fixture.write("mine", "two\n");
    click("git-operation-skip", cx);
    fixture
        .answer("Skip the commit in repo?", "Cancel", cx)
        .await;
    fixture
        .wait_for_banner(Some("Rebasing main · 1 conflict"), cx)
        .await;
    assert_eq!(fixture.read("mine"), "two\n");

    fixture.write("mine", "one\n");
    click("git-operation-skip", cx);
    fixture.wait_for_message("Commit skipped", cx).await;
    fixture.wait_for_banner(None, cx).await;
    assert_eq!(fixture.log(), "later theirs one ");
}

#[gpui::test]
async fn aborting_a_rebase_always_asks(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_stopped(&["rebase", "theirs"], cx).await;
    let cx = &mut cx;
    fixture
        .wait_for_banner(Some("Rebasing main · 1 conflict"), cx)
        .await;
    click("git-operation-abort", cx);
    fixture.answer("Abort rebase in repo?", "Cancel", cx).await;
    fixture
        .wait_for_banner(Some("Rebasing main · 1 conflict"), cx)
        .await;
    click("git-operation-abort", cx);
    fixture.answer("Abort rebase in repo?", "Abort", cx).await;
    fixture.wait_for_message("Rebase aborted", cx).await;
    fixture.wait_for_banner(None, cx).await;
    assert_eq!(fixture.log(), "later ours one ");
}

#[gpui::test]
async fn a_cherry_pick_is_continued(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_stopped(&["cherry-pick", "theirs"], cx).await;
    let cx = &mut cx;
    fixture
        .wait_for_banner(Some("Cherry-picking main · 1 conflict"), cx)
        .await;
    assert!(!fixture.is_control_shown("git-operation-skip", cx));
    fixture.resolve("merged\n", "Cherry-picking main", cx).await;
    click("git-operation-continue", cx);
    fixture.wait_for_message("Cherry-pick continued", cx).await;
    fixture.wait_for_banner(None, cx).await;
    assert_eq!(fixture.log(), "theirs later ours one ");
    fixture.assert_no_editor();
}

#[gpui::test]
async fn a_cherry_pick_without_changes_is_skipped(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_stopped(&["cherry-pick", "theirs"], cx).await;
    let cx = &mut cx;
    fixture.resolve("ours\n", "Cherry-picking main", cx).await;
    click("git-operation-continue", cx);
    fixture
        .wait_for_message("Cherry-pick continued. Skipped one empty commit", cx)
        .await;
    fixture.wait_for_banner(None, cx).await;
    assert_eq!(fixture.log(), "later ours one ");
}

#[gpui::test]
async fn a_cherry_pick_is_aborted(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_stopped(&["cherry-pick", "theirs"], cx).await;
    let cx = &mut cx;
    fixture
        .wait_for_banner(Some("Cherry-picking main · 1 conflict"), cx)
        .await;
    click("git-operation-abort", cx);
    fixture.wait_for_message("Cherry-pick aborted", cx).await;
    fixture.wait_for_banner(None, cx).await;
    assert_eq!(fixture.log(), "later ours one ");
    assert_eq!(fixture.read("both"), "ours\n");
}

#[gpui::test]
async fn a_revert_is_continued_and_aborted(cx: &mut TestAppContext) {
    for is_continued in [true, false] {
        let cx = &mut cx.new_app();
        let (fixture, mut cx) = open_stopped(&["revert", "--no-edit", "theirs"], cx).await;
        let cx = &mut cx;
        fixture
            .wait_for_banner(Some("Reverting main · 1 conflict"), cx)
            .await;
        if is_continued {
            fixture.resolve("merged\n", "Reverting main", cx).await;
            click("git-operation-continue", cx);
            fixture.wait_for_message("Revert continued", cx).await;
            fixture.wait_for_banner(None, cx).await;
            assert_eq!(fixture.log(), "Revert \"theirs\" later ours one ");
            fixture.assert_no_editor();
        } else {
            click("git-operation-abort", cx);
            fixture.wait_for_message("Revert aborted", cx).await;
            fixture.wait_for_banner(None, cx).await;
            assert_eq!(fixture.log(), "later ours one ");
            assert_eq!(fixture.read("both"), "ours\n");
        }
    }
}

#[gpui::test]
async fn patches_are_continued_skipped_and_aborted(cx: &mut TestAppContext) {
    for control in ["continue", "skip", "abort"] {
        let cx = &mut cx.new_app();
        let (fixture, mut cx) = open_prepared(
            |root| {
                prepare_sides(root);
                let patch = root.parent().unwrap().join("theirs.patch");
                let content = git(root, &["format-patch", "-1", "--stdout", "theirs"]);
                std::fs::write(&patch, content).unwrap();
                git_fails(root, &["am", "--3way", patch.to_str().unwrap()]);
            },
            cx,
        )
        .await;
        let cx = &mut cx;
        fixture
            .wait_for_banner(Some("Applying patches to main · 1 conflict"), cx)
            .await;
        let (message, log) = match control {
            "continue" => {
                fixture
                    .resolve("merged\n", "Applying patches to main", cx)
                    .await;
                click("git-operation-continue", cx);
                ("Patch application continued", "theirs later ours one ")
            }
            "skip" => {
                click("git-operation-skip", cx);
                ("Commit skipped", "later ours one ")
            }
            _ => {
                click("git-operation-abort", cx);
                ("Patch application aborted", "later ours one ")
            }
        };
        fixture.wait_for_message(message, cx).await;
        fixture.wait_for_banner(None, cx).await;
        assert_eq!(fixture.log(), log);
        fixture.assert_no_editor();
    }
}

#[gpui::test]
async fn the_banner_follows_a_terminal(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(prepare_sides, cx).await;
    let cx = &mut cx;
    wait_until("the repository", cx, |cx| {
        fixture
            .panel
            .read_with(cx, |panel, cx| panel.head_commit(cx).is_some())
    })
    .await;
    fixture.wait_for_banner(None, cx).await;
    git_fails(&fixture.root, &["rebase", "theirs"]);
    fixture
        .wait_for_banner(Some("Rebasing main · 1 conflict"), cx)
        .await;
    git(&fixture.root, &["rebase", "--abort"]);
    fixture.wait_for_banner(None, cx).await;

    git_fails(&fixture.root, &["cherry-pick", "theirs"]);
    fixture
        .wait_for_banner(Some("Cherry-picking main · 1 conflict"), cx)
        .await;
    git(&fixture.root, &["cherry-pick", "--abort"]);
    fixture.wait_for_banner(None, cx).await;

    git_fails(&fixture.root, &["rebase", "theirs"]);
    fixture.resolve("theirs\n", "Rebasing main", cx).await;
    // This removes nothing but the directory with the state.
    git(&fixture.root, &["rebase", "--quit"]);
    fixture.wait_for_banner(None, cx).await;
}

#[gpui::test]
async fn conflicts_without_an_operation_are_shown(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            prepare_sides(root);
            write(root, "both", "stashed\n");
            git(root, &["stash", "-q"]);
            commit(root, "both", "newer\n", "newer");
            git_fails(root, &["stash", "pop", "-q"]);
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    fixture
        .wait_for_banner(Some("Unresolved merge conflicts · 1 conflict"), cx)
        .await;
    assert!(fixture.is_control_shown("git-operation-resolve", cx));
    assert!(!fixture.is_control_shown("git-operation-abort", cx));
}

#[gpui::test]
async fn pull_and_push_say_why_they_do_nothing(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            prepare_sides(root);
            git(root, &["checkout", "-q", "--detach"]);
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    wait_until("the repository", cx, |cx| {
        fixture
            .panel
            .read_with(cx, |panel, cx| panel.head_commit(cx).is_some())
    })
    .await;
    cx.dispatch_action(::git::Pull);
    fixture
        .wait_for_message("Update failed: HEAD is detached", cx)
        .await;
    // A detached HEAD can be pushed to a branch that is chosen in the dialog.
    cx.dispatch_action(::git::Push);
    fixture.modal::<crate::push_dialog::PushDialog>(cx).await;
    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();
    assert!(
        fixture
            .panel
            .read_with(cx, |panel, _| !panel.has_pending_remote_operation())
    );

    fixture.panel.update_in(cx, |panel, window, cx| {
        panel.fetch(true, window, cx);
        panel.fetch(true, window, cx);
    });
    fixture
        .wait_for_message("Another remote operation is in progress", cx)
        .await;
}

#[gpui::test]
async fn pull_asks_where_to_pull_from(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            prepare_sides(root);
            for name in ["first", "second"] {
                git(root, &["remote", "add", name, "/nowhere"]);
            }
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    wait_until("the branch", cx, |cx| {
        fixture.project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .is_some_and(|repository| repository.read(cx).branch.is_some())
        })
    })
    .await;
    cx.dispatch_action(::git::PullRebase);
    let prompt = fixture
        .modal::<crate::picker_prompt::PickerPrompt>(cx)
        .await;
    let placeholder = prompt.update_in(cx, |prompt, window, cx| {
        prompt.picker.update(cx, |picker, cx| {
            picker::PickerDelegate::placeholder_text(&picker.delegate, window, cx)
        })
    });
    assert!(placeholder.contains("pull from"), "{placeholder}");
}
