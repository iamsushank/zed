//! The branch popup and the Log with the real Git and a local remote.

use crate::{
    branch_comparison::BranchComparison,
    branch_diff::BranchDiff,
    branch_picker::{self, BranchList},
    git_graph::GitGraph,
    shelf_tests::{Fixture, git, open_prepared, wait_until},
};
use ::git::repository::{LogSource, split_remote_branch};
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use merge_editor::ConflictsDialog;
use std::{
    cell::Cell,
    fmt::Write as _,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};
use workspace::Item as _;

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

    fn entries(&self, cx: &mut VisualTestContext) -> Vec<String> {
        self.list
            .read_with(cx, |list, cx| list.picker.read(cx).delegate.entry_names())
    }

    fn type_name(&self, name: &str, cx: &mut VisualTestContext) {
        self.list.update_in(cx, |list, window, cx| {
            list.picker
                .update(cx, |picker, cx| picker.set_query(name, window, cx))
        });
        cx.run_until_parked();
    }

    async fn open_tag(&self, name: &str, cx: &mut VisualTestContext) {
        wait_until("the tags", cx, |cx| {
            if !self.entries(cx).iter().any(|entry| entry == name) {
                self.choose("Tags", cx);
            }
            self.entries(cx).iter().any(|entry| entry == name)
        })
        .await;
        self.choose(name, cx);
        wait_until("the remotes", cx, |cx| {
            !self.entries(cx).iter().any(|entry| entry == "Loading…")
        })
        .await;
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
    let split = |name| split_remote_branch(name, ["team", "team/one", "origin"]);
    assert_eq!(split("origin/feature/x"), Some(("origin", "feature/x")));
    assert_eq!(split("team/one/x"), Some(("team/one", "x")));
    assert_eq!(split("team/other/x"), Some(("team", "other/x")));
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

/// Commits of one hour each, the last one from now. Every third is by Ben, the others by Anna.
fn import_history(root: &Path, count: usize) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut history = String::new();
    for index in 0..count {
        let author = if index % 3 == 0 { "Ben" } else { "Anna" };
        let time = now - (count - 1 - index) as u64 * 3600;
        let message = format!("change {index}");
        write!(
            history,
            "commit refs/heads/main\nauthor {author} <a@example.com> {time} +0000\n\
             committer {author} <a@example.com> {time} +0000\ndata {}\n{message}\n",
            message.len()
        )
        .unwrap();
    }
    let path = root.parent().unwrap().join("history");
    std::fs::write(&path, history).unwrap();
    let import = format!(
        "alias.import=!git fast-import --quiet < '{}'",
        path.display()
    );
    git(root, &["-c", &import, "import"]);
}

fn open_log(fixture: &Fixture, cx: &mut VisualTestContext) -> Entity<GitGraph> {
    let repository = fixture
        .project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .unwrap();
    let git_store = fixture
        .project
        .read_with(cx, |project, _| project.git_store().clone());
    fixture.workspace.update_in(cx, |workspace, window, cx| {
        let handle = workspace.weak_handle();
        let graph = cx.new(|cx| {
            GitGraph::new_embedded(
                repository.read(cx).id,
                git_store,
                handle,
                Some(LogSource::Branch("HEAD".into())),
                window,
                cx,
            )
        });
        workspace.add_item_to_active_pane(Box::new(graph.clone()), None, true, window, cx);
        graph
    })
}

#[gpui::test]
async fn filters_of_the_log_wait_for_the_commits(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(|root| import_history(root, 300), cx).await;
    let cx = &mut cx;
    let graph = open_log(&fixture, cx);
    graph.update(cx, |graph, cx| graph.filter_by_user("Ben", cx));
    let shown = |cx: &mut VisualTestContext| graph.read_with(cx, |graph, _| graph.shown_count());
    wait_until("the commits of Ben", cx, |cx| shown(cx) == Some(100)).await;

    // What is loaded again keeps the filter.
    graph.update(cx, |graph, cx| graph.refresh(cx));
    wait_until("the commits after a reload", cx, |cx| {
        shown(cx) == Some(100)
    })
    .await;
    commit(&fixture.root, "a", "by the tester\n");
    graph.update_in(cx, |graph, window, cx| {
        graph.filter_by_expression("change 1\\d$", window, cx)
    });
    wait_until("the commits that match", cx, |cx| shown(cx) == Some(10)).await;
    graph.update_in(cx, |graph, window, cx| {
        graph.filter_by_expression("change (", window, cx)
    });
    assert_eq!(shown(cx), Some(0));
}

/// Prints how long the filters of a long history take.
#[gpui::test]
#[ignore]
async fn measure_filters_of_the_log(cx: &mut TestAppContext) {
    const COUNT: usize = 20_000;
    let (fixture, mut cx) = open_prepared(|root| import_history(root, COUNT), cx).await;
    let cx = &mut cx;
    let graph = open_log(&fixture, cx);
    wait_until("the graph", cx, |cx| {
        graph.read_with(cx, |graph, _| graph.loaded_count() == COUNT)
    })
    .await;
    let updates = Rc::new(Cell::new(0));
    let _observation = cx.update(|_, cx| {
        let updates = updates.clone();
        cx.observe(&graph, move |_, _| updates.set(updates.get() + 1))
    });
    let started = Instant::now();
    graph.update(cx, |graph, cx| graph.filter_by_user("Ben", cx));
    let first = started.elapsed();
    while graph.read_with(cx, |graph, _| graph.is_filtering()) {
        cx.run_until_parked();
        cx.background_executor
            .timer(Duration::from_millis(20))
            .await;
    }
    let (shown, passes, time) = graph.read_with(cx, |graph, _| {
        let (passes, time) = graph.filter_cost();
        (graph.shown_count(), passes, time)
    });
    println!(
        "first pass {first:?}, all {:?}, {passes} passes in {time:?}, {} updates of the view",
        started.elapsed(),
        updates.get()
    );
    assert_eq!(shown, Some(COUNT.div_ceil(3)));
    let started = Instant::now();
    graph.update_in(cx, |graph, window, cx| {
        graph.filter_by_expression("change 1\\d$", window, cx)
    });
    println!("everything is loaded: {:?}", started.elapsed());
    assert_eq!(
        graph.read_with(cx, |graph, _| graph.shown_count()),
        Some(10)
    );
}

/// `main` and `feature` have two and one commits of their own.
fn diverged(root: &Path) {
    commit(root, "a", "one\n");
    git(root, &["checkout", "-q", "-b", "feature"]);
    commit(root, "b", "feature\n");
    git(root, &["checkout", "-q", "main"]);
    commit(root, "a", "two\n");
    commit(root, "a", "three\n");
}

fn head(directory: &Path) -> String {
    git(directory, &["rev-parse", "--abbrev-ref", "HEAD"])
        .trim()
        .to_string()
}

fn commit_of(directory: &Path, revision: &str) -> String {
    git(directory, &["rev-parse", revision]).trim().to_string()
}

#[gpui::test]
async fn comparing_shows_the_commits_of_both_sides(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(diverged, cx).await;
    let cx = &mut cx;
    let comparisons = |cx: &mut VisualTestContext| {
        fixture.workspace.read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<BranchComparison>(cx)
                .collect::<Vec<_>>()
        })
    };
    for _ in 0..2 {
        let popup = Popup::open(&fixture, cx).await;
        popup.open_branch("feature", cx);
        popup.choose("Compare with 'main'", cx);
        wait_until("the comparison", cx, |cx| !comparisons(cx).is_empty()).await;
    }
    let comparison = match comparisons(cx).as_slice() {
        [comparison] => comparison.clone(),
        other => panic!("{} tabs", other.len()),
    };
    wait_until("the commits", cx, |cx| {
        comparison.read_with(cx, |comparison, cx| {
            comparison.logs().map(|log| log.read(cx).loaded_count()) == [1, 2]
        })
    })
    .await;
    let title = comparison.read_with(cx, |comparison, cx| comparison.tab_content_text(0, cx));
    assert_eq!(title, "Compare main with feature");
}

#[gpui::test]
async fn working_tree_diff_starts_at_the_tip_of_the_branch(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(diverged, cx).await;
    let cx = &mut cx;
    let popup = Popup::open(&fixture, cx).await;
    popup.open_branch("feature", cx);
    popup.choose("Show Diff with Working Tree", cx);
    let paths = |cx: &mut VisualTestContext| {
        fixture.workspace.read_with(cx, |workspace, cx| {
            let diff = workspace.item_of_type::<BranchDiff>(cx)?;
            let statuses = diff
                .read(cx)
                .branch_diff_list(cx)
                .read(cx)
                .statuses_by_path()?;
            Some(
                statuses
                    .iter()
                    .map(|entry| entry.repo_path.as_unix_str().to_string())
                    .collect::<Vec<_>>(),
            )
        })
    };
    // A diff from the merge base would not know that `b` is missing here.
    wait_until("the files", cx, |cx| {
        paths(cx) == Some(vec!["a".to_string(), "b".to_string()])
    })
    .await;
    std::fs::write(fixture.root.join("b"), "feature\n").unwrap();
    std::fs::write(fixture.root.join("a"), "one\n").unwrap();
    wait_until("no differences", cx, |cx| paths(cx) == Some(Vec::new())).await;
}

#[gpui::test]
async fn a_tag_opens_its_menu(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            add_remote(root, "origin");
            git(root, &["tag", "-a", "v1", "-m", "the first"]);
            commit(root, "a", "two\n");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    let root = &fixture.root;
    let tag = commit_of(root, "refs/tags/v1");
    let popup = Popup::open(&fixture, cx).await;
    popup.open_tag("v1", cx).await;
    assert_eq!(head(root), "main");
    assert_eq!(
        popup.entries(cx),
        [
            "Checkout",
            "New Branch from 'v1'…",
            "New Worktree from 'v1'…",
            "Compare with Current",
            "Show Diff with Working Tree",
            "Show History",
            "Merge 'v1' into Current",
            "Delete",
            "Push to origin"
        ]
    );
    popup.choose("Push to origin", cx);
    fixture
        .wait_for_message("Pushed tag v1 to origin", cx)
        .await;
    assert_eq!(commit_of(&remote_path(root), "refs/tags/v1"), tag);

    let popup = Popup::open(&fixture, cx).await;
    popup.open_tag("v1", cx).await;
    popup.choose("Delete", cx);
    wait_until("the deletion", cx, |_| {
        !refs(root).contains(&"refs/tags/v1".to_string())
    })
    .await;
    assert_eq!(commit_of(&remote_path(root), "refs/tags/v1"), tag);
    let restore = |cx: &mut VisualTestContext| {
        let operations = popup.list.read_with(cx, |list, cx| {
            list.picker.read(cx).delegate.operations().unwrap()
        });
        let target = tag.clone();
        cx.update(|window, cx| operations.restore_tag("v1".to_string(), target, window, cx));
    };
    // A tag that was made in the meantime wins.
    git(root, &["tag", "v1"]);
    restore(cx);
    fixture.wait_for_message("git tag v1 failed", cx).await;
    assert_eq!(commit_of(root, "refs/tags/v1"), commit_of(root, "main"));
    git(root, &["tag", "-d", "v1"]);
    restore(cx);
    fixture.wait_for_message("Restored tag v1", cx).await;
    assert_eq!(commit_of(root, "refs/tags/v1"), tag);

    let popup = Popup::open(&fixture, cx).await;
    popup.open_tag("v1", cx).await;
    popup.choose("Checkout", cx);
    wait_until("the checkout", cx, |_| head(root) == "HEAD").await;
    assert_eq!(commit_of(root, "HEAD"), commit_of(root, "v1^{commit}"));
}

/// `origin` has a new commit in `work` that the local branch lacks.
fn behind(root: &Path) {
    add_remote(root, "origin");
    git(root, &["checkout", "-q", "-b", "work"]);
    commit(root, "b", "one\n");
    git(root, &["push", "-q", "-u", "origin", "work"]);
    commit(root, "b", "two\n");
    git(root, &["push", "-q", "origin", "work"]);
    git(root, &["reset", "-q", "--hard", "HEAD~"]);
    git(root, &["update-ref", "refs/remotes/origin/work", "HEAD"]);
    git(root, &["checkout", "-q", "main"]);
}

#[gpui::test]
async fn updating_a_branch_that_is_not_checked_out(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(behind, cx).await;
    let cx = &mut cx;
    let (root, remote) = (&fixture.root, &remote_path(&fixture.root));
    let popup = Popup::open(&fixture, cx).await;
    popup.open_branch("work", cx);
    popup.choose("Update", cx);
    fixture.wait_for_message("Updated: work", cx).await;
    assert_eq!(commit_of(root, "work"), commit_of(remote, "work"));
    assert_eq!(head(root), "main");
    popup.open_branch("work", cx);
    popup.choose("Update", cx);
    fixture
        .wait_for_message("Already up-to-date: work", cx)
        .await;

    // A branch with own commits stays as it is.
    git(root, &["checkout", "-q", "work"]);
    commit(root, "c", "own\n");
    git(root, &["checkout", "-q", "main"]);
    git(remote, &["update-ref", "refs/heads/work", "main"]);
    let before = commit_of(root, "work");
    popup.open_branch("work", cx);
    popup.choose("Update", cx);
    fixture
        .wait_for_message("git fetch for work failed", cx)
        .await;
    assert_eq!(commit_of(root, "work"), before);
}

#[gpui::test]
async fn checkout_and_update_then_push_another_branch(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(behind, cx).await;
    let cx = &mut cx;
    let (root, remote) = (&fixture.root, &remote_path(&fixture.root));
    let popup = Popup::open(&fixture, cx).await;
    popup.open_branch("work", cx);
    popup.choose("Checkout and Update", cx);
    fixture
        .wait_for_message("Checked out and updated work", cx)
        .await;
    assert_eq!(head(root), "work");
    assert_eq!(commit_of(root, "work"), commit_of(remote, "work"));

    git(root, &["branch", "-q", "new", "work"]);
    // The branch must be meant although a tag has its name.
    git(root, &["tag", "new", "main"]);
    let popup = Popup::open(&fixture, cx).await;
    popup.open_branch("new", cx);
    popup.choose("Push…", cx);
    crate::push_tests::confirm_push(&fixture, cx).await;
    fixture
        .wait_for_message("Pushed to new branch origin/new", cx)
        .await;
    assert_eq!(
        commit_of(remote, "refs/heads/new"),
        commit_of(root, "refs/heads/new")
    );
    assert!(!refs(remote).contains(&"refs/tags/new".to_string()));
    assert_eq!(
        git(root, &["config", "branch.new.merge"]).trim(),
        "refs/heads/new"
    );
}

#[gpui::test]
async fn pulling_a_remote_branch_into_the_current_one(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            behind(root);
            commit(root, "d", "main\n");
            git(root, &["config", "pull.rebase", "true"]);
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    let (root, remote) = (&fixture.root, &remote_path(&fixture.root));
    let before = commit_of(root, "main");
    let popup = Popup::open(&fixture, cx).await;
    popup.open_branch("origin/work", cx);
    popup.choose("Pull into 'main' Using Merge", cx);
    fixture.wait_for_message("Pulled origin/work", cx).await;
    assert_eq!(commit_of(root, "main^1"), before);
    assert_eq!(commit_of(root, "main^2"), commit_of(remote, "work"));

    git(root, &["reset", "-q", "--hard", &before]);
    let count = fixture.messages(cx).len();
    popup.open_branch("origin/work", cx);
    popup.choose("Pull into 'main' Using Rebase", cx);
    wait_until("the second pull", cx, |cx| {
        fixture.messages(cx).len() > count
    })
    .await;
    assert_eq!(commit_of(root, "main^"), commit_of(remote, "work"));
}

#[gpui::test]
async fn a_namesake_keeps_what_it_tracks(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            behind(root);
            git(
                root,
                &["branch", "-q", "--set-upstream-to", "origin/main", "work"],
            );
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    let root = &fixture.root;
    let popup = Popup::open(&fixture, cx).await;
    popup.open_branch("origin/work", cx);
    popup.choose("Checkout", cx);
    assert_eq!(head(root), "main");
    popup.type_name("mine", cx);
    popup.choose("mine", cx);
    wait_until("the new branch", cx, |_| head(root) == "mine").await;
    assert_eq!(commit_of(root, "mine"), commit_of(root, "origin/work"));
    assert_eq!(
        git(root, &["config", "branch.work.merge"]).trim(),
        "refs/heads/main"
    );
}

#[gpui::test]
async fn the_menu_of_a_tracked_branch_leads_back(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(behind, cx).await;
    let cx = &mut cx;
    let popup = Popup::open(&fixture, cx).await;
    popup.open_branch("work", cx);
    let own = popup.entries(cx);
    popup.choose("Tracked Branch 'origin/work'", cx);
    assert!(
        popup
            .entries(cx)
            .contains(&"Merge 'origin/work' into 'main'".to_string())
    );
    popup.list.update_in(cx, |list, window, cx| {
        list.picker
            .update(cx, |picker, cx| picker.delegate.leave_menu_page(window, cx))
    });
    cx.run_until_parked();
    assert_eq!(popup.entries(cx), own);
    popup.choose("Show History", cx);
    let title = |cx: &mut VisualTestContext| {
        fixture.workspace.read_with(cx, |workspace, cx| {
            let log = workspace.item_of_type::<GitGraph>(cx)?;
            Some(log.read(cx).tab_content_text(0, cx))
        })
    };
    wait_until("the log", cx, |cx| title(cx) == Some("Log: work".into())).await;
}

#[gpui::test]
async fn a_branch_in_another_worktree(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            behind(root);
            let path = root.parent().unwrap().join("other");
            git(
                root,
                &["worktree", "add", "-q", path.to_str().unwrap(), "work"],
            );
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    let root = &fixture.root;
    let popup = Popup::open(&fixture, cx).await;
    popup.open_branch("work", cx);
    assert_eq!(
        popup.entries(cx)[..3],
        ["Checkout", "Checkout and Update", "Open Existing Worktree"]
    );
    // It is disabled, so nothing happens.
    popup.choose("Checkout and Update", cx);
    assert_eq!(head(root), "main");
    let before = commit_of(root, "work");
    popup.choose("Update", cx);
    fixture
        .wait_for_message("git fetch for work failed", cx)
        .await;
    assert_eq!(commit_of(root, "work"), before);
}

/// `main` and `theirs`, which `origin` has too, change the same line.
fn conflicting(root: &Path) {
    add_remote(root, "origin");
    commit(root, "both", "one\n");
    git(root, &["push", "-q", "origin", "main"]);
    git(root, &["checkout", "-q", "-b", "theirs"]);
    commit(root, "both", "theirs\n");
    git(root, &["push", "-q", "-u", "origin", "theirs"]);
    git(root, &["checkout", "-q", "main"]);
    commit(root, "both", "ours\n");
}

#[gpui::test]
async fn conflicts_of_a_merge_a_rebase_and_a_pull_are_shown(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(conflicting, cx).await;
    let cx = &mut cx;
    let popup = Popup::open(&fixture, cx).await;
    for (branch, choice, abort) in [
        ("theirs", "Merge 'theirs' into 'main'", "merge"),
        ("theirs", "Rebase 'main' onto 'theirs'", "rebase"),
        ("origin/theirs", "Pull into 'main' Using Rebase", "rebase"),
    ] {
        popup.open_branch(branch, cx);
        popup.choose(choice, cx);
        fixture.modal::<ConflictsDialog>(cx).await;
        assert_eq!(fixture.messages(cx), Vec::<String>::new(), "{choice}");
        git(&fixture.root, &[abort, "--abort"]);
        fixture.workspace.update_in(cx, |workspace, window, cx| {
            workspace.hide_modal(window, cx);
        });
        // A rebase detaches `HEAD`, and the menu names the current branch.
        wait_until("the state before the conflicts", cx, |cx| {
            fixture.project.read_with(cx, |project, cx| {
                project.active_repository(cx).is_some_and(|repository| {
                    let repository = repository.read(cx);
                    let is_on_main = repository
                        .branch
                        .as_ref()
                        .is_some_and(|branch| branch.name() == "main");
                    is_on_main && repository.status_summary().conflict == 0
                })
            })
        })
        .await;
    }
}

#[gpui::test]
async fn a_merge_that_does_not_start_is_an_error(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            conflicting(root);
            git(root, &["checkout", "-q", "--orphan", "unrelated"]);
            git(root, &["commit", "-q", "-m", "unrelated"]);
            git(root, &["branch", "-q", "-M", "theirs"]);
            git(root, &["checkout", "-q", "main"]);
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    let popup = Popup::open(&fixture, cx).await;
    popup.open_branch("theirs", cx);
    popup.choose("Merge 'theirs' into 'main'", cx);
    fixture
        .wait_for_message("git merge theirs failed", cx)
        .await;
    assert!(!fixture.has_modal(cx));
}

#[gpui::test]
async fn conflicts_of_a_stash_are_shown(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_prepared(
        |root| {
            commit(root, "both", "one\n");
            std::fs::write(root.join("both"), "stashed\n").unwrap();
            git(root, &["stash", "-q"]);
            commit(root, "both", "two\n");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    wait_until("the repository", cx, |cx| {
        fixture
            .panel
            .read_with(cx, |panel, cx| panel.head_commit(cx).is_some())
    })
    .await;
    cx.dispatch_action(::git::StashPop);
    let dialog = fixture
        .modal::<crate::stash_dialog::UnstashDialog>(cx)
        .await;
    wait_until("the stashes", cx, |cx| {
        dialog.read_with(cx, |dialog, cx| !dialog.stashes(cx).is_empty())
    })
    .await;
    dialog.update_in(cx, |dialog, window, cx| dialog.confirm(window, cx));
    fixture.modal::<ConflictsDialog>(cx).await;
    assert_eq!(fixture.messages(cx), Vec::<String>::new());
    assert!(git(&fixture.root, &["stash", "list"]).contains("stash@{0}"));
}
