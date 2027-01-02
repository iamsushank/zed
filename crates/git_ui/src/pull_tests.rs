//! Update Project, Pull, Merge, Rebase and Manage Remotes with real repositories and a bare one as
//! the remote.

use crate::{
    shelf_tests::{Fixture, git, git_fails, open_prepared, wait_until},
    update_dialog::UpdateDialog,
};
use ::git::Pull;
use fs::Fs as _;
use gpui::{TestAppContext, UpdateGlobal as _, VisualTestContext};
use merge_editor::ConflictsDialog;
use std::{path::Path, sync::Arc};

fn write(root: &Path, path: &str, content: &str) {
    std::fs::write(root.join(path), content).unwrap();
}

fn commit(root: &Path, path: &str, content: &str, message: &str) {
    write(root, path, content);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
}

/// `main` tracks `origin/main`, which has the further commit "theirs" that changes `both`.
fn prepare_behind(root: &Path) {
    let parent = root.parent().unwrap();
    git(
        parent,
        &["init", "-q", "--bare", "-b", "main", "remote.git"],
    );
    write(root, "mine", "one\n");
    commit(root, "both", "one\n", "one");
    git(root, &["remote", "add", "origin", "../remote.git"]);
    git(root, &["push", "-q", "-u", "origin", "main"]);

    git(parent, &["clone", "-q", "remote.git", "other"]);
    let other = parent.join("other");
    git(&other, &["config", "user.name", "Other"]);
    git(&other, &["config", "user.email", "other@example.com"]);
    commit(&other, "both", "theirs\n", "theirs");
    git(&other, &["push", "-q"]);
}

fn log(root: &Path) -> String {
    git(root, &["log", "--format=%s"])
        .trim_end()
        .replace('\n', " ")
}

async fn open_repository(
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

#[gpui::test]
async fn update_merges_and_keeps_the_local_changes(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(
        |root| {
            prepare_behind(root);
            commit(root, "own", "own\n", "own");
            write(root, "mine", "uncommitted\n");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    cx.dispatch_action(Pull);
    let dialog = fixture.modal::<UpdateDialog>(cx).await;
    dialog.read_with(cx, |dialog, cx| {
        assert_eq!(dialog.hint(cx), "Update main from origin/main");
        assert!(!dialog.is_rebase);
        assert!(!dialog.hides_dialog);
    });
    cx.dispatch_action(menu::Confirm);
    fixture
        .wait_for_message("1 file updated in 2 commits", cx)
        .await;
    assert_eq!(fixture.read("both"), "theirs\n");
    assert_eq!(fixture.read("mine"), "uncommitted\n");
    assert_eq!(git(&fixture.root, &["stash", "list"]), "");
    assert_eq!(
        git(&fixture.root, &["rev-list", "--count", "--merges", "HEAD"]),
        "1\n"
    );

    cx.dispatch_action(Pull);
    fixture.modal::<UpdateDialog>(cx).await;
    cx.dispatch_action(menu::Confirm);
    fixture
        .wait_for_message("All files are up-to-date", cx)
        .await;
}

#[gpui::test]
async fn update_rebases_and_remembers_it(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(
        |root| {
            prepare_behind(root);
            commit(root, "own", "own\n", "own");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    let settings = fs::FakeFs::new(cx.executor());
    cx.dispatch_action(Pull);
    let dialog = fixture.modal::<UpdateDialog>(cx).await;
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.fs = settings.clone() as Arc<dyn fs::Fs>;
        dialog.is_rebase = true;
        dialog.hides_dialog = true;
        dialog.confirm(&menu::Confirm, window, cx);
    });
    fixture
        .wait_for_message("1 file updated in 2 commits", cx)
        .await;
    assert_eq!(log(&fixture.root), "own theirs one");
    wait_until("the settings", cx, |cx| {
        cx.run_until_parked();
        futures::executor::block_on(settings.load(paths::settings_file())).is_ok_and(|content| {
            content.contains("\"update_method\": \"rebase\"")
                && content.contains("\"show_update_options\": false")
        })
    })
    .await;
}

#[gpui::test]
async fn update_without_the_dialog_uses_the_remembered_method(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(
        |root| {
            prepare_behind(root);
            commit(root, "own", "own\n", "own");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    cx.update(|_, cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                let git_panel = content.git_panel.get_or_insert_default();
                git_panel.update_method = Some(settings::GitUpdateMethod::Rebase);
                git_panel.show_update_options = Some(false);
            });
        });
    });
    cx.dispatch_action(Pull);
    fixture
        .wait_for_message("1 file updated in 2 commits", cx)
        .await;
    assert!(!fixture.has_modal(cx));
    assert_eq!(log(&fixture.root), "own theirs one");
}

#[gpui::test]
async fn update_that_conflicts_shows_the_conflicts(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(
        |root| {
            prepare_behind(root);
            commit(root, "both", "ours\n", "ours");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    cx.dispatch_action(Pull);
    fixture.modal::<UpdateDialog>(cx).await;
    cx.dispatch_action(menu::Confirm);
    fixture.modal::<ConflictsDialog>(cx).await;
    assert!(fixture.read("both").contains("<<<<<<<"));
}

#[gpui::test]
async fn local_changes_that_cannot_be_restored_stay_in_a_stash(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(
        |root| {
            prepare_behind(root);
            write(root, "both", "uncommitted\n");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    cx.dispatch_action(Pull);
    fixture.modal::<UpdateDialog>(cx).await;
    cx.dispatch_action(menu::Confirm);
    fixture
        .wait_for_message("could not be restored without conflicts", cx)
        .await;
    assert!(git(&fixture.root, &["stash", "list"]).contains("autostash"));
    assert!(git(&fixture.root, &["stash", "show", "-p"]).contains("uncommitted"));
}

#[gpui::test]
async fn update_is_refused_during_a_merge_and_says_why_it_failed(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(
        |root| {
            prepare_behind(root);
            git(root, &["checkout", "-q", "-b", "side"]);
            commit(root, "own", "side\n", "side");
            git(root, &["checkout", "-q", "main"]);
            commit(root, "own", "main\n", "main");
            git_fails(root, &["merge", "side"]);
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    cx.dispatch_action(Pull);
    fixture.modal::<UpdateDialog>(cx).await;
    cx.dispatch_action(menu::Confirm);
    fixture
        .wait_for_message("Finish or abort the current git merge first", cx)
        .await;

    git(&fixture.root, &["merge", "--abort"]);
    git(
        &fixture.root,
        &["remote", "set-url", "origin", "../nowhere.git"],
    );
    cx.dispatch_action(Pull);
    fixture.modal::<UpdateDialog>(cx).await;
    cx.dispatch_action(menu::Confirm);
    fixture.wait_for_message("git pull failed", cx).await;
    assert_eq!(log(&fixture.root), "main one");
}
