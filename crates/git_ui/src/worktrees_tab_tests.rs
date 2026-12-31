//! The Worktrees tab with real files and the real Git.

use crate::{
    git_tool_window::{ActivateWorktreesTab, GitToolWindow},
    shelf_tests::{Fixture, click, git, open_prepared, wait_until},
    worktrees_tab::WorktreesTab,
};
use gpui::{
    AppContext as _, Entity, Modifiers, MouseButton, TestAppContext, UpdateGlobal as _,
    VisualTestContext,
};
use std::path::{Path, PathBuf};
use workspace::OpenPathPromptResult;

fn sibling(root: &Path, name: &str) -> PathBuf {
    root.parent().unwrap().join(name)
}

/// The project has the main worktree. The others are "first", "second" and "gone".
async fn open(cx: &mut TestAppContext) -> (Fixture, Entity<WorktreesTab>, VisualTestContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            std::fs::write(root.join("file"), "one\n").unwrap();
            git(root, &["add", "-A"]);
            git(root, &["commit", "-q", "-m", "one"]);
            for name in ["first", "second", "gone"] {
                let path = sibling(root, name);
                git(
                    root,
                    &["worktree", "add", "-q", "-b", name, path.to_str().unwrap()],
                );
            }
            std::fs::remove_dir_all(sibling(root, "gone")).unwrap();
        },
        cx,
    )
    .await;
    let tool_window = fixture
        .workspace
        .update_in(&mut cx, |workspace, window, cx| {
            let project = workspace.project().clone();
            let handle = workspace.weak_handle();
            let tool_window = cx.new(|cx| GitToolWindow::new(handle, project, window, cx));
            workspace.add_panel(tool_window.clone(), window, cx);
            tool_window
        });
    cx.dispatch_action(ActivateWorktreesTab);
    let tab = tool_window.update(&mut cx, |tool_window, cx| tool_window.worktrees_tab(cx));
    wait_for_rows(
        &tab,
        &[
            "repo main current",
            "first first",
            "gone gone prunable",
            "second second",
        ],
        &mut cx,
    )
    .await;
    (fixture, tab, cx)
}

async fn wait_for_rows(tab: &Entity<WorktreesTab>, expected: &[&str], cx: &mut VisualTestContext) {
    let mut rows = Vec::new();
    for _ in 0..200 {
        cx.run_until_parked();
        // Git lists them in the order of its directory.
        rows = tab.read_with(cx, |tab, _| tab.row_labels());
        rows.get_mut(1..).unwrap_or_default().sort();
        if rows == expected {
            return;
        }
        cx.background_executor
            .timer(std::time::Duration::from_millis(50))
            .await;
    }
    panic!("expected {expected:?}, got {rows:?}");
}

fn row(tab: &Entity<WorktreesTab>, name: &str, cx: &mut VisualTestContext) -> &'static str {
    let index = tab.read_with(cx, |tab, _| {
        tab.row_labels()
            .iter()
            .position(|label| label.starts_with(name))
            .unwrap()
    });
    Box::leak(format!("worktree-row-{index}").into_boxed_str())
}

fn select(tab: &Entity<WorktreesTab>, name: &str, cx: &mut VisualTestContext) {
    let row = row(tab, name, cx);
    click(row, cx);
    cx.run_until_parked();
}

async fn answer(question: &str, button: &str, cx: &mut VisualTestContext) {
    wait_until("the question", cx, |cx| cx.has_pending_prompt()).await;
    let (message, _) = cx.pending_prompt().unwrap();
    assert!(message.contains(question), "{message}");
    cx.simulate_prompt_answer(button);
    cx.run_until_parked();
}

#[gpui::test]
async fn a_worktree_is_removed_after_a_question(cx: &mut TestAppContext) {
    let (fixture, tab, mut cx) = open(cx).await;
    let cx = &mut cx;
    let first = sibling(&fixture.root, "first");
    let question = format!(
        "Remove the worktree at {}? Its folder is deleted.",
        first.display()
    );
    select(&tab, "first", cx);
    click("worktrees-remove", cx);
    answer(&question, "Cancel", cx).await;
    assert!(first.exists());

    std::fs::write(first.join("file"), "two\n").unwrap();
    click("worktrees-remove", cx);
    answer(&question, "Remove", cx).await;
    answer("Remove it anyway, discarding its changes?", "Cancel", cx).await;
    wait_until("the error", cx, |cx| {
        tab.read_with(cx, |tab, _| tab.error().is_some())
    })
    .await;
    assert_eq!(
        std::fs::read_to_string(first.join("file")).unwrap(),
        "two\n"
    );

    click("worktrees-remove", cx);
    answer(&question, "Remove", cx).await;
    answer(
        "Remove it anyway, discarding its changes?",
        "Force Remove",
        cx,
    )
    .await;
    wait_for_rows(
        &tab,
        &["repo main current", "gone gone prunable", "second second"],
        cx,
    )
    .await;
    assert!(!first.exists());
    assert_eq!(tab.read_with(cx, |tab, _| tab.error()), None);
}

#[gpui::test]
async fn several_worktrees_are_removed(cx: &mut TestAppContext) {
    let (fixture, tab, mut cx) = open(cx).await;
    let cx = &mut cx;
    select(&tab, "first", cx);
    let second = row(&tab, "second", cx);
    let position = cx.debug_bounds(second).unwrap().center();
    let modifiers = cx.update(|_, cx| Modifiers::secondary_key(cx));
    cx.simulate_click(position, modifiers);
    click("worktrees-remove", cx);
    answer(
        "Remove these worktrees and delete their folders?",
        "Remove",
        cx,
    )
    .await;
    wait_for_rows(&tab, &["repo main current", "gone gone prunable"], cx).await;
    assert!(!sibling(&fixture.root, "first").exists());
    assert!(!sibling(&fixture.root, "second").exists());
}

#[gpui::test]
async fn the_main_worktree_cannot_be_removed(cx: &mut TestAppContext) {
    let (_fixture, tab, mut cx) = open(cx).await;
    let cx = &mut cx;
    for name in ["repo", "gone"] {
        select(&tab, name, cx);
        for button in ["worktrees-remove", "worktrees-move", "worktrees-lock"] {
            click(button, cx);
            cx.run_until_parked();
            assert!(!cx.has_pending_prompt(), "{button} of {name}");
        }
    }
}

#[gpui::test]
async fn a_worktree_that_was_locked_meanwhile_keeps_its_folder(cx: &mut TestAppContext) {
    let (fixture, tab, mut cx) = open(cx).await;
    let cx = &mut cx;
    let first = sibling(&fixture.root, "first");
    select(&tab, "first", cx);
    git(
        &fixture.root,
        &["worktree", "lock", first.to_str().unwrap()],
    );
    click("worktrees-remove", cx);
    answer("Remove the worktree at", "Remove", cx).await;
    wait_until("the error", cx, |cx| {
        tab.read_with(cx, |tab, _| tab.error().is_some())
    })
    .await;
    assert!(!cx.has_pending_prompt());
    assert!(first.join("file").exists());
}

#[gpui::test]
async fn a_worktree_is_locked_and_unlocked(cx: &mut TestAppContext) {
    let (_fixture, tab, mut cx) = open(cx).await;
    let cx = &mut cx;
    select(&tab, "first", cx);
    click("worktrees-lock", cx);
    let others = ["gone gone prunable", "second second"];
    wait_for_rows(
        &tab,
        &[
            "repo main current",
            "first first locked",
            others[0],
            others[1],
        ],
        cx,
    )
    .await;
    click("worktrees-remove", cx);
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    click("worktrees-lock", cx);
    wait_for_rows(
        &tab,
        &["repo main current", "first first", others[0], others[1]],
        cx,
    )
    .await;
}

#[gpui::test]
async fn a_worktree_is_moved(cx: &mut TestAppContext) {
    let (fixture, tab, mut cx) = open(cx).await;
    let cx = &mut cx;
    let target = sibling(&fixture.root, "elsewhere");
    std::fs::create_dir(&target).unwrap();
    cx.update(|_, cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.workspace.use_system_path_prompts = Some(false);
            });
        });
    });
    fixture.workspace.update(cx, |workspace, _| {
        let target = target.clone();
        workspace.set_prompt_for_open_path(Box::new(move |_, _, _, _, _| {
            let (sender, receiver) = futures::channel::oneshot::channel();
            sender
                .send(Some(OpenPathPromptResult {
                    paths: vec![target.clone()],
                    open_in_new_window: false,
                }))
                .ok();
            receiver
        }));
    });
    select(&tab, "first", cx);
    click("worktrees-move", cx);
    let question = format!(
        "Move the worktree at {} to {}?",
        sibling(&fixture.root, "first").display(),
        target.join("first").display()
    );
    answer(&question, "Move", cx).await;
    wait_until("the move", cx, |cx| {
        tab.read_with(cx, |tab, _| tab.selected_paths() == [target.join("first")])
    })
    .await;
    assert!(target.join("first/file").exists());
    assert!(!sibling(&fixture.root, "first").exists());
}

#[gpui::test]
async fn missing_worktrees_are_pruned(cx: &mut TestAppContext) {
    let (fixture, tab, mut cx) = open(cx).await;
    let cx = &mut cx;
    click("worktrees-prune", cx);
    let question = format!(
        "Remove Git records for these missing worktrees?\n{}",
        sibling(&fixture.root, "gone").display()
    );
    answer(&question, "Prune", cx).await;
    wait_for_rows(
        &tab,
        &["repo main current", "first first", "second second"],
        cx,
    )
    .await;
}

#[gpui::test]
async fn a_double_click_opens_the_worktree(cx: &mut TestAppContext) {
    let (fixture, tab, mut cx) = open(cx).await;
    let cx = &mut cx;
    let fs = fixture
        .project
        .read_with(cx, |project, _| project.fs().clone());
    cx.update(|_, cx| <dyn fs::Fs>::set_global(fs, cx));
    let row = row(&tab, "first", cx);
    let position = cx.debug_bounds(row).unwrap().center();
    for click_count in [1, 2] {
        cx.simulate_event(gpui::MouseDownEvent {
            position,
            button: MouseButton::Left,
            click_count,
            ..Default::default()
        });
        cx.simulate_event(gpui::MouseUpEvent {
            position,
            button: MouseButton::Left,
            click_count,
            ..Default::default()
        });
    }
    let first = sibling(&fixture.root, "first");
    wait_until("the worktree", cx, |cx| {
        cx.update(|window, cx| {
            let multi_workspace = window
                .root::<workspace::MultiWorkspace>()
                .flatten()
                .unwrap();
            let workspace = multi_workspace.read(cx).workspace().clone();
            let project = workspace.read(cx).project().read(cx);
            project
                .visible_worktrees(cx)
                .any(|worktree| *worktree.read(cx).abs_path() == *first)
        })
    })
    .await;
}

#[gpui::test]
async fn the_context_menu_acts_on_the_clicked_row(cx: &mut TestAppContext) {
    let (_fixture, tab, mut cx) = open(cx).await;
    let cx = &mut cx;
    select(&tab, "repo", cx);
    let row = row(&tab, "second", cx);
    let position = cx.debug_bounds(row).unwrap().center();
    cx.simulate_mouse_down(position, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(position, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    click("MENU_ITEM-Remove Worktree", cx);
    answer("second? Its folder is deleted.", "Cancel", cx).await;
}

#[gpui::test]
async fn new_worktree_opens_the_picker(cx: &mut TestAppContext) {
    let (fixture, _tab, mut cx) = open(cx).await;
    click("worktrees-new", &mut cx);
    fixture
        .modal::<git_ui_core::worktree_picker::WorktreePicker>(&mut cx)
        .await;
}
