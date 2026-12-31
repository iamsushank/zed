//! The branch popup with the real Git and a local remote.

use crate::{
    branch_operations::split_remote_branch,
    branch_picker::{self, BranchList},
    shelf_tests::{Fixture, git, open_prepared, wait_until},
};
use ::git::repository::Remote;
use gpui::{Entity, TestAppContext, VisualTestContext};
use std::path::{Path, PathBuf};

fn commit(directory: &Path, file: &str, content: &str) {
    std::fs::write(directory.join(file), content).unwrap();
    git(directory, &["add", "-A"]);
    git(directory, &["commit", "-q", "-m", content.trim()]);
}

/// `main` is pushed to `remote`, whose repository is `remote.git` beside the root.
fn add_remote(root: &Path, remote: &str) {
    commit(root, "a", "one\n");
    let path = remote_path(root);
    let path = path.to_str().unwrap();
    git(root, &["init", "-q", "--bare", "-b", "main", path]);
    git(root, &["remote", "add", remote, path]);
    git(root, &["push", "-q", "-u", remote, "main"]);
}

fn remote_path(root: &Path) -> PathBuf {
    root.parent().unwrap().join("remote.git")
}

fn refs(directory: &Path) -> Vec<String> {
    git(directory, &["for-each-ref", "--format=%(refname)"])
        .lines()
        .map(str::to_string)
        .collect()
}

struct Popup {
    list: Entity<BranchList>,
}

impl Popup {
    async fn open(fixture: &Fixture, cx: &mut VisualTestContext) -> Self {
        let expected = refs(&fixture.root)
            .iter()
            .filter(|name| name.starts_with("refs/heads/") || name.starts_with("refs/remotes/"))
            .count();
        let repository = fixture
            .project
            .read_with(cx, |project, cx| project.active_repository(cx))
            .unwrap();
        wait_until("the branches", cx, |cx| {
            repository.read_with(cx, |repository, _| repository.branch_list.len() == expected)
        })
        .await;
        let list = cx.update(|window, cx| {
            branch_picker::popover(
                fixture.workspace.downgrade(),
                true,
                Some(repository),
                window,
                cx,
            )
        });
        cx.run_until_parked();
        Self { list }
    }

    fn open_branch(&self, name: &str, cx: &mut VisualTestContext) {
        self.list.update_in(cx, |list, window, cx| {
            list.picker.update(cx, |picker, cx| {
                picker.delegate.open_menu_of(name, window, cx)
            })
        });
        cx.run_until_parked();
    }

    fn choose(&self, label: &str, cx: &mut VisualTestContext) {
        self.list.update_in(cx, |list, window, cx| {
            list.picker.update(cx, |picker, cx| {
                picker.delegate.choose(label, window, cx);
            })
        });
        cx.run_until_parked();
    }
}

#[test]
fn names_of_remotes_can_contain_slashes() {
    let remotes = ["team", "team/one", "origin"].map(|name| Remote { name: name.into() });
    let split = |name: &str| {
        split_remote_branch(name, &remotes)
            .map(|(remote, branch)| (remote.name.to_string(), branch))
    };
    let expected = |remote: &str, branch: &str| Some((remote.to_string(), branch.to_string()));
    assert_eq!(split("origin/feature/x"), expected("origin", "feature/x"));
    assert_eq!(split("team/one/x"), expected("team/one", "x"));
    assert_eq!(split("team/other/x"), expected("team", "other/x"));
    assert_eq!(split("teams/x"), None);
    assert_eq!(split("origin"), None);
    assert_eq!(split("origin/"), None);
}

#[gpui::test]
async fn deleting_a_remote_branch_asks_and_deletes_it_there(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            add_remote(root, "team/one");
            git(root, &["push", "-q", "team/one", "main:fix/x"]);
            // The tag must stay.
            git(root, &["push", "-q", "team/one", "main:refs/tags/fix/x"]);
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    let remote = remote_path(&fixture.root);
    let (local_before, remote_before) = (refs(&fixture.root), refs(&remote));

    let popup = Popup::open(&fixture, cx).await;
    popup.open_branch("team/one/fix/x", cx);
    popup.choose("Delete", cx);
    wait_until("the question", cx, |cx| cx.has_pending_prompt()).await;
    assert_eq!(
        cx.pending_prompt(),
        Some((
            "Delete Remote Branch".to_string(),
            "Delete branch 'fix/x' on the remote? The remote-tracking branch 'team/one/fix/x' \
             is removed as well."
                .to_string()
        ))
    );
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(refs(&fixture.root), local_before);
    assert_eq!(refs(&remote), remote_before);

    popup.open_branch("team/one/fix/x", cx);
    popup.choose("Delete", cx);
    wait_until("the question", cx, |cx| cx.has_pending_prompt()).await;
    cx.simulate_prompt_answer("Delete");
    fixture
        .wait_for_message("Deleted branch team/one/fix/x", cx)
        .await;
    assert_eq!(refs(&remote), ["refs/heads/main", "refs/tags/fix/x"]);
    assert!(!refs(&fixture.root).contains(&"refs/remotes/team/one/fix/x".to_string()));
    git(&fixture.root, &["fetch", "-q", "team/one"]);
    assert!(!refs(&fixture.root).contains(&"refs/remotes/team/one/fix/x".to_string()));
}

#[gpui::test]
async fn a_remote_branch_that_is_gone_or_refused(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            add_remote(root, "origin");
            git(root, &["push", "-q", "origin", "main:gone", "main:kept"]);
            git(&remote_path(root), &["branch", "-q", "-D", "gone"]);
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    let remote = remote_path(&fixture.root);
    let popup = Popup::open(&fixture, cx).await;
    popup.open_branch("origin/gone", cx);
    popup.choose("Delete", cx);
    wait_until("the question", cx, |cx| cx.has_pending_prompt()).await;
    cx.simulate_prompt_answer("Delete");
    fixture
        .wait_for_message("Deleted branch origin/gone", cx)
        .await;
    assert!(!refs(&fixture.root).contains(&"refs/remotes/origin/gone".to_string()));

    git(&remote, &["config", "receive.denyDeletes", "true"]);
    popup.open_branch("origin/kept", cx);
    popup.choose("Delete", cx);
    wait_until("the question", cx, |cx| cx.has_pending_prompt()).await;
    cx.simulate_prompt_answer("Delete");
    fixture
        .wait_for_message("git push --delete origin/kept failed", cx)
        .await;
    assert!(refs(&remote).contains(&"refs/heads/kept".to_string()));
    assert!(refs(&fixture.root).contains(&"refs/remotes/origin/kept".to_string()));
}
