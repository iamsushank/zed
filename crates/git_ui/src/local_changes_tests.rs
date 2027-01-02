//! The dialogs of stashes, of checkouts that local changes are in the way of, and of worktrees.

use crate::branch_operations::{BranchOperations, NamedRevision};
use crate::shelf_tests::{Fixture, git, open, open_prepared, wait_until};
use crate::smart_checkout::LocalChangesDialog;
use crate::stash_dialog::{StashDialog, UnstashDialog, branch_name_error};
use crate::worktree_dialog::NewWorktreeDialog;
use git::local_changes::{LocalChangesRequest, SwitchMode};
use git::repository::Remote;
use gpui::{TestAppContext, VisualTestContext};

async fn show_stash_dialog(
    fixture: &Fixture,
    cx: &mut VisualTestContext,
) -> gpui::Entity<StashDialog> {
    fixture.workspace.update_in(cx, StashDialog::show);
    fixture.modal::<StashDialog>(cx).await
}

async fn show_unstash_dialog(
    fixture: &Fixture,
    stashes: usize,
    cx: &mut VisualTestContext,
) -> gpui::Entity<UnstashDialog> {
    fixture.workspace.update_in(cx, UnstashDialog::show);
    let dialog = fixture.modal::<UnstashDialog>(cx).await;
    wait_until("the stashes", cx, |cx| {
        dialog.read_with(cx, |dialog, cx| dialog.stashes(cx).len() == stashes)
    })
    .await;
    dialog
}

fn stash_list(fixture: &Fixture) -> Vec<String> {
    git(&fixture.root, &["stash", "list", "--format=%gs"])
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn names_of_new_branches() {
    let branches = || {
        [
            ("main", false),
            ("topic/one", false),
            ("origin/other", true),
        ]
        .into_iter()
    };
    assert_eq!(branch_name_error("topic/two", branches()), None);
    assert!(branch_name_error("main", branches()).is_some());
    assert!(branch_name_error("origin/other", branches()).is_some());
    assert!(branch_name_error("topic", branches()).is_some());
    assert!(branch_name_error("main/more", branches()).is_some());
    for invalid in ["HEAD", "a b", "a..b", "-a", "a/", ".a", "a.lock", "@"] {
        assert!(
            branch_name_error(invalid, branches()).is_some(),
            "{invalid}"
        );
    }
}

#[gpui::test]
async fn stashing_keeps_the_index_and_takes_untracked_files_if_asked(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(
        &[("a", "one\n"), ("b", "one\n")],
        &[("a", "staged\n"), ("b", "changed\n"), ("new", "new\n")],
        cx,
    )
    .await;
    let cx = &mut cx;
    git(&fixture.root, &["add", "a"]);

    let dialog = show_stash_dialog(&fixture, cx).await;
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.message_editor.update(cx, |editor, cx| {
            editor.set_text("my work", window, cx);
        });
        dialog.keep_index = true;
        dialog.confirm(window, cx);
    });
    fixture.wait_for_message("Changes stashed", cx).await;

    assert_eq!(stash_list(&fixture), ["On main: my work"]);
    assert_eq!(fixture.read("a"), "staged\n");
    assert_eq!(fixture.read("b"), "one\n");
    assert_eq!(fixture.read("new"), "new\n");
}

#[gpui::test]
async fn stashing_nothing_is_refused(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(&[("a", "one\n")], &[], cx).await;
    let cx = &mut cx;
    let dialog = show_stash_dialog(&fixture, cx).await;
    dialog.update_in(cx, |dialog, window, cx| dialog.confirm(window, cx));
    fixture
        .wait_for_message("No local changes to save", cx)
        .await;
    assert_eq!(stash_list(&fixture), Vec::<String>::new());
}

fn two_stashes(root: &std::path::Path) {
    std::fs::write(root.join("a"), "one\n").unwrap();
    git(root, &["add", "a"]);
    git(root, &["commit", "-q", "-m", "one"]);
    for content in ["older\n", "newer\n"] {
        std::fs::write(root.join("a"), content).unwrap();
        git(root, &["stash", "push", "-q", "-m", content.trim()]);
    }
}

#[gpui::test]
async fn unstashing_applies_pops_and_drops(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(two_stashes, cx).await;
    let cx = &mut cx;

    let dialog = show_unstash_dialog(&fixture, 2, cx).await;
    dialog.update_in(cx, |dialog, window, cx| dialog.confirm(window, cx));
    fixture.wait_for_message("Applied stash@{0}", cx).await;
    assert_eq!(fixture.read("a"), "newer\n");
    assert_eq!(stash_list(&fixture).len(), 2);

    git(&fixture.root, &["checkout", "-q", "a"]);
    let dialog = show_unstash_dialog(&fixture, 2, cx).await;
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.pop = true;
        dialog.confirm(window, cx);
    });
    fixture.wait_for_message("Unstashed stash@{0}", cx).await;
    assert_eq!(stash_list(&fixture), ["On main: older"]);

    git(&fixture.root, &["checkout", "-q", "a"]);
    let dialog = show_unstash_dialog(&fixture, 1, cx).await;
    dialog.update_in(cx, |dialog, window, cx| dialog.drop_stash(window, cx));
    cx.run_until_parked();
    cx.simulate_prompt_answer("Drop");
    fixture.wait_for_message("Dropped stash@{0}", cx).await;
    assert_eq!(stash_list(&fixture), Vec::<String>::new());
}

#[gpui::test]
async fn unstashing_as_a_new_branch(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(two_stashes, cx).await;
    let cx = &mut cx;
    let dialog = show_unstash_dialog(&fixture, 2, cx).await;
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.branch_editor.update(cx, |editor, cx| {
            editor.set_text("from-stash", window, cx);
        });
        dialog.confirm(window, cx);
    });
    fixture.wait_for_message("on branch from-stash", cx).await;
    assert_eq!(
        git(&fixture.root, &["branch", "--show-current"]),
        "from-stash\n"
    );
    assert_eq!(fixture.read("a"), "newer\n");
    assert_eq!(stash_list(&fixture), ["On main: older"]);
}

#[gpui::test]
async fn a_stash_that_cannot_be_restored_is_kept(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(two_stashes, cx).await;
    let cx = &mut cx;
    fixture.write("a", "in the way\n");
    let dialog = show_unstash_dialog(&fixture, 2, cx).await;
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.pop = true;
        dialog.confirm(window, cx);
    });
    wait_until("the failure", cx, |cx| !fixture.messages(cx).is_empty()).await;
    assert_eq!(fixture.read("a"), "in the way\n");
    assert_eq!(stash_list(&fixture).len(), 2);
}

/// `main` with a local change of `a` that the branch `other` changes too.
fn change_in_the_way(root: &std::path::Path) {
    std::fs::write(root.join("a"), "1\n2\n3\n4\n5\n").unwrap();
    git(root, &["add", "a"]);
    git(root, &["commit", "-q", "-m", "one"]);
    git(root, &["checkout", "-q", "-b", "other"]);
    std::fs::write(root.join("a"), "other\n2\n3\n4\n5\n").unwrap();
    git(root, &["commit", "-q", "-am", "other"]);
    git(root, &["checkout", "-q", "main"]);
}

async fn check_out(
    fixture: &Fixture,
    name: &str,
    cx: &mut VisualTestContext,
) -> gpui::Entity<LocalChangesDialog> {
    let repository = fixture
        .project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .unwrap();
    let operations = BranchOperations {
        workspace: fixture.workspace.downgrade(),
        repository,
    };
    cx.update(|window, cx| operations.checkout_local_branch(name.to_string(), window, cx));
    fixture.modal::<LocalChangesDialog>(cx).await
}

fn current_branch(fixture: &Fixture) -> String {
    git(&fixture.root, &["branch", "--show-current"])
        .trim()
        .to_string()
}

#[gpui::test]
async fn smart_checkout_brings_the_changes_along(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(change_in_the_way, cx).await;
    let cx = &mut cx;
    fixture.write("a", "1\n2\n3\n4\nmine\n");

    let dialog = check_out(&fixture, "other", cx).await;
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.files.clone()),
        ["a"]
    );
    dialog.update_in(cx, |dialog, _, cx| dialog.choose(SwitchMode::Smart, cx));
    fixture.wait_for_message("Checked out other", cx).await;

    assert_eq!(current_branch(&fixture), "other");
    assert_eq!(fixture.read("a"), "other\n2\n3\n4\nmine\n");
    assert_eq!(stash_list(&fixture), Vec::<String>::new());
}

#[gpui::test]
async fn smart_checkout_with_conflicts_keeps_the_stash(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(change_in_the_way, cx).await;
    let cx = &mut cx;
    fixture.write("a", "mine\n2\n3\n4\n5\n");

    let dialog = check_out(&fixture, "other", cx).await;
    dialog.update_in(cx, |dialog, _, cx| dialog.choose(SwitchMode::Smart, cx));
    fixture.wait_for_message("kept in the stash", cx).await;

    assert_eq!(current_branch(&fixture), "other");
    assert!(fixture.read("a").contains("mine"));
    assert_eq!(stash_list(&fixture).len(), 1);
}

#[gpui::test]
async fn force_checkout_discards_and_cancel_does_nothing(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(change_in_the_way, cx).await;
    let cx = &mut cx;
    fixture.write("a", "mine\n");

    let dialog = check_out(&fixture, "other", cx).await;
    dialog.update_in(cx, |_, window, cx| {
        window.dispatch_action(Box::new(menu::Cancel), cx)
    });
    wait_until("the dialog to close", cx, |cx| !fixture.has_modal(cx)).await;
    assert_eq!(current_branch(&fixture), "main");
    assert_eq!(fixture.read("a"), "mine\n");

    let dialog = check_out(&fixture, "other", cx).await;
    dialog.update_in(cx, |dialog, _, cx| dialog.choose(SwitchMode::Force, cx));
    fixture.wait_for_message("Checked out other", cx).await;
    assert_eq!(current_branch(&fixture), "other");
    assert_eq!(fixture.read("a"), "other\n2\n3\n4\n5\n");
    assert_eq!(stash_list(&fixture), Vec::<String>::new());
}

#[gpui::test]
async fn an_untracked_file_in_the_way_is_named(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            change_in_the_way(root);
            git(root, &["checkout", "-q", "other"]);
            std::fs::write(root.join("b"), "theirs\n").unwrap();
            git(root, &["add", "b"]);
            git(root, &["commit", "-q", "-m", "b"]);
            git(root, &["checkout", "-q", "main"]);
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    fixture.write("b", "mine\n");
    let repository = fixture
        .project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .unwrap();
    let operations = BranchOperations {
        workspace: fixture.workspace.downgrade(),
        repository,
    };
    cx.update(|window, cx| operations.checkout_local_branch("other".into(), window, cx));
    wait_until("the question", cx, |cx| cx.has_pending_prompt()).await;
    let (message, detail) = cx.pending_prompt().unwrap();
    assert_eq!(message, "Untracked files prevent checkout");
    assert!(detail.contains("\nb\n"), "{detail}");
    cx.simulate_prompt_answer("OK");
    cx.run_until_parked();
    assert_eq!(current_branch(&fixture), "main");
    assert_eq!(fixture.read("b"), "mine\n");
}

#[gpui::test]
async fn a_deleted_branch_can_be_restored(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            change_in_the_way(root);
            git(root, &["branch", "--set-upstream-to=main", "other"]);
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    let tip = git(&fixture.root, &["rev-parse", "other"]);
    let repository = fixture
        .project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .unwrap();
    wait_until("the branches", cx, |cx| {
        repository.read_with(cx, |repository, _| repository.branch_list.len() == 2)
    })
    .await;
    let branch = repository.read_with(cx, |repository, _| {
        repository
            .branch_list
            .iter()
            .find(|branch| branch.name() == "other")
            .cloned()
            .unwrap()
    });
    git(&fixture.root, &["branch", "-q", "-D", "other"]);

    let request = LocalChangesRequest::RestoreBranch {
        name: "other".into(),
        tip: branch.most_recent_commit.unwrap().sha.to_string(),
        upstream: branch
            .upstream
            .map(|upstream| upstream.ref_name.to_string()),
    };
    let restore = |cx: &mut VisualTestContext| {
        repository.update(cx, |repository, _| {
            repository.local_changes(request.clone())
        })
    };
    restore(cx).await.unwrap().unwrap();
    assert_eq!(git(&fixture.root, &["rev-parse", "other"]), tip);
    assert_eq!(
        git(
            &fixture.root,
            &["rev-parse", "--abbrev-ref", "other@{upstream}"]
        ),
        "main\n"
    );
    // A branch of that name exists again, and stays as it is.
    assert!(restore(cx).await.unwrap().is_err());
}

#[gpui::test]
async fn a_tag_is_deleted_on_the_remote_unless_it_moved_there(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            change_in_the_way(root);
            let remote = root.with_file_name("remote.git");
            git(root, &["init", "-q", "--bare", remote.to_str().unwrap()]);
            git(root, &["remote", "add", "origin", remote.to_str().unwrap()]);
            git(root, &["tag", "same"]);
            git(root, &["tag", "moved"]);
            git(root, &["push", "-q", "origin", "same", "moved"]);
            git(
                root,
                &["push", "-q", "--force", "origin", "other:refs/tags/moved"],
            );
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    let remote = fixture.root.with_file_name("remote.git");
    let repository = fixture
        .project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .unwrap();
    let operations = BranchOperations {
        workspace: fixture.workspace.downgrade(),
        repository,
    };
    let delete = |tag: &str, cx: &mut VisualTestContext| {
        let target = git(&fixture.root, &["rev-parse", tag]).trim().to_string();
        let remotes = vec![Remote {
            name: "origin".into(),
        }];
        cx.update(|window, cx| {
            operations.delete_tag_on_remotes(tag.to_string(), target, remotes, window, cx)
        });
    };
    delete("same", cx);
    fixture.wait_for_message("Deleted tag same", cx).await;
    assert_eq!(git(&remote, &["tag", "--list"]), "moved\n");

    delete("moved", cx);
    fixture.wait_for_message("push --delete moved", cx).await;
    assert_eq!(git(&remote, &["tag", "--list"]), "moved\n");
}

async fn new_worktree(
    fixture: &Fixture,
    source: &str,
    cx: &mut VisualTestContext,
) -> gpui::Entity<NewWorktreeDialog> {
    let repository = fixture
        .project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .unwrap();
    wait_until("the branches", cx, |cx| {
        repository.read_with(cx, |repository, _| repository.branch_list.len() == 2)
    })
    .await;
    fixture.workspace.update_in(cx, |workspace, window, cx| {
        let source = Some(source.to_string().into());
        NewWorktreeDialog::show(workspace, repository, source, window, cx)
    });
    let dialog = fixture.modal::<NewWorktreeDialog>(cx).await;
    wait_until("the sources", cx, |cx| {
        dialog.read_with(cx, |dialog, cx| {
            dialog
                .creation(cx)
                .err()
                .is_none_or(|error| error != "Choose what to check out")
        })
    })
    .await;
    dialog
}

#[gpui::test]
async fn a_new_worktree_of_a_branch_gets_the_local_files(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            change_in_the_way(root);
            std::fs::write(root.join(".gitignore"), "local/\n").unwrap();
            std::fs::write(root.join(".worktreeinclude"), "local/\n").unwrap();
            std::fs::create_dir(root.join("local")).unwrap();
            std::fs::write(root.join("local/settings"), "mine\n").unwrap();
        },
        cx,
    )
    .await;
    let cx = &mut cx;

    let dialog = new_worktree(&fixture, "refs/heads/other", cx).await;
    let path = dialog.read_with(cx, |dialog, cx| dialog.creation(cx).ok().unwrap().path);
    assert_eq!(path, fixture.root.with_file_name("repo-other"));
    dialog.update_in(cx, |dialog, window, cx| dialog.create(false, window, cx));
    fixture.wait_for_message("Created worktree at", cx).await;
    assert_eq!(git(&path, &["branch", "--show-current"]), "other\n");
    assert_eq!(
        std::fs::read_to_string(path.join("local/settings")).unwrap(),
        "mine\n"
    );
}

#[gpui::test]
async fn a_checked_out_branch_needs_a_new_one(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(change_in_the_way, cx).await;
    let cx = &mut cx;

    let dialog = new_worktree(&fixture, "refs/heads/main", cx).await;
    wait_until("the worktrees", cx, |cx| {
        dialog.read_with(cx, |dialog, cx| {
            dialog
                .creation(cx)
                .ok()
                .is_some_and(|creation| creation.path.ends_with("repo-main-wt"))
        })
    })
    .await;
    dialog.update_in(cx, |dialog, _, cx| {
        dialog.creates_branch = Some(false);
        let error = dialog.creation(cx).err().unwrap();
        assert!(error.contains("already checked out"), "{error}");
        dialog.creates_branch = Some(true);
    });
    let path = dialog.read_with(cx, |dialog, cx| dialog.creation(cx).ok().unwrap().path);
    dialog.update_in(cx, |dialog, window, cx| dialog.create(false, window, cx));
    fixture.wait_for_message("Created worktree at", cx).await;
    assert_eq!(git(&path, &["branch", "--show-current"]), "main-wt\n");
}

#[gpui::test]
async fn a_worktree_that_git_refuses_leaves_the_dialog_open(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(change_in_the_way, cx).await;
    let cx = &mut cx;
    let target = fixture.root.with_file_name("repo-other");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("occupied"), "").unwrap();

    let dialog = new_worktree(&fixture, "refs/heads/other", cx).await;
    dialog.update_in(cx, |dialog, window, cx| dialog.create(false, window, cx));
    cx.run_until_parked();
    wait_until("the failure", cx, |cx| {
        dialog.read_with(cx, |dialog, _| dialog.has_failed())
    })
    .await;
    assert!(fixture.has_modal(cx));
    assert_eq!(
        std::fs::read_to_string(target.join("occupied")).unwrap(),
        ""
    );
}

#[gpui::test]
async fn smart_merge_keeps_the_local_changes(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(change_in_the_way, cx).await;
    let cx = &mut cx;
    fixture.write("a", "1\n2\n3\n4\nmine\n");
    let repository = fixture
        .project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .unwrap();
    wait_until("the current branch", cx, |cx| {
        repository.read_with(cx, |repository, _| repository.branch.is_some())
    })
    .await;
    let operations = BranchOperations {
        workspace: fixture.workspace.downgrade(),
        repository,
    };
    let other = NamedRevision {
        name: "other".into(),
        reference: "refs/heads/other".into(),
    };
    cx.update(|window, cx| operations.merge_into_current(other, window, cx));
    let dialog = fixture.modal::<LocalChangesDialog>(cx).await;
    dialog.update_in(cx, |dialog, _, cx| dialog.choose(SwitchMode::Smart, cx));
    fixture.wait_for_message("Merged other into main", cx).await;

    assert_eq!(fixture.read("a"), "other\n2\n3\n4\nmine\n");
    assert_eq!(stash_list(&fixture), Vec::<String>::new());
}

#[gpui::test]
async fn a_file_that_changed_on_disk_is_not_saved_over(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(&[("a", "one\n")], &[("b", "new\n")], cx).await;
    let cx = &mut cx;
    let buffer = fixture
        .project
        .update(cx, |project, cx| {
            project.open_local_buffer(fixture.root.join("a"), cx)
        })
        .await
        .unwrap();
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "unsaved\n")], None, cx)
    });
    fixture.write("a", "from elsewhere\n");
    wait_until("the conflict", cx, |cx| {
        buffer.read_with(cx, |buffer, _| buffer.has_conflict())
    })
    .await;

    let dialog = show_stash_dialog(&fixture, cx).await;
    dialog.update_in(cx, |dialog, window, cx| dialog.confirm(window, cx));
    fixture.wait_for_message("Changes stashed", cx).await;

    assert!(buffer.read_with(cx, |buffer, _| buffer.is_dirty()));
    assert_eq!(
        git(&fixture.root, &["show", "stash@{0}:a"]),
        "from elsewhere\n"
    );
}
