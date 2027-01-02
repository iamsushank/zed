//! The dialogs of stashes, of checkouts that local changes are in the way of, and of worktrees.

use crate::shelf_tests::{Fixture, git, open, open_prepared, wait_until};
use crate::stash_dialog::{StashDialog, UnstashDialog, branch_name_error};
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
