//! The Push dialog with real repositories and the real Git.

use crate::{
    commit_operation_tests::{commit, push},
    push_dialog::{PushDialog, PushRejectedDialog, Recovery, describe_push, suggest_targets},
    shelf_tests::{Fixture, git, open_prepared, wait_until},
};
use gpui::{Entity, TestAppContext, VisualTestContext};
use std::path::{Path, PathBuf};

pub(crate) async fn push_dialog(
    fixture: &Fixture,
    cx: &mut VisualTestContext,
) -> Entity<PushDialog> {
    let dialog = fixture.modal::<PushDialog>(cx).await;
    wait_until("the outgoing commits", cx, |cx| {
        dialog.read_with(cx, |dialog, _| dialog.is_loaded())
    })
    .await;
    dialog
}

pub(crate) async fn confirm_push(fixture: &Fixture, cx: &mut VisualTestContext) {
    let dialog = push_dialog(fixture, cx).await;
    confirm(&dialog, cx);
}

fn confirm(dialog: &Entity<PushDialog>, cx: &mut VisualTestContext) {
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.confirm(&menu::Confirm, window, cx)
    });
    cx.run_until_parked();
}

async fn open(
    prepare: impl FnOnce(&Path),
    cx: &mut TestAppContext,
) -> (Fixture, VisualTestContext) {
    let (fixture, mut cx) = open_prepared(prepare, cx).await;
    wait_until("the branch", &mut cx, |cx| {
        fixture.project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .is_some_and(|repository| repository.read(cx).branch.is_some())
        })
    })
    .await;
    (fixture, cx)
}

fn remote_of(root: &Path) -> PathBuf {
    root.parent().unwrap().join("remote.git")
}

fn subjects(repository: &Path, branch: &str) -> String {
    git(repository, &["log", "--format=%s", branch])
}

/// Someone else commits to `branch` of the remote.
fn push_from_elsewhere(root: &Path, branch: &str, file: &str) {
    let other = root.parent().unwrap().join(format!("other-{file}"));
    let remote = remote_of(root);
    git(
        root,
        &[
            "clone",
            "-q",
            "-b",
            branch,
            remote.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    git(&other, &["config", "user.name", "Other"]);
    git(&other, &["config", "user.email", "other@example.com"]);
    git(&other, &["config", "commit.gpgsign", "false"]);
    commit(&other, file, "theirs\n", "theirs");
    git(&other, &["push", "-q"]);
}

fn two_commits_ahead(root: &Path) {
    commit(root, "base", "base\n", "base");
    push(root, "main");
    commit(root, "one", "one\n", "one");
    commit(root, "two", "two\n", "two");
}

#[gpui::test]
async fn the_dialog_lists_what_is_pushed_and_pushes_it(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(two_commits_ahead, cx).await;
    let cx = &mut cx;
    cx.dispatch_action(::git::Push);
    let dialog = push_dialog(&fixture, cx).await;
    dialog.read_with(cx, |dialog, cx| {
        let (title, repositories) = dialog.summary(cx);
        assert_eq!(title, "Push Commits to origin/main");
        assert_eq!(
            repositories,
            [(true, vec!["two".to_string(), "one".to_string()])]
        );
    });
    wait_until("the files", cx, |cx| {
        dialog.read_with(cx, |dialog, _| dialog.file_paths() == ["one", "two"])
    })
    .await;
    dialog.update_in(cx, |dialog, window, cx| dialog.select_commit(1, window, cx));
    wait_until("the files of one commit", cx, |cx| {
        dialog.read_with(cx, |dialog, _| dialog.file_paths() == ["one"])
    })
    .await;

    confirm(&dialog, cx);
    fixture
        .wait_for_message("Pushed 2 commits to origin/main", cx)
        .await;
    assert_eq!(
        subjects(&remote_of(&fixture.root), "main"),
        "two\none\nbase\n"
    );
}

#[gpui::test]
async fn another_target_creates_a_branch(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(two_commits_ahead, cx).await;
    let cx = &mut cx;
    cx.dispatch_action(::git::Push);
    let dialog = push_dialog(&fixture, cx).await;
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.set_target("topic", window, cx)
    });
    cx.run_until_parked();
    wait_until("the commits for the new branch", cx, |cx| {
        dialog.read_with(cx, |dialog, cx| {
            dialog.is_loaded() && dialog.summary(cx).0 == "Push Commits to origin/topic"
        })
    })
    .await;
    confirm(&dialog, cx);
    fixture
        .wait_for_message("Pushed to new branch origin/topic", cx)
        .await;
    let remote = remote_of(&fixture.root);
    assert_eq!(subjects(&remote, "topic"), "two\none\nbase\n");
    assert_eq!(subjects(&remote, "main"), "base\n");
    // The branch keeps pulling from where it did.
    assert_eq!(
        git(&fixture.root, &["config", "branch.main.merge"]).trim(),
        "refs/heads/main"
    );
}

async fn rejected(fixture: &Fixture, cx: &mut VisualTestContext) -> Entity<PushRejectedDialog> {
    cx.dispatch_action(::git::Push);
    let dialog = push_dialog(fixture, cx).await;
    push_from_elsewhere(&fixture.root, "main", "theirs");
    confirm(&dialog, cx);
    fixture.modal::<PushRejectedDialog>(cx).await
}

#[gpui::test]
async fn a_rejected_push_is_rebased_and_tried_again(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(two_commits_ahead, cx).await;
    let cx = &mut cx;
    fixture.write("base", "not committed\n");
    let question = rejected(&fixture, cx).await;
    question.update(cx, |question, cx| question.choose(Recovery::Rebase, cx));
    let remote = remote_of(&fixture.root);
    wait_until("the second push", cx, |_| {
        subjects(&remote, "main") == "two\none\ntheirs\nbase\n"
    })
    .await;
    assert_eq!(fixture.read("base"), "not committed\n");
}

#[gpui::test]
async fn a_rejected_push_is_merged_or_left_alone(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(two_commits_ahead, cx).await;
    let cx = &mut cx;
    let remote = remote_of(&fixture.root);
    let question = rejected(&fixture, cx).await;
    // Nothing was fetched, so a force push would destroy commits that were never seen.
    question.update(cx, |question, cx| question.choose(Recovery::ForcePush, cx));
    cx.run_until_parked();
    cx.run_until_parked();
    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();
    assert!(!fixture.has_modal(cx), "the question stayed open");
    fixture.wait_for_message("push", cx).await;
    assert_eq!(subjects(&remote, "main"), "theirs\nbase\n");

    cx.dispatch_action(::git::Push);
    let dialog = push_dialog(&fixture, cx).await;
    confirm(&dialog, cx);
    let question = fixture.modal::<PushRejectedDialog>(cx).await;
    question.update(cx, |question, cx| question.choose(Recovery::Merge, cx));
    wait_until("the push of the merge", cx, |_| {
        subjects(&remote, "main").starts_with("Merge ")
    })
    .await;
    assert!(subjects(&remote, "main").contains("theirs"));
}

/// A branch `topic` that was rewritten after it had been pushed.
fn rewritten_topic(root: &Path) {
    commit(root, "base", "base\n", "base");
    push(root, "main");
    git(root, &["checkout", "-q", "-b", "topic"]);
    commit(root, "file", "first\n", "first");
    git(root, &["push", "-q", "-u", "origin", "topic"]);
    git(root, &["commit", "-q", "--amend", "-m", "rewritten"]);
}

#[gpui::test]
async fn a_force_push_asks_and_replaces_the_branch(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(rewritten_topic, cx).await;
    let cx = &mut cx;
    let remote = remote_of(&fixture.root);
    cx.dispatch_action(::git::ForcePush);
    let dialog = push_dialog(&fixture, cx).await;
    confirm(&dialog, cx);
    assert_eq!(subjects(&remote, "topic"), "first\nbase\n");
    // The second press answers the question.
    confirm(&dialog, cx);
    fixture
        .wait_for_message("Force pushed to origin/topic", cx)
        .await;
    assert_eq!(subjects(&remote, "topic"), "rewritten\nbase\n");
}

#[gpui::test]
async fn a_force_push_keeps_commits_that_arrived_since(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(rewritten_topic, cx).await;
    let cx = &mut cx;
    let remote = remote_of(&fixture.root);
    cx.dispatch_action(::git::ForcePush);
    let dialog = push_dialog(&fixture, cx).await;
    push_from_elsewhere(&fixture.root, "topic", "theirs");
    confirm(&dialog, cx);
    confirm(&dialog, cx);
    fixture.wait_for_message("push", cx).await;
    assert_eq!(subjects(&remote, "topic"), "theirs\nfirst\nbase\n");
}

#[gpui::test]
async fn a_force_push_after_a_rejection_keeps_commits_fetched_since(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(rewritten_topic, cx).await;
    let cx = &mut cx;
    let remote = remote_of(&fixture.root);
    cx.dispatch_action(::git::Push);
    confirm_push(&fixture, cx).await;
    let question = fixture.modal::<PushRejectedDialog>(cx).await;
    push_from_elsewhere(&fixture.root, "topic", "theirs");
    git(&fixture.root, &["fetch", "-q"]);
    question.update(cx, |question, cx| question.choose(Recovery::ForcePush, cx));
    fixture.wait_for_message("push", cx).await;
    assert_eq!(subjects(&remote, "topic"), "theirs\nfirst\nbase\n");
}

#[gpui::test]
async fn a_protected_branch_is_not_forced(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(two_commits_ahead, cx).await;
    let cx = &mut cx;
    cx.dispatch_action(::git::ForcePush);
    let dialog = push_dialog(&fixture, cx).await;
    dialog.read_with(cx, |dialog, cx| assert!(!dialog.can_force_push(cx)));
}

#[gpui::test]
async fn a_push_that_a_hook_refuses_is_reported(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(
        |root| {
            two_commits_ahead(root);
            // A global hooks path of the user would hide the hook of the remote.
            git(&remote_of(root), &["config", "core.hooksPath", "hooks"]);
            let hook = remote_of(root).join("hooks/pre-receive");
            std::fs::write(&hook, "#!/bin/sh\necho refused >&2\nexit 1\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    cx.dispatch_action(::git::Push);
    confirm_push(&fixture, cx).await;
    fixture.wait_for_message("push", cx).await;
    assert!(fixture.workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<PushRejectedDialog>(cx).is_none()
    }));
    assert_eq!(subjects(&remote_of(&fixture.root), "main"), "base\n");
}

#[gpui::test]
async fn several_repositories_are_pushed_at_once(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open(
        |root| {
            commit(root, "base", "base\n", "base");
            push(root, "main");
            commit(root, "one", "one\n", "one");
            let nested = root.join("nested");
            std::fs::create_dir(&nested).unwrap();
            git(&nested, &["init", "-q", "-b", "main"]);
            git(&nested, &["config", "user.name", "Test"]);
            git(&nested, &["config", "user.email", "test@example.com"]);
            git(&nested, &["config", "commit.gpgsign", "false"]);
            commit(&nested, "inner", "inner\n", "inner base");
            let remote = root.parent().unwrap().join("nested.git");
            let remote = remote.to_str().unwrap();
            git(&nested, &["init", "-q", "--bare", "-b", "main", remote]);
            git(&nested, &["remote", "add", "origin", remote]);
            git(&nested, &["push", "-q", "-u", "origin", "main"]);
            commit(&nested, "inner", "changed\n", "inner change");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    wait_until("both repositories", cx, |cx| {
        fixture.project.read_with(cx, |project, cx| {
            project.git_store().read(cx).repositories().len() == 2
        })
    })
    .await;
    cx.dispatch_action(::git::Push);
    let dialog = push_dialog(&fixture, cx).await;
    dialog.read_with(cx, |dialog, cx| {
        let (title, repositories) = dialog.summary(cx);
        assert_eq!(title, "Push Commits");
        assert_eq!(
            repositories,
            [
                (true, vec!["one".to_string()]),
                (true, vec!["inner change".to_string()])
            ]
        );
    });
    confirm(&dialog, cx);
    let nested = fixture.root.parent().unwrap().join("nested.git");
    wait_until("both pushes", cx, |_| {
        subjects(&remote_of(&fixture.root), "main") == "one\nbase\n"
            && subjects(&nested, "main") == "inner change\ninner base\n"
    })
    .await;
}

#[test]
fn target_branches_are_suggested() {
    let branches = [
        "origin/main",
        "origin/feature/main",
        "other/mine",
        "origin/dev",
    ]
    .map(str::to_string);
    let recent = [("origin".to_string(), "release".to_string())];
    let names = |typed| {
        suggest_targets(&branches, "origin", typed, &recent)
            .into_iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>()
    };
    assert_eq!(names("origin/ma"), ["main", "feature/main"]);
    assert_eq!(names(""), ["release", "main", "feature/main", "dev"]);
    assert_eq!(names("none"), [] as [&str; 0]);
}

#[test]
fn a_push_is_described() {
    assert_eq!(
        describe_push("Everything up-to-date\n", "origin", 0),
        ["Everything is up to date"]
    );
    assert_eq!(
        describe_push(
            "   1a..2b  main -> main\n * [new tag]         v1 -> v1\n * [new tag]         v2 -> v2\n",
            "origin",
            1
        ),
        ["Pushed 1 commit to origin/main", "Pushed 2 tags to origin"]
    );
}
