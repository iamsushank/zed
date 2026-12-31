//! The branch popup and the Log with the real Git and a local remote.

use crate::{
    branch_operations::split_remote_branch,
    branch_picker::{self, BranchList},
    git_graph::GitGraph,
    shelf_tests::{Fixture, git, open_prepared, wait_until},
};
use ::git::repository::{LogSource, Remote};
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use std::{
    cell::Cell,
    fmt::Write as _,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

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
