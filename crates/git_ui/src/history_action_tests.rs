//! Patches, old files and rewrites of several commits with real files and the real Git.

use crate::{
    branch_operations::CreatePatchDialog,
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
