//! Patches, old files and rewrites of several commits with real files and the real Git.

use crate::{
    branch_operations::CreatePatchDialog,
    commit_operation_tests::{Log, three_files},
    shelf_tests::{click, git, wait_until},
};
use gpui::{ClipboardItem, TestAppContext};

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
