//! Patches, old files and rewrites of several commits with real files and the real Git.

use crate::{
    branch_operations::{CreatePatchDialog, MessageDialog},
    commit_operation_tests::{Log, commit, three_files},
    revision_browser::RevisionBrowser,
    shelf_tests::{click, git, wait_until},
};
use gpui::{ClipboardItem, TestAppContext, VisualTestContext};

#[gpui::test]
async fn a_patch_of_a_commit_is_copied(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(three_files, cx).await;
    let cx = &mut cx;
    for (reverse, mode) in [(false, "new file mode"), (true, "deleted file mode")] {
        cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
        log.choose(log.id("HEAD~1"), "Create Patch…", cx);
        let dialog = log.fixture.modal::<CreatePatchDialog>(cx).await;
        dialog.update(cx, |dialog, cx| {
            dialog.is_to_file = false;
            dialog.is_reversed = reverse;
            cx.notify();
        });
        cx.run_until_parked();
        click("dialog-button-create-patch", cx);
        wait_until("the patch", cx, |cx| {
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .is_some_and(|text| text.contains("diff --git a/two b/two") && text.contains(mode))
        })
        .await;
    }
    assert_eq!(log.subjects(), "three two one");
    assert_eq!(git(log.root(), &["status", "--porcelain"]), "");
}

#[gpui::test]
async fn old_files_are_shown(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(
        |root| {
            std::fs::create_dir(root.join("folder")).unwrap();
            commit(root, "folder/file", "old\n", "old");
            commit(root, "folder/file", "new\n", "new");
            commit(root, "later", "later\n", "later");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    log.choose(log.id("HEAD~2"), "Show Repository at Revision", cx);
    let browser = log.fixture.modal::<RevisionBrowser>(cx).await;
    wait_until("the files", cx, |cx| {
        browser.read_with(cx, |browser, _| browser.names() == ["folder"])
    })
    .await;
    browser.update_in(cx, |browser, window, cx| {
        browser.search.update(cx, |search, cx| {
            search.set_text("fil", window, cx);
        });
    });
    cx.run_until_parked();
    browser.read_with(cx, |browser, _| assert_eq!(browser.names(), ["file"]));
    cx.dispatch_action(menu::SelectNext);
    cx.run_until_parked();
    cx.dispatch_action(menu::Confirm);
    wait_until("the file", cx, |cx| {
        log.fixture.workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item_as::<editor::Editor>(cx)
                .is_some_and(|editor| {
                    let editor = editor.read(cx);
                    editor.text(cx) == "old\n" && editor.read_only(cx)
                })
        })
    })
    .await;
    assert_eq!(git(log.root(), &["status", "--porcelain"]), "");
}

/// Chooses Fixup… or Squash Into… on the second commit, and then commits what is staged with the
/// button that joins it to that commit.
async fn join_staged_changes(log: &Log, entry: &str, message: &str, cx: &mut VisualTestContext) {
    log.fixture.write("one", "changed\n");
    log.fixture.write("two", "fixed\n");
    git(log.root(), &["add", "two"]);
    wait_until("the changes", cx, |cx| {
        log.fixture.changed_files(cx).len() == 2
    })
    .await;
    log.choose(log.id("HEAD~1"), entry, cx);
    wait_until("the message", cx, |cx| {
        log.fixture.panel.read_with(cx, |panel, cx| {
            panel.commit_message_buffer(cx).read(cx).text() == message
        })
    })
    .await;
    wait_until("the button", cx, |cx| {
        cx.debug_bounds("git-panel-commit-and-rebase").is_some()
    })
    .await;
    click("git-panel-commit-and-rebase", cx);
    log.fixture.wait_for_message("Rebase finished", cx).await;
    assert_eq!(log.subjects(), "three two one");
    assert_eq!(git(log.root(), &["show", "HEAD~1:two"]), "fixed\n");
    assert_eq!(git(log.root(), &["status", "--porcelain"]), " M one\n");
    assert_eq!(log.fixture.read("one"), "changed\n");
}

#[gpui::test]
async fn staged_changes_fix_an_older_commit(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(three_files, cx).await;
    let cx = &mut cx;
    join_staged_changes(&log, "Fixup…", "fixup! two", cx).await;
    assert_eq!(
        git(log.root(), &["log", "-1", "--format=%B", "HEAD~1"]).trim(),
        "two"
    );
}

#[gpui::test]
async fn staged_changes_are_squashed_into_an_older_commit(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(three_files, cx).await;
    let cx = &mut cx;
    join_staged_changes(&log, "Squash Into…", "squash! two", cx).await;
    let message = git(log.root(), &["log", "-1", "--format=%B", "HEAD~1"]);
    assert!(message.starts_with("two"), "{message}");
}

/// Selects the commit with the first revision, adds the others and chooses `entry` in the menu.
fn choose_for_several(
    log: &Log,
    revisions: &[&str],
    entry: &'static str,
    cx: &mut VisualTestContext,
) {
    let mut shift = gpui::Modifiers::none();
    for (index, revision) in revisions.iter().enumerate() {
        let commit = log.id(revision);
        log.graph.update_in(cx, |graph, window, cx| {
            graph.click_commit(commit, shift, window, cx);
        });
        if index == 0 {
            shift = cx.update(|_, cx| gpui::Modifiers::secondary_key(cx));
        }
    }
    cx.run_until_parked();
    log.choose(log.id(revisions[0]), entry, cx);
}

fn four_files(root: &std::path::Path) {
    three_files(root);
    commit(root, "four", "four\n", "four");
}

#[gpui::test]
async fn several_commits_are_selected_with_the_mouse(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(four_files, cx).await;
    let cx = &mut cx;
    let ids = ["HEAD", "HEAD~1", "HEAD~2", "HEAD~3"].map(|revision| log.id(revision));
    let click_commit = |index: usize, modifiers, cx: &mut VisualTestContext| {
        log.graph.update_in(cx, |graph, window, cx| {
            graph.click_commit(ids[index], modifiers, window, cx);
            graph.selected_commit_ids()
        })
    };
    let plain = gpui::Modifiers::none();
    let shift = gpui::Modifiers::shift();
    let secondary = cx.update(|_, cx| gpui::Modifiers::secondary_key(cx));
    assert_eq!(click_commit(1, plain, cx), [ids[1]]);
    assert_eq!(click_commit(3, shift, cx), [ids[1], ids[2], ids[3]]);
    assert_eq!(click_commit(2, secondary, cx), [ids[1], ids[3]]);
    assert_eq!(click_commit(1, secondary, cx), [ids[3]]);
    assert_eq!(click_commit(0, secondary, cx), [ids[0], ids[3]]);
    assert_eq!(click_commit(2, plain, cx), [ids[2]]);

    click_commit(0, shift, cx);
    cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
    log.choose(ids[1], "Copy Revision Number", cx);
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(format!("{} {} {}", ids[0], ids[1], ids[2]))
    );
    log.choose(ids[1], "Copy Commit Message", cx);
    wait_until("the messages", cx, |cx| {
        cx.read_from_clipboard().and_then(|item| item.text()) == Some("four\n\nthree\n\ntwo".into())
    })
    .await;
}

#[gpui::test]
async fn several_commits_are_dropped(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(four_files, cx).await;
    let cx = &mut cx;
    log.fixture.write("one", "changed\n");
    choose_for_several(&log, &["HEAD~2", "HEAD"], "Drop Commits", cx);
    log.answer("Their changes are removed.", "Cancel", cx).await;
    assert_eq!(log.subjects(), "four three two one");
    choose_for_several(&log, &["HEAD~2", "HEAD"], "Drop Commits", cx);
    log.answer("Their changes are removed.", "Drop", cx).await;
    log.fixture.wait_for_message("Dropped 2 commits", cx).await;
    assert_eq!(log.subjects(), "three one");
    assert_eq!(log.fixture.read("one"), "changed\n");
}

#[gpui::test]
async fn several_commits_are_squashed(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(four_files, cx).await;
    let cx = &mut cx;
    choose_for_several(&log, &["HEAD~2", "HEAD"], "Squash Commits…", cx);
    let dialog = log.fixture.modal::<MessageDialog>(cx).await;
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.message_editor.update(cx, |editor, cx| {
            assert_eq!(editor.text(cx), "two\n\n\nfour");
            editor.set_text("both", window, cx);
        });
    });
    cx.run_until_parked();
    click("dialog-button-edit-message", cx);
    log.fixture.wait_for_message("Squashed 2 commits", cx).await;
    assert_eq!(log.subjects(), "three both one");
}

#[gpui::test]
async fn several_commits_are_reverted_and_picked(cx: &mut TestAppContext) {
    let (log, mut cx) = Log::open(four_files, cx).await;
    let cx = &mut cx;
    choose_for_several(&log, &["HEAD", "HEAD~1"], "Revert Commit", cx);
    log.fixture.wait_for_message("Reverted 2 commits", cx).await;
    assert_eq!(
        log.subjects(),
        "Revert \"three\" Revert \"four\" four three two one"
    );
    log.settle(cx).await;
    choose_for_several(&log, &["HEAD~2", "HEAD~3"], "Cherry-Pick", cx);
    log.fixture
        .wait_for_message("Cherry-picked 2 commits", cx)
        .await;
    assert!(log.subjects().starts_with("four three Revert"));
}
