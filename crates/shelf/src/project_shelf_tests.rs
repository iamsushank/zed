use super::*;
use fs::RealFs;
use git::repository::repo_path;
use gpui::{TestAppContext, UpdateGlobal as _};
use language::language_settings::AllLanguageSettings;
use local_history::LocalHistory;
use settings::{Settings as _, SettingsStore};
use std::{sync::Arc, time::Duration};
use tempfile::TempDir;

fn init_test(cx: &mut TestAppContext) -> TempDir {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        AllLanguageSettings::register(cx);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        local_history::init(directory.path().join("history"), cx);
        init(directory.path().join("shelf"), cx);
        project::trusted_worktrees::init(Default::default(), cx);
    });
    set_trusted(true, cx);
    directory
}

fn set_trusted(is_trusted: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.session.get_or_insert_default().trust_all_worktrees = Some(is_trusted);
            });
        });
    });
}

fn git(directory: &Path, arguments: &[&str]) -> String {
    let output = smol::block_on(
        util::command::new_command("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(arguments)
            .current_dir(directory)
            .output(),
    )
    .unwrap();
    assert!(output.status.success(), "{arguments:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn create_repository(root: &Path, files: &[(&str, &str)]) {
    for (path, content) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "one"]);
}

async fn wait_until(cx: &mut TestAppContext, mut is_done: impl FnMut(&mut TestAppContext) -> bool) {
    for _ in 0..200 {
        cx.run_until_parked();
        if is_done(cx) {
            return;
        }
        cx.background_executor
            .timer(Duration::from_millis(50))
            .await;
    }
    panic!("timed out");
}

async fn open_project(
    root: &Path,
    repositories: usize,
    cx: &mut TestAppContext,
) -> Entity<Project> {
    let fs = RealFs::new(None, cx.executor());
    let project = Project::test(fs, [root], cx).await;
    wait_until(cx, |cx| {
        project.read_with(cx, |project, cx| {
            project.git_store().read(cx).repositories().len() == repositories
        })
    })
    .await;
    project
}

fn repository_at(
    project: &Entity<Project>,
    root: &Path,
    cx: &mut TestAppContext,
) -> Entity<Repository> {
    project.read_with(cx, |project, cx| {
        project
            .git_store()
            .read(cx)
            .repositories()
            .values()
            .find(|repository| *repository.read(cx).work_directory_abs_path == *root)
            .cloned()
            .unwrap()
    })
}

async fn open_buffer(
    project: &Entity<Project>,
    path: &Path,
    cx: &mut TestAppContext,
) -> Entity<Buffer> {
    project
        .update(cx, |project, cx| project.open_local_buffer(path, cx))
        .await
        .unwrap()
}

fn read(path: PathBuf) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[gpui::test]
async fn open_files_are_saved_and_operations_are_recorded(cx: &mut TestAppContext) {
    let directory = init_test(cx);
    let root = directory.path().canonicalize().unwrap().join("repo");
    create_repository(&root, &[("a.txt", "one\n"), ("b.txt", "one\n")]);
    let project = open_project(&root, 1, cx).await;
    let repository = repository_at(&project, &root, cx);
    let events = cx.update(|cx| events(cx)).unwrap();
    let changes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let _subscription = cx.update({
        let changes = changes.clone();
        |cx| {
            cx.subscribe(&events, move |_, _: &ShelvesChanged, _| {
                changes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            })
        }
    });

    let buffer = open_buffer(&project, &root.join("a.txt"), cx).await;
    let other = open_buffer(&project, &root.join("b.txt"), cx).await;
    for buffer in [&buffer, &other] {
        buffer.update(cx, |buffer, cx| {
            buffer.edit([(0..0, "unsaved\n")], None, cx)
        });
    }
    let outcome = cx
        .update(|cx| {
            shelve(
                &project,
                &repository,
                "Name".into(),
                vec![repo_path("a.txt")],
                cx,
            )
        })
        .await
        .unwrap();
    assert_eq!(outcome.reverted, ["a.txt"]);
    assert_eq!(read(root.join("a.txt")), "one\n");
    assert_eq!(
        read(root.join("b.txt")),
        "one\n",
        "only selected files are saved"
    );
    wait_until(cx, |cx| {
        buffer.read_with(cx, |buffer, _| {
            buffer.text() == "one\n" && !buffer.is_dirty()
        })
    })
    .await;
    other.read_with(cx, |buffer, _| assert!(buffer.is_dirty()));
    assert_eq!(changes.load(std::sync::atomic::Ordering::SeqCst), 1);

    let outcome = cx
        .update(|cx| {
            unshelve(
                &project,
                &repository,
                outcome.shelf.id.clone(),
                vec![repo_path("a.txt")],
                true,
                cx,
            )
        })
        .await
        .unwrap();
    assert_eq!(outcome.applied, ["a.txt"]);
    assert_eq!(read(root.join("a.txt")), "unsaved\none\n");
    wait_until(cx, |cx| {
        buffer.read_with(cx, |buffer, _| buffer.text() == "unsaved\none\n")
    })
    .await;
    let store = cx.update(|cx| store_of(repository.read(cx), cx)).unwrap();
    assert_eq!(store.list().unwrap().shelves, vec![]);
    assert!(store.root().starts_with(directory.path().join("shelf")));

    let history = cx
        .update(|cx| LocalHistory::for_project(&project, cx))
        .unwrap();
    let entries = history
        .read_with(cx, |history, _| history.store().clone())
        .list(&root, "a.txt")
        .unwrap();
    let labels: Vec<_> = entries
        .iter()
        .filter(|entry| entry.is_label())
        .map(|entry| entry.label.to_string())
        .collect();
    assert_eq!(
        labels,
        [
            "After unshelve",
            "Before unshelve",
            "After shelve",
            "Before shelve"
        ]
    );
}

#[gpui::test]
async fn files_that_cannot_be_saved_stop_the_operation(cx: &mut TestAppContext) {
    let directory = init_test(cx);
    let root = directory.path().canonicalize().unwrap().join("repo");
    create_repository(&root, &[("a.txt", "one\n")]);
    let project = open_project(&root, 1, cx).await;
    let repository = repository_at(&project, &root, cx);
    let buffer = open_buffer(&project, &root.join("a.txt"), cx).await;
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "unsaved\n")], None, cx)
    });
    std::fs::write(root.join("a.txt"), "from outside\n").unwrap();
    wait_until(cx, |cx| {
        buffer.read_with(cx, |buffer, _| buffer.has_conflict())
    })
    .await;
    let shelve_it = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            shelve(
                &project,
                &repository,
                "Name".into(),
                vec![repo_path("a.txt")],
                cx,
            )
        })
    };
    let error = shelve_it(cx).await.unwrap_err().to_string();
    assert!(error.contains("on disk and in the editor"), "{error}");
    assert_eq!(read(root.join("a.txt")), "from outside\n");
    buffer.read_with(cx, |buffer, _| assert_eq!(buffer.text(), "unsaved\none\n"));

    std::fs::remove_file(root.join("a.txt")).unwrap();
    wait_until(cx, |cx| {
        buffer.read_with(cx, |buffer, _| {
            buffer.file().unwrap().disk_state().is_deleted() && !buffer.has_conflict()
        })
    })
    .await;
    let error = shelve_it(cx).await.unwrap_err().to_string();
    assert!(error.contains("was deleted but has unsaved"), "{error}");
    assert!(!root.join("a.txt").exists());
    let store = cx.update(|cx| store_of(repository.read(cx), cx)).unwrap();
    assert_eq!(store.list().unwrap().shelves, vec![]);
}

#[gpui::test]
async fn a_project_in_a_subfolder_and_one_with_several_repositories(cx: &mut TestAppContext) {
    let directory = init_test(cx);
    let root = directory.path().canonicalize().unwrap().join("repo");
    create_repository(
        &root,
        &[("folder/a.txt", "one\n"), ("outside.txt", "one\n")],
    );
    std::fs::write(root.join("folder/a.txt"), "two\n").unwrap();
    std::fs::write(root.join("outside.txt"), "two\n").unwrap();
    let project = open_project(&root.join("folder"), 1, cx).await;
    let repository = repository_at(&project, &root, cx);
    let paths = vec![repo_path("folder/a.txt"), repo_path("outside.txt")];
    let outcome = cx
        .update(|cx| shelve(&project, &repository, "Name".into(), paths.clone(), cx))
        .await
        .unwrap();
    assert_eq!(git(&root, &["status", "--porcelain"]), "");
    cx.update(|cx| {
        unshelve(
            &project,
            &repository,
            outcome.shelf.id.clone(),
            paths,
            false,
            cx,
        )
    })
    .await
    .unwrap();
    assert_eq!(
        git(&root, &["status", "--porcelain"]),
        " M folder/a.txt\n M outside.txt\n"
    );

    let parent = directory.path().canonicalize().unwrap().join("parent");
    for name in ["first", "second"] {
        create_repository(&parent.join(name), &[("a.txt", "one\n")]);
        std::fs::write(parent.join(name).join("a.txt"), name).unwrap();
    }
    let project = open_project(&parent, 2, cx).await;
    for name in ["first", "second"] {
        let repository = repository_at(&project, &parent.join(name), cx);
        cx.update(|cx| {
            shelve(
                &project,
                &repository,
                name.into(),
                vec![repo_path("a.txt")],
                cx,
            )
        })
        .await
        .unwrap();
        let store = cx.update(|cx| store_of(repository.read(cx), cx)).unwrap();
        let shelves = store.list().unwrap().shelves;
        assert_eq!(shelves.len(), 1, "every repository has its own shelves");
        assert_eq!(
            store
                .file_content(&shelves[0].id, "a.txt", crate::ShelfSide::Shelved)
                .unwrap(),
            Some(name.as_bytes().to_vec())
        );
    }
}

#[gpui::test]
async fn an_untrusted_project_is_left_alone(cx: &mut TestAppContext) {
    let directory = init_test(cx);
    set_trusted(false, cx);
    let root = directory.path().canonicalize().unwrap().join("repo");
    create_repository(&root, &[("a.txt", "one\n")]);
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    let project = open_project(&root, 1, cx).await;
    let repository = repository_at(&project, &root, cx);
    let error = cx
        .update(|cx| {
            shelve(
                &project,
                &repository,
                "Name".into(),
                vec![repo_path("a.txt")],
                cx,
            )
        })
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("Trust the project"), "{error}");
    assert_eq!(read(root.join("a.txt")), "two\n");
}
