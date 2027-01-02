//! The menu of a commit in the Log with real files and the real Git.

use crate::{
    CreateTagModal,
    branch_operations::{MessageDialog, NewBranchDialog, ResetDialog},
    git_graph::GitGraph,
    shelf_tests::{Fixture, click, git, open_prepared, wait_until},
};
use ::git::{
    Oid,
    repository::{LogSource, ResetMode},
};
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext, point, px, size};
use merge_editor::ConflictsDialog;
use std::path::Path;

pub(crate) fn commit(root: &Path, file: &str, content: &str, message: &str) {
    std::fs::write(root.join(file), content).unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
}

/// Three commits that each add a file.
pub(crate) fn three_files(root: &Path) {
    for name in ["one", "two", "three"] {
        commit(root, name, &format!("{name}\n"), name);
    }
}

/// The repository of the branch `name` is beside the root.
pub(crate) fn push(root: &Path, name: &str) {
    let remote = root.parent().unwrap().join("remote.git");
    let remote = remote.to_str().unwrap();
    git(root, &["init", "-q", "--bare", "-b", "main", remote]);
    git(root, &["remote", "add", "origin", remote]);
    git(root, &["push", "-q", "-u", "origin", name]);
}

pub(crate) struct Log {
    pub(crate) fixture: Fixture,
    pub(crate) graph: Entity<GitGraph>,
}

impl Log {
    pub(crate) async fn open(
        prepare: impl FnOnce(&Path),
        cx: &mut TestAppContext,
    ) -> (Self, VisualTestContext) {
        let (fixture, mut cx) = open_prepared(prepare, cx).await;
        cx.simulate_resize(size(px(1200.), px(1400.)));
        let repository = fixture
            .project
            .read_with(&cx, |project, cx| project.active_repository(cx))
            .unwrap();
        let git_store = fixture
            .project
            .read_with(&cx, |project, _| project.git_store().clone());
        let graph = fixture
            .workspace
            .update_in(&mut cx, |workspace, window, cx| {
                let handle = workspace.weak_handle();
                let graph = cx.new(|cx| {
                    GitGraph::new_embedded(
                        repository.read(cx).id,
                        git_store,
                        handle,
                        Some(LogSource::All),
                        window,
                        cx,
                    )
                });
                workspace.add_item_to_active_pane(Box::new(graph.clone()), None, true, window, cx);
                graph
            });
        let log = Self { fixture, graph };
        log.settle(&mut cx).await;
        (log, cx)
    }

    pub(crate) fn root(&self) -> &Path {
        &self.fixture.root
    }

    pub(crate) fn id(&self, revision: &str) -> Oid {
        git(self.root(), &["rev-parse", revision])
            .trim()
            .parse()
            .unwrap()
    }

    pub(crate) fn subjects(&self) -> String {
        git(self.root(), &["log", "--format=%s"])
            .trim()
            .replace('\n', " ")
    }

    /// Waits until the Log and the repository know what Git knows.
    pub(crate) async fn settle(&self, cx: &mut VisualTestContext) {
        let head = self.id("HEAD").to_string();
        let count = git(
            self.root(),
            &["rev-list", "--count", "--branches", "--remotes", "HEAD"],
        )
        .trim()
        .parse::<usize>()
        .unwrap();
        let branch = git(self.root(), &["branch", "--show-current"]);
        let branches = git(
            self.root(),
            &[
                "for-each-ref",
                "--format=%(refname)",
                "refs/heads",
                "refs/remotes",
            ],
        )
        .lines()
        .count();
        let references = git(self.root(), &["for-each-ref"]).lines().count();
        wait_until("the Log", cx, |cx| {
            self.fixture.project.read_with(cx, |project, cx| {
                project.active_repository(cx).is_some_and(|repository| {
                    let repository = repository.read(cx);
                    let name = repository
                        .branch
                        .as_ref()
                        .map_or("", |branch| branch.name());
                    repository
                        .head_commit
                        .as_ref()
                        .is_some_and(|commit| commit.sha.as_ref() == head)
                        && name == branch.trim()
                        && repository.branch_list.len() == branches
                })
            }) && self.graph.read_with(cx, |graph, _| {
                graph.commit_ids().len() == count && graph.reference_count() == references
            })
        })
        .await;
    }

    pub(crate) fn open_menu(&self, commit: Oid, cx: &mut VisualTestContext) {
        self.graph.update_in(cx, |graph, window, cx| {
            graph.open_menu_of(commit, point(px(20.), px(20.)), window, cx)
        });
        cx.run_until_parked();
    }

    pub(crate) fn choose(&self, commit: Oid, label: &str, cx: &mut VisualTestContext) {
        self.open_menu(commit, cx);
        click(format!("MENU_ITEM-{label}").leak(), cx);
        cx.run_until_parked();
    }

    pub(crate) async fn answer(&self, expected: &str, button: &str, cx: &mut VisualTestContext) {
        wait_until("the question", cx, |cx| cx.has_pending_prompt()).await;
        let (_, detail) = cx.pending_prompt().unwrap();
        assert!(detail.contains(expected), "{detail}");
        cx.simulate_prompt_answer(button);
        cx.run_until_parked();
    }
}

#[gpui::test]
async fn a_commit_is_cherry_picked_once(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(
        |root| {
            three_files(root);
            git(root, &["checkout", "-q", "-b", "feature", "HEAD~1"]);
            commit(root, "four", "four\n", "four");
            git(root, &["checkout", "-q", "main"]);
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    let picked = log.id("feature");
    log.fixture.write("two", "changed\n");
    log.choose(picked, "Cherry-Pick", cx);
    log.fixture
        .wait_for_message(
            &format!("Cherry-picked {} “four”", picked.display_short()),
            cx,
        )
        .await;
    assert_eq!(log.subjects(), "four three two one");

    log.settle(cx).await;
    log.choose(picked, "Cherry-Pick", cx);
    log.fixture
        .wait_for_message("its changes are already applied", cx)
        .await;
    assert_eq!(log.subjects(), "four three two one");
    assert_eq!(log.fixture.read("two"), "changed\n");
    assert!(!log.root().join(".git/CHERRY_PICK_HEAD").exists());
}

#[gpui::test]
async fn a_pick_with_conflicts_stops(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(
        |root| {
            commit(root, "both", "one\n", "one");
            git(root, &["checkout", "-q", "-b", "theirs"]);
            commit(root, "both", "theirs\n", "theirs");
            git(root, &["checkout", "-q", "main"]);
            commit(root, "both", "ours\n", "ours");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    log.choose(log.id("theirs"), "Cherry-Pick", cx);
    log.fixture.modal::<ConflictsDialog>(cx).await;
    assert_eq!(log.fixture.messages(cx), Vec::<String>::new());
    log.fixture
        .workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.hide_modal(window, cx);
        });

    // The stopped pick must survive another operation.
    log.choose(log.id("main"), "Revert Commit", cx);
    log.fixture
        .wait_for_message("Finish or abort the current git cherry-pick first", cx)
        .await;
    assert!(log.root().join(".git/CHERRY_PICK_HEAD").exists());
}

#[gpui::test]
async fn a_commit_is_reverted_once(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(three_files, cx).await;
    let cx = &mut cx;
    let reverted = log.id("HEAD~1");
    log.choose(reverted, "Revert Commit", cx);
    log.fixture.wait_for_message("Reverted", cx).await;
    assert!(!log.root().join("two").exists());
    assert_eq!(log.subjects(), "Revert \"two\" three two one");

    log.settle(cx).await;
    log.choose(reverted, "Revert Commit", cx);
    log.fixture
        .wait_for_message("its changes are already applied", cx)
        .await;
    assert_eq!(log.subjects(), "Revert \"two\" three two one");
    assert_eq!(git(log.root(), &["status", "--porcelain"]), "");
}

#[gpui::test]
async fn the_latest_commit_is_undone(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(three_files, cx).await;
    let cx = &mut cx;
    // Only the latest commit can be undone.
    log.choose(log.id("HEAD~1"), "Undo Commit…", cx);
    log.choose(log.id("HEAD"), "Undo Commit…", cx);
    log.fixture.wait_for_message("Undid commit", cx).await;
    assert_eq!(log.subjects(), "two one");
    assert_eq!(git(log.root(), &["status", "--porcelain"]), "A  three\n");
    let message = log
        .fixture
        .panel
        .read_with(cx, |panel, cx| panel.commit_message_text(cx));
    assert_eq!(message.trim(), "three");
}

#[gpui::test]
async fn the_only_commit_is_undone(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(|root| commit(root, "one", "one\n", "one"), cx).await;
    let cx = &mut cx;
    log.choose(log.id("HEAD"), "Drop Commit", cx);
    log.answer("Its changes are removed.", "Drop", cx).await;
    log.fixture
        .wait_for_message("It is the only commit of the branch", cx)
        .await;
    log.choose(log.id("HEAD"), "Undo Commit…", cx);
    log.fixture.wait_for_message("Undid commit", cx).await;
    assert_eq!(git(log.root(), &["status", "--porcelain"]), "A  one\n");
    assert_eq!(git(log.root(), &["for-each-ref"]), "");
}

#[gpui::test]
async fn pushed_commits_are_guarded(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(
        |root| {
            three_files(root);
            push(root, "main~1:refs/heads/main");
            git(root, &["push", "-q", "origin", "main:refs/heads/work"]);
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    log.choose(log.id("HEAD~1"), "Drop Commit", cx);
    log.fixture
        .wait_for_message(
            "The commit has already been pushed to protected branch 'origin/main'.",
            cx,
        )
        .await;
    log.choose(log.id("HEAD"), "Undo Commit…", cx);
    log.answer("The commit is already pushed to origin/work.", "Cancel", cx)
        .await;
    assert_eq!(log.subjects(), "three two one");
}

#[gpui::test]
async fn a_commit_is_dropped(cx: &mut TestAppContext) {
    for (dropped, rest) in [
        ("HEAD", "two one"),
        ("HEAD~1", "three one"),
        ("HEAD~2", "three two"),
    ] {
        let cx = &mut cx.new_app();
        let (log, mut cx) = Log::open(
            |root| {
                three_files(root);
                commit(root, "local", "one\n", "local");
                git(root, &["reset", "-q", "--soft", "HEAD~1"]);
                git(root, &["commit", "-q", "--amend", "-m", "three"]);
            },
            cx,
        )
        .await;
        let cx = &mut cx;
        if dropped != "HEAD" {
            log.fixture.write("local", "changed\n");
        }
        let commit = log.id(dropped);
        log.choose(commit, "Drop Commit", cx);
        log.answer("Its changes are removed.", "Cancel", cx).await;
        assert_eq!(log.subjects(), "three two one");
        log.choose(commit, "Drop Commit", cx);
        log.answer("Its changes are removed.", "Drop", cx).await;
        log.fixture.wait_for_message("Dropped commit", cx).await;
        assert_eq!(log.subjects(), rest);
        assert_eq!(git(log.root(), &["branch", "--show-current"]), "main\n");
        if dropped != "HEAD" {
            assert_eq!(log.fixture.read("local"), "changed\n");
        }
        let left = std::fs::read_dir(log.root().join(".git"))
            .unwrap()
            .filter(|entry| {
                let name = entry.as_ref().unwrap().file_name();
                name.to_string_lossy().starts_with("drop-")
            })
            .count();
        assert_eq!(left, 0);
    }
}

#[gpui::test]
async fn a_drop_with_conflicts_stops(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(
        |root| {
            for content in ["one\n", "two\n", "three\n"] {
                commit(root, "file", content, content.trim());
            }
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    log.choose(log.id("HEAD~1"), "Drop Commit", cx);
    log.answer("Its changes are removed.", "Drop", cx).await;
    log.fixture.modal::<ConflictsDialog>(cx).await;
    git(log.root(), &["rebase", "--abort"]);
    assert_eq!(log.subjects(), "three two one");
}

#[gpui::test]
async fn a_commit_below_a_merge_is_not_dropped(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(
        |root| {
            three_files(root);
            git(root, &["checkout", "-q", "-b", "feature", "HEAD~1"]);
            commit(root, "four", "four\n", "four");
            git(root, &["checkout", "-q", "main"]);
            git(root, &["merge", "-q", "--no-edit", "feature"]);
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    log.choose(log.id("main~1"), "Drop Commit", cx);
    log.answer("Its changes are removed.", "Drop", cx).await;
    log.fixture
        .wait_for_message("if it or a later commit is a merge", cx)
        .await;
    assert_eq!(git(log.root(), &["status", "--porcelain"]), "");
}

#[gpui::test]
async fn the_branch_is_reset_in_four_ways(cx: &mut TestAppContext) {
    for (mode, status) in [
        (ResetMode::Soft, " M one\nA  two\nA  three\n"),
        (ResetMode::Mixed, " M one\n?? three\n?? two\n"),
        (ResetMode::Hard, ""),
        (ResetMode::Keep, " M one\n"),
    ] {
        let cx = &mut cx.new_app();
        let (log, mut cx) = Log::open(three_files, cx).await;
        let cx = &mut cx;
        log.fixture.write("one", "changed\n");
        log.choose(log.id("HEAD~2"), "Reset Current Branch to Here…", cx);
        let dialog = log.fixture.modal::<ResetDialog>(cx).await;
        assert_eq!(log.subjects(), "three two one");
        dialog.update(cx, |dialog, cx| dialog.set_mode(mode, cx));
        cx.run_until_parked();
        click("dialog-button-reset", cx);
        log.fixture.wait_for_message("Reset main to", cx).await;
        assert_eq!(log.subjects(), "one");
        let mut lines = git(log.root(), &["status", "--porcelain"])
            .lines()
            .map(str::to_string)
            .collect::<Vec<_>>();
        lines.sort();
        let mut expected = status.lines().map(str::to_string).collect::<Vec<_>>();
        expected.sort();
        assert_eq!(lines, expected, "{mode:?}");
    }
}

#[gpui::test]
async fn branches_are_made_and_checked_out(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(three_files, cx).await;
    let cx = &mut cx;
    let start = log.id("HEAD~1");
    for (name, checks_out, message) in [
        ("beside", false, "Created branch beside"),
        ("new", true, "Created and checked out new"),
    ] {
        log.choose(start, "New Branch…", cx);
        let dialog = log.fixture.modal::<NewBranchDialog>(cx).await;
        dialog.update_in(cx, |dialog, window, cx| {
            dialog.checks_out = checks_out;
            dialog
                .name_editor
                .update(cx, |editor, cx| editor.set_text(name, window, cx));
        });
        cx.run_until_parked();
        click("dialog-button-create-branch", cx);
        log.fixture.wait_for_message(message, cx).await;
        assert_eq!(log.id(name), start);
        log.settle(cx).await;
    }
    assert_eq!(git(log.root(), &["branch", "--show-current"]), "new\n");

    log.choose(start, "New Tag…", cx);
    let dialog = log.fixture.modal::<CreateTagModal>(cx).await;
    dialog.update_in(cx, |dialog, window, cx| {
        dialog
            .editor
            .update(cx, |editor, cx| editor.set_text("v1", window, cx));
        dialog.confirm(&menu::Confirm, window, cx);
    });
    log.fixture.wait_for_message("Created tag \"v1\"", cx).await;
    assert_eq!(log.id("v1"), start);

    log.settle(cx).await;
    let first = log.id("main~2");
    let label = format!("Checkout Revision '{}'", first.display_short());
    log.choose(first, &label, cx);
    log.fixture.wait_for_message("Checked out", cx).await;
    assert_eq!(git(log.root(), &["branch", "--show-current"]), "");
    assert_eq!(log.id("HEAD"), first);
}

#[gpui::test]
async fn commits_are_pushed_up_to_the_chosen_one(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(
        |root| {
            three_files(root);
            git(root, &["branch", "start", "main~2"]);
            push(root, "start:refs/heads/main");
            git(
                root,
                &["branch", "-q", "--set-upstream-to=origin/main", "main"],
            );
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    let commit = log.id("main~1");
    log.choose(commit, "Push All up to Here…", cx);
    let dialog = crate::push_tests::push_dialog(&log.fixture, cx).await;
    dialog.read_with(cx, |dialog, cx| {
        assert_eq!(dialog.summary(cx).1, [(true, vec!["two".to_string()])]);
    });
    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();
    assert_ne!(log.id("origin/main"), commit);
    log.choose(commit, "Push All up to Here…", cx);
    crate::push_tests::confirm_push(&log.fixture, cx).await;
    log.fixture.wait_for_message("Pushed 1 commit", cx).await;
    assert_eq!(log.id("origin/main"), commit);
    log.settle(cx).await;
    log.choose(commit, "Push All up to Here…", cx);
    log.fixture
        .wait_for_message("origin/main already contains", cx)
        .await;
}

#[gpui::test]
async fn the_log_goes_to_the_parent_and_the_child(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(three_files, cx).await;
    let cx = &mut cx;
    let middle = log.id("main~1");
    for (label, expected) in [
        ("Go to Parent Commit", "main~2"),
        ("Go to Child Commit", "main"),
    ] {
        log.choose(middle, label, cx);
        let expected = log.id(expected);
        wait_until(label, cx, |cx| {
            log.graph
                .read_with(cx, |graph, _| graph.selected_commit() == Some(expected))
        })
        .await;
    }
    log.choose(middle, "Copy Commit Message", cx);
    wait_until("the clipboard", cx, |cx| {
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .is_some_and(|text| text.trim() == "two")
    })
    .await;
}

async fn change_message(log: &Log, commit: Oid, message: &str, cx: &mut VisualTestContext) {
    log.choose(commit, "Edit Commit Message…", cx);
    let dialog = log.fixture.modal::<MessageDialog>(cx).await;
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.message_editor.update(cx, |editor, cx| {
            assert!(!editor.text(cx).is_empty());
            editor.set_text(message, window, cx)
        });
    });
    cx.run_until_parked();
    click("dialog-button-edit-message", cx);
}

#[gpui::test]
async fn the_message_of_a_commit_is_changed(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(
        |root| {
            three_files(root);
            git(root, &["checkout", "-q", "-b", "side", "HEAD~2"]);
            commit(root, "side", "side\n", "side");
            git(root, &["checkout", "-q", "main"]);
            git(root, &["merge", "-q", "--no-edit", "side"]);
            std::fs::write(root.join("one"), "staged\n").unwrap();
            git(root, &["add", "one"]);
            std::fs::write(root.join("two"), "changed\n").unwrap();
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    let root = log.root().to_path_buf();
    let status = git(&root, &["status", "--porcelain"]);
    let tree = log.id("HEAD^{tree}");
    let parents = |revision: &str| {
        git(&root, &["log", "-1", "--format=%P", revision])
            .split_whitespace()
            .count()
    };
    let author = |revision: &str| git(&root, &["log", "-1", "--format=%an %ae %ad", revision]);
    let two = log.id("HEAD~1^");
    let author_before = author(&two.to_string());
    let side = log.id("side");

    change_message(&log, two, "second\n\nWith a body", cx).await;
    log.fixture.wait_for_message("Commit message of", cx).await;
    assert_eq!(
        git(&root, &["log", "-1", "--format=%B", "HEAD~1^"]).trim(),
        "second\n\nWith a body"
    );
    assert_eq!(author("HEAD~1^"), author_before);
    assert_eq!(parents("HEAD"), 2);
    assert_eq!(log.id("HEAD^2"), side);
    assert_eq!(log.id("HEAD^{tree}"), tree);
    assert_eq!(git(&root, &["status", "--porcelain"]), status);
    assert_eq!(git(&root, &["branch", "--show-current"]).trim(), "main");
    log.settle(cx).await;

    change_message(&log, log.id("HEAD"), "the merge", cx).await;
    wait_until("the message of the merge", cx, |_| {
        git(&root, &["log", "-1", "--format=%s"]).trim() == "the merge"
    })
    .await;
    assert_eq!(parents("HEAD"), 2);
    assert_eq!(git(&root, &["status", "--porcelain"]), status);
}
