use super::*;
use crate::{HistoryEntry, LABEL_DELETED};
use askpass::AskPassDelegate;
use fs::{FakeFs, RealFs, RemoveOptions};
use git::{
    repository::{ResetMode, repo_path},
    status::{FileStatus, StatusCode, TrackedStatus},
};
use gpui::{TestAppContext, UpdateGlobal as _};
use language::{FakeLspAdapter, rust_lang};
use serde_json::json;
use std::path::Path;
use text::Rope;
use util::rel_path::rel_path;

/// In every file that must not be copied.
const SECRET: &str = "SECRET";

struct Fixture {
    directory: tempfile::TempDir,
}

impl Fixture {
    fn new(cx: &mut TestAppContext) -> Self {
        let directory = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            release_channel::init(semver::Version::new(0, 0, 0), cx);
            init(directory.path().join("history"), cx);
        });
        Self { directory }
    }

    fn store_dir(&self) -> PathBuf {
        self.directory.path().join("history")
    }

    /// Everything the store has on disk.
    fn stored_text(&self) -> String {
        fn read(path: &Path, text: &mut String) {
            for entry in std::fs::read_dir(path).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    read(&path, text);
                } else {
                    text.push_str(&String::from_utf8_lossy(&std::fs::read(path).unwrap()));
                }
            }
        }
        let mut text = String::new();
        if self.store_dir().exists() {
            read(&self.store_dir(), &mut text);
        }
        text
    }
}

fn change_settings(
    cx: &mut TestAppContext,
    change: impl FnOnce(&mut settings::LocalHistorySettingsContent),
) {
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                change(content.local_history.get_or_insert_default())
            });
        });
    });
    cx.run_until_parked();
}

fn history(project: &Entity<Project>, cx: &mut TestAppContext) -> Entity<LocalHistory> {
    cx.update(|cx| LocalHistory::for_project(project, cx))
        .unwrap()
}

fn entries(
    project: &Entity<Project>,
    root: &str,
    path: &str,
    cx: &mut TestAppContext,
) -> Vec<HistoryEntry> {
    cx.run_until_parked();
    let history = history(project, cx);
    let store = history.read_with(cx, |history, _| history.store().clone());
    store.list(Path::new(root), path).unwrap()
}

/// Labels and contents, newest first.
fn listed(
    project: &Entity<Project>,
    root: &str,
    path: &str,
    cx: &mut TestAppContext,
) -> Vec<(String, String)> {
    let entries = entries(project, root, path, cx);
    let history = history(project, cx);
    let store = history.read_with(cx, |history, _| history.store().clone());
    entries
        .into_iter()
        .map(|entry| {
            let content = entry
                .content_id()
                .map(|id| store.content(Path::new(root), id).unwrap())
                .unwrap_or_default();
            (entry.label.to_string(), String::from_utf8(content).unwrap())
        })
        .collect()
}

fn pairs(listed: &[(String, String)]) -> Vec<(&str, &str)> {
    listed
        .iter()
        .map(|(label, content)| (label.as_str(), content.as_str()))
        .collect()
}

fn project_path(project: &Entity<Project>, path: &str, cx: &mut TestAppContext) -> ProjectPath {
    project.read_with(cx, |project, cx| ProjectPath {
        worktree_id: project.visible_worktrees(cx).next().unwrap().read(cx).id(),
        path: rel_path(path).into(),
    })
}

async fn open(project: &Entity<Project>, path: &str, cx: &mut TestAppContext) -> Entity<Buffer> {
    let path = project_path(project, path, cx);
    project
        .update(cx, |project, cx| project.open_buffer(path, cx))
        .await
        .unwrap()
}

fn type_text(buffer: &Entity<Buffer>, text: &str, cx: &mut TestAppContext) {
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(buffer.len()..buffer.len(), text)], None, cx);
    });
}

async fn save(project: &Entity<Project>, buffer: &Entity<Buffer>, cx: &mut TestAppContext) {
    project
        .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
        .await
        .unwrap();
}

async fn delete(project: &Entity<Project>, path: &str, trash: bool, cx: &mut TestAppContext) {
    let path = project_path(project, path, cx);
    if trash {
        project
            .update(cx, |project, cx| project.trash_file(path, cx))
            .unwrap()
            .await
            .unwrap();
    } else {
        project
            .update(cx, |project, cx| project.delete_file(path, cx))
            .unwrap()
            .await
            .unwrap();
    }
}

async fn write(fs: &FakeFs, path: &str, content: &str) {
    fs.save(Path::new(path), &Rope::from(content), LineEnding::Unix)
        .await
        .unwrap_or_else(|error| panic!("{path}: {error}"));
}

#[gpui::test]
async fn opening_a_project_copies_nothing(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/root", json!({ "a.txt": "a", "src": { "b.rs": "b" } }))
        .await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    let _buffer = open(&project, "a.txt", cx).await;
    cx.executor().advance_clock(Duration::from_secs(60));
    cx.run_until_parked();
    assert!(!fixture.store_dir().exists());

    // A folder added later is not copied either.
    fs.insert_tree("/other", json!({ "c.txt": "c" })).await;
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree("/other", true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    assert!(!fixture.store_dir().exists());
}

#[gpui::test]
async fn records_the_original_and_every_save(cx: &mut TestAppContext) {
    let _fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/root", json!({ "src": { "a.rs": "one\n" } }))
        .await;
    fs.insert_file("/root/windows.txt", b"\xEF\xBB\xBFone\r\n".to_vec())
        .await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    let buffer = open(&project, "src/a.rs", cx).await;
    // Saved at once, so the file on disk has changed before the original is recorded.
    type_text(&buffer, "two\n", cx);
    type_text(&buffer, "three\n", cx);
    save(&project, &buffer, cx).await;
    assert_eq!(
        pairs(&listed(&project, "/root", "src/a.rs", cx)),
        [
            (LABEL_SAVED, "one\ntwo\nthree\n"),
            (LABEL_ORIGINAL, "one\n")
        ]
    );
    type_text(&buffer, "four\n", cx);
    save(&project, &buffer, cx).await;
    // Unchanged.
    save(&project, &buffer, cx).await;
    assert_eq!(
        pairs(&listed(&project, "/root", "src/a.rs", cx)),
        [
            (LABEL_SAVED, "one\ntwo\nthree\nfour\n"),
            (LABEL_SAVED, "one\ntwo\nthree\n"),
            (LABEL_ORIGINAL, "one\n")
        ]
    );

    // An edit that is never saved leaves the original behind, once.
    let buffer = open(&project, "windows.txt", cx).await;
    type_text(&buffer, "two\n", cx);
    assert_eq!(
        pairs(&listed(&project, "/root", "windows.txt", cx)),
        [(LABEL_ORIGINAL, "\u{feff}one\r\n")]
    );
    save(&project, &buffer, cx).await;
    assert_eq!(
        pairs(&listed(&project, "/root", "windows.txt", cx)),
        [
            (LABEL_SAVED, "\u{feff}one\r\ntwo\r\n"),
            (LABEL_ORIGINAL, "\u{feff}one\r\n")
        ]
    );
}

#[gpui::test]
async fn keystrokes_after_the_first_do_no_work(cx: &mut TestAppContext) {
    let _fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/root", json!({ "a.rs": "one\n" })).await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    let buffer = open(&project, "a.rs", cx).await;
    let history = history(&project, cx);
    assert_eq!(
        history.read_with(cx, |history, _| history.unedited_buffers.len()),
        1
    );
    type_text(&buffer, "x", cx);
    cx.run_until_parked();
    assert!(history.read_with(cx, |history, _| history.unedited_buffers.is_empty()));
}

#[gpui::test]
async fn records_changes_made_by_others(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/root",
        json!({ "a.txt": "1", "never-recorded.txt": "x", "dir": { "b.txt": "1" } }),
    )
    .await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    write(&fs, "/root/a.txt", "2").await;
    write(&fs, "/root/dir/b.txt", "2").await;
    write(&fs, "/root/dir/new.txt", "new").await;
    fs.insert_file("/root/binary", vec![0, 1, 2]).await;
    fs.insert_file("/root/latin1.txt", b"caf\xE9".to_vec())
        .await;
    fs.insert_file("/root/large.txt", vec![b'x'; MAX_FILE_BYTES as usize + 1])
        .await;
    cx.run_until_parked();
    let all = entries(&project, "/root", "", cx);
    let mut paths: Vec<_> = all.iter().map(|entry| entry.path.as_ref()).collect();
    paths.sort();
    assert_eq!(paths, ["a.txt", "dir/b.txt", "dir/new.txt"]);
    assert!(
        all.iter()
            .all(|entry| entry.label.as_ref() == LABEL_EXTERNAL_CHANGE)
    );

    fs.remove_file(Path::new("/root/never-recorded.txt"), Default::default())
        .await
        .unwrap();
    fs.remove_dir(
        Path::new("/root/dir"),
        RemoveOptions {
            recursive: true,
            ignore_if_not_exists: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        pairs(&listed(&project, "/root", "dir/b.txt", cx)),
        [(LABEL_DELETED, "2"), (LABEL_EXTERNAL_CHANGE, "2")]
    );
    assert!(entries(&project, "/root", "never-recorded.txt", cx).is_empty());
    assert!(!fixture.stored_text().contains("latin1.txt"));
}

#[gpui::test]
async fn records_files_before_they_are_deleted(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/root",
        json!({
            ".gitignore": "*.log\nbuild\n",
            "a.txt": "a",
            "dir": {
                "b.txt": "b\r\n",
                "sub": { "c.txt": "c", ".env": SECRET, ".env.local": SECRET },
                "debug.log": SECRET,
                "build": { "out.txt": SECRET },
                ".git": { "HEAD": SECRET },
                "CVS": { "Entries": SECRET },
            },
        }),
    )
    .await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    delete(&project, "a.txt", true, cx).await;
    delete(&project, "dir", false, cx).await;
    assert!(!fs.is_dir(Path::new("/root/dir")).await);
    assert_eq!(
        pairs(&listed(&project, "/root", "a.txt", cx)),
        [(LABEL_DELETED, "a")]
    );
    let mut deleted = listed(&project, "/root", "dir", cx);
    deleted.sort();
    assert_eq!(
        pairs(&deleted),
        [(LABEL_DELETED, "b\r\n"), (LABEL_DELETED, "c")]
    );
    assert!(!fixture.stored_text().contains(SECRET));
}

#[gpui::test]
async fn never_copies_ignored_or_private_files(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/root",
        json!({
            ".git": { "config": "" },
            ".gitignore": "ignored.txt\n/build/\n",
            "a.txt": "a",
            "ignored.txt": SECRET,
            ".env": SECRET,
            "build": { "out.txt": SECRET },
            "keys": { "server.pem": SECRET, "id.key": SECRET },
            "CVS": { "excluded.txt": SECRET },
            "nested": { ".gitignore": "*\n!keep.txt\n", "keep.txt": "keep", "other.txt": SECRET },
            "excluded-by-name": { "x.txt": SECRET },
        }),
    )
    .await;
    fs.insert_tree("/outside", json!({ "linked.txt": SECRET }))
        .await;
    fs.create_symlink(Path::new("/root/link.txt"), "/outside/linked.txt".into())
        .await
        .unwrap();
    fs.create_symlink(Path::new("/root/env-link.txt"), "/root/.env".into())
        .await
        .unwrap();
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                let worktree = &mut content.project.worktree;
                worktree.file_scan_exclusions =
                    Some(vec!["**/CVS".to_string(), "**/excluded-by-name".to_string()].into());
                worktree.private_files =
                    Some(vec!["**/.env*".to_string(), "**/*.pem".into(), "keys".into()].into());
            });
        });
    });
    let secrets = [
        "ignored.txt",
        ".env",
        "build/out.txt",
        "keys/server.pem",
        "keys/id.key",
        "CVS/excluded.txt",
        "nested/other.txt",
        "excluded-by-name/x.txt",
        "link.txt",
        "env-link.txt",
        ".git/config",
    ];
    fs.set_status_for_repo(
        Path::new("/root/.git"),
        &[
            "a.txt",
            "ignored.txt",
            ".env",
            "keys/server.pem",
            "link.txt",
        ]
        .map(|path| {
            (
                path,
                FileStatus::Tracked(TrackedStatus {
                    index_status: StatusCode::Unmodified,
                    worktree_status: StatusCode::Modified,
                }),
            )
        }),
    );
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    cx.run_until_parked();

    // First edit and save.
    for path in secrets {
        let buffer = open(&project, path, cx).await;
        type_text(&buffer, "SECRET edited", cx);
        cx.run_until_parked();
        // The fake file system cannot write through links; the test with a real one does.
        if !path.contains("link") {
            save(&project, &buffer, cx).await;
            cx.run_until_parked();
        }
    }
    // Changes made by others.
    for path in secrets {
        let path = match path {
            "link.txt" => "/outside/linked.txt".to_string(),
            "env-link.txt" => continue,
            path => format!("/root/{path}"),
        };
        write(&fs, &path, "SECRET from outside").await;
    }
    cx.run_until_parked();
    assert!(entries(&project, "/root", "", cx).is_empty());

    // Git operations.
    let repository = project.read_with(cx, |project, cx| project.active_repository(cx).unwrap());
    repository
        .update(cx, |repository, _| {
            repository.change_branch("feature".to_string())
        })
        .await
        .unwrap()
        .unwrap();
    let recorded = listed(&project, "/root", "", cx);
    assert_eq!(recorded.len(), 3, "{recorded:?}");
    assert_eq!(
        pairs(&recorded)[2],
        ("Before Git checkout", "a"),
        "{recorded:?}"
    );

    // Deletions. Excluded files have no entry to delete.
    for path in ["ignored.txt", ".env", "keys", "nested", "link.txt", "build"] {
        delete(&project, path, false, cx).await;
    }
    let deleted = listed(&project, "/root", "nested", cx);
    assert_eq!(pairs(&deleted)[0], (LABEL_DELETED, "keep"));
    assert_eq!(
        deleted
            .iter()
            .filter(|(label, _)| label == LABEL_DELETED)
            .count(),
        1
    );
    let stored_text = fixture.stored_text();
    assert!(!stored_text.contains(SECRET));
    for path in secrets {
        assert!(!stored_text.contains(path), "{path}");
    }
}

#[gpui::test]
async fn notices_a_changed_gitignore_before_the_project_does(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/root", json!({ "a.txt": "a", "b.txt": "b" }))
        .await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    let buffer = open(&project, "a.txt", cx).await;
    fs.pause_events();
    write(&fs, "/root/.gitignore", "a.txt\nb.txt\n").await;
    type_text(&buffer, SECRET, cx);
    save(&project, &buffer, cx).await;
    delete(&project, "b.txt", true, cx).await;
    cx.run_until_parked();
    assert!(!fixture.store_dir().exists());
}

#[gpui::test]
async fn never_copies_its_own_store(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    // A project that contains the data folder.
    let fs = FakeFs::new(cx.executor());
    let root = fixture.directory.path().to_path_buf();
    fs.insert_tree(&root, json!({ "history": { "index": "x" }, "a.txt": "a" }))
        .await;
    let project = Project::test(fs.clone(), [root.as_path()], cx).await;
    write(&fs, root.join("history/index").to_str().unwrap(), "own").await;
    write(&fs, root.join("a.txt").to_str().unwrap(), "b").await;
    let recorded = listed(&project, root.to_str().unwrap(), "", cx);
    assert_eq!(pairs(&recorded), [(LABEL_EXTERNAL_CHANGE, "b")]);
}

#[gpui::test]
async fn records_nothing_when_turned_off(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/root",
        json!({ ".git": {}, "a.txt": "a", "b.txt": "b", "c.txt": "c" }),
    )
    .await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    write(&fs, "/root/a.txt", "before").await;
    cx.run_until_parked();
    let stored_text = fixture.stored_text();
    assert!(stored_text.contains("before"));

    change_settings(cx, |settings| settings.enabled = Some(false));
    let buffer = open(&project, "a.txt", cx).await;
    type_text(&buffer, "typed", cx);
    save(&project, &buffer, cx).await;
    write(&fs, "/root/b.txt", "changed").await;
    delete(&project, "c.txt", true, cx).await;
    let repository = project.read_with(cx, |project, cx| project.active_repository(cx).unwrap());
    repository
        .update(cx, |repository, _| {
            repository.change_branch("x".to_string())
        })
        .await
        .unwrap()
        .unwrap();
    let history = history(&project, cx);
    let label = history.update(cx, |history, cx| history.put_label("label".into(), cx));
    assert!(label.await.is_err());
    cx.run_until_parked();
    assert_eq!(fixture.stored_text(), stored_text);
    assert_eq!(entries(&project, "/root", "a.txt", cx).len(), 1);

    change_settings(cx, |settings| settings.enabled = Some(true));
    write(&fs, "/root/b.txt", "again").await;
    assert_eq!(entries(&project, "/root", "b.txt", cx).len(), 1);
}

#[gpui::test]
async fn changed_limits_apply_without_a_restart(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/root", json!({})).await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    for index in 0..12 {
        let content = format!("{index}{}", "x".repeat(2_000_000));
        write(&fs, &format!("/root/{index}.txt"), &content).await;
        cx.run_until_parked();
    }
    assert_eq!(entries(&project, "/root", "", cx).len(), 12);
    // Raised to the least allowed, 16 MB.
    change_settings(cx, |settings| settings.max_project_size_mb = Some(1));
    let limits = cx.update(|cx| LocalHistorySettings::get_global(cx).limits);
    assert_eq!(limits.project_bytes, 16 * 1024 * 1024);
    let left = entries(&project, "/root", "", cx);
    assert_eq!(left.len(), 7);
    assert_eq!(left[0].path.as_ref(), "11.txt");
    assert!(fixture.stored_text().len() < 16 * 1024 * 1024);
}

#[gpui::test]
async fn records_around_git_operations(cx: &mut TestAppContext) {
    let _fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/root",
        json!({ ".git": {}, "changed.txt": "uncommitted", "same.txt": "committed" }),
    )
    .await;
    fs.set_head_for_repo(
        Path::new("/root/.git"),
        &[
            ("changed.txt", "committed".to_string()),
            ("same.txt", "committed".to_string()),
        ],
        "sha",
    );
    fs.set_index_for_repo(
        Path::new("/root/.git"),
        &[
            ("changed.txt", "committed".to_string()),
            ("same.txt", "committed".to_string()),
        ],
    );
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    cx.run_until_parked();
    let repository = project.read_with(cx, |project, cx| project.active_repository(cx).unwrap());

    repository
        .update(cx, |repository, cx| {
            repository.checkout_files(Some("HEAD"), vec![repo_path("changed.txt")], cx)
        })
        .await
        .unwrap();
    let recorded = listed(&project, "/root", "", cx);
    assert_eq!(
        pairs(&recorded)[pairs(&recorded).len() - 2..],
        [
            ("Before Git rollback", ""),
            ("Before Git rollback", "uncommitted"),
        ]
    );
    assert!(pairs(&recorded).contains(&("After Git rollback", "")));
    assert!(pairs(&recorded).contains(&(LABEL_EXTERNAL_CHANGE, "committed")));
    let entries = entries(&project, "/root", "changed.txt", cx);
    let [.., label, snapshot] = entries.as_slice() else {
        panic!("{entries:?}");
    };
    assert!(label.is_label() && snapshot.timestamp_ms < label.timestamp_ms);

    // Operations that fail have rewritten nothing, but could have.
    for merge in [true, false] {
        repository
            .update(cx, |repository, _| {
                if merge {
                    repository.merge_branch("unknown".to_string())
                } else {
                    repository.rebase_onto("unknown".to_string())
                }
            })
            .await
            .unwrap()
            .unwrap_err();
    }
    repository
        .update(cx, |repository, _| {
            repository.create_branch("new".to_string(), None)
        })
        .await
        .unwrap()
        .unwrap();
    let recorded = listed(&project, "/root", "", cx);
    let labels: Vec<_> = pairs(&recorded)
        .iter()
        .take(4)
        .map(|(label, _)| *label)
        .collect();
    assert_eq!(
        labels,
        [
            "After Git rebase",
            "Before Git rebase",
            "After Git merge",
            "Before Git merge"
        ],
        "a new branch at the current commit rewrites nothing"
    );
}

#[gpui::test]
async fn operations_go_on_when_recording_fails(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    // The store cannot be created where a file is.
    std::fs::write(fixture.store_dir(), "in the way").unwrap();
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/root", json!({ ".git": {}, "a.txt": "a", "b.txt": "b" }))
        .await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    delete(&project, "a.txt", true, cx).await;
    assert!(!fs.is_file(Path::new("/root/a.txt")).await);
    let buffer = open(&project, "b.txt", cx).await;
    type_text(&buffer, "typed", cx);
    save(&project, &buffer, cx).await;
    assert_eq!(fs.load(Path::new("/root/b.txt")).await.unwrap(), "btyped");
    let repository = project.read_with(cx, |project, cx| project.active_repository(cx).unwrap());
    repository
        .update(cx, |repository, _| {
            repository.change_branch("x".to_string())
        })
        .await
        .unwrap()
        .unwrap();
    let history = history(&project, cx);
    let label = history.update(cx, |history, cx| history.put_label("label".into(), cx));
    label.await.unwrap_err();
}

#[gpui::test]
async fn bounds_batches_and_deletions(cx: &mut TestAppContext) {
    let _fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/root", json!({ "dir": {} })).await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    fs.pause_events();
    for index in 0..2_100 {
        fs.insert_file(format!("/root/dir/{index}.txt"), b"x".to_vec())
            .await;
    }
    fs.unpause_events_and_flush();
    assert_eq!(
        entries(&project, "/root", "", cx).len(),
        MAX_FILES_PER_BATCH
    );
    // Without the files that have a history, which are marked as deleted in any case.
    let history = history(&project, cx);
    history
        .update(cx, |history, cx| history.clear(cx))
        .await
        .unwrap();
    delete(&project, "dir", true, cx).await;
    assert_eq!(
        entries(&project, "/root", "", cx).len(),
        MAX_FILES_PER_DELETION
    );
}

#[gpui::test]
async fn copies_a_growing_log_only_now_and_then(cx: &mut TestAppContext) {
    let _fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/root", json!({})).await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    let mut content = "x".repeat(640 * 1024);
    for _ in 0..20 {
        content.push('x');
        write(&fs, "/root/out.log", &content).await;
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
    }
    assert_eq!(entries(&project, "/root", "", cx).len(), 1);
    cx.executor().advance_clock(Duration::from_secs(10));
    let recorded = entries(&project, "/root", "", cx);
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].size, content.len() as u64, "the last content");
}

#[gpui::test]
async fn labels_every_folder_and_clears_only_this_project(cx: &mut TestAppContext) {
    let _fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    for root in ["/one", "/two", "/three"] {
        fs.insert_tree(root, json!({ "a.txt": "a" })).await;
    }
    let project = Project::test(fs.clone(), ["/one".as_ref(), "/two".as_ref()], cx).await;
    let other_project = Project::test(fs.clone(), ["/three".as_ref()], cx).await;
    write(&fs, "/three/a.txt", "b").await;
    let history = history(&project, cx);
    history
        .update(cx, |history, cx| history.put_label("Release".into(), cx))
        .await
        .unwrap();
    for root in ["/one", "/two"] {
        assert_eq!(
            pairs(&listed(&project, root, "a.txt", cx)),
            [("Release", "")]
        );
    }
    history
        .update(cx, |history, cx| history.clear(cx))
        .await
        .unwrap();
    for root in ["/one", "/two"] {
        assert!(entries(&project, root, "", cx).is_empty());
    }
    assert_eq!(entries(&other_project, "/three", "", cx).len(), 1);
}

#[gpui::test]
async fn a_save_is_recorded_although_the_project_closes(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/root", json!({ "a.txt": "a" })).await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    let buffer = open(&project, "a.txt", cx).await;
    type_text(&buffer, "last words", cx);
    save(&project, &buffer, cx).await;
    drop((project, buffer));
    cx.update(|_| {});
    cx.run_until_parked();
    assert!(fixture.stored_text().contains("last words"));
    cx.update(|cx| assert!(cx.global::<LocalHistories>().by_project.is_empty()));
}

#[gpui::test]
async fn records_files_before_a_refactoring(cx: &mut TestAppContext) {
    let _fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/root", json!({ "one.rs": "const ONE: usize = 1;" }))
        .await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    let languages = project.read_with(cx, |project, _| project.languages().clone());
    languages.add(rust_lang());
    let mut servers = languages.register_fake_lsp(
        "Rust",
        FakeLspAdapter {
            capabilities: lsp::ServerCapabilities {
                rename_provider: Some(lsp::OneOf::Left(true)),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let (buffer, _handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp("/root/one.rs", cx)
        })
        .await
        .unwrap();
    let server = servers.next().await.unwrap();
    cx.run_until_parked();
    server.set_request_handler::<lsp::request::Rename, _, _>(|params, _| async move {
        let range = lsp::Range::new(lsp::Position::new(0, 6), lsp::Position::new(0, 9));
        let edit = lsp::TextEdit::new(range, params.new_name);
        let uri = params.text_document_position.text_document.uri;
        Ok(Some(lsp::WorkspaceEdit {
            changes: Some([(uri, vec![edit])].into_iter().collect()),
            ..Default::default()
        }))
    });
    project
        .update(cx, |project, cx| {
            project.perform_rename(buffer.clone(), 7, "THREE".to_string(), None, cx)
        })
        .await
        .unwrap();
    save(&project, &buffer, cx).await;
    assert_eq!(
        pairs(&listed(&project, "/root", "one.rs", cx)),
        [
            (LABEL_SAVED, "const THREE: usize = 1;"),
            ("Before refactoring: Rename", "const ONE: usize = 1;"),
            (LABEL_ORIGINAL, "const ONE: usize = 1;"),
        ]
    );
}

async fn git(directory: &Path, arguments: &[&str]) {
    let output = smol::process::Command::new("git")
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
        .args(arguments)
        .current_dir(directory)
        .output()
        .await
        .unwrap();
    assert!(output.status.success(), "{arguments:?}: {output:?}");
}

async fn restore(
    project: &Entity<Project>,
    path: &str,
    entry: &HistoryEntry,
    deleted: bool,
    cx: &mut TestAppContext,
) -> Result<()> {
    let content = entry.content_id().unwrap();
    let history = history(project, cx);
    history
        .update(cx, |history, cx| {
            history.restore(
                project,
                Path::new("/root").into(),
                path.into(),
                content,
                deleted,
                cx,
            )
        })
        .await
}

#[gpui::test]
async fn restores_through_the_open_buffer(cx: &mut TestAppContext) {
    let _fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/root", json!({})).await;
    fs.insert_file("/root/a.txt", b"\xEF\xBB\xBFone\r\ntwo\r\n".to_vec())
        .await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    let buffer = open(&project, "a.txt", cx).await;
    type_text(&buffer, "three\n", cx);
    save(&project, &buffer, cx).await;
    // Not saved, and only undoing brings it back.
    type_text(&buffer, "unsaved\n", cx);

    let original = entries(&project, "/root", "a.txt", cx).pop().unwrap();
    restore(&project, "a.txt", &original, false, cx)
        .await
        .unwrap();
    assert_eq!(
        fs.load_bytes(Path::new("/root/a.txt")).await.unwrap(),
        b"\xEF\xBB\xBFone\r\ntwo\r\n"
    );
    buffer.update(cx, |buffer, cx| {
        assert_eq!(buffer.text(), "one\ntwo\n");
        assert!(!buffer.is_dirty());
        buffer.undo(cx);
        assert_eq!(buffer.text(), "one\ntwo\nthree\nunsaved\n");
    });
    assert_eq!(
        listed(&project, "/root", "a.txt", cx)[0].0,
        LABEL_SAVED,
        "restoring is recorded like any other change"
    );
}

#[gpui::test]
async fn records_what_a_restore_replaces(cx: &mut TestAppContext) {
    let _fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/root", json!({ "a.txt": "1" })).await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    write(&fs, "/root/a.txt", "2").await;
    let revision = entries(&project, "/root", "a.txt", cx).remove(0);
    // As if the file had changed while the project was closed.
    change_settings(cx, |settings| settings.enabled = Some(false));
    write(&fs, "/root/a.txt", "unknown").await;
    cx.run_until_parked();
    change_settings(cx, |settings| settings.enabled = Some(true));
    restore(&project, "a.txt", &revision, false, cx)
        .await
        .unwrap();
    assert_eq!(
        pairs(&listed(&project, "/root", "a.txt", cx)),
        [
            (LABEL_SAVED, "2"),
            (LABEL_EXTERNAL_CHANGE, "unknown"),
            (LABEL_EXTERNAL_CHANGE, "2")
        ]
    );
}

#[gpui::test]
async fn restores_a_deleted_file_but_never_over_another(cx: &mut TestAppContext) {
    let _fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    // Line endings that a buffer cannot represent.
    let content = b"\xEF\xBB\xBFone\r\ntwo\nthree".to_vec();
    fs.insert_tree("/root", json!({ "dir": {} })).await;
    fs.insert_file("/root/dir/a.txt", content.clone()).await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    delete(&project, "dir", false, cx).await;
    let deleted = entries(&project, "/root", "dir/a.txt", cx).remove(0);
    restore(&project, "dir/a.txt", &deleted, true, cx)
        .await
        .unwrap();
    let path = Path::new("/root/dir/a.txt");
    assert_eq!(fs.load_bytes(path).await.unwrap(), content);

    write(&fs, "/root/dir/a.txt", "another").await;
    restore(&project, "dir/a.txt", &deleted, true, cx)
        .await
        .unwrap_err();
    assert_eq!(fs.load(path).await.unwrap(), "another");
}

/// With the real file system, watcher and Git.
#[gpui::test]
async fn records_stashes_and_checkouts_of_a_real_repository(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(cx);
    let directory = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(directory.path()).unwrap();
    std::fs::write(root.join("a.txt"), "committed\n").unwrap();
    std::fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
    git(&root, &["init", "--initial-branch=main"]).await;
    git(&root, &["add", "."]).await;
    git(&root, &["commit", "-m", "one"]).await;
    git(&root, &["checkout", "-b", "feature"]).await;
    std::fs::write(root.join("a.txt"), "feature\n").unwrap();
    git(&root, &["commit", "-am", "two"]).await;
    std::fs::write(root.join("a.txt"), "uncommitted\n").unwrap();
    std::fs::write(root.join(".env"), SECRET).unwrap();
    std::fs::write(root.join("ignored.txt"), SECRET).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join(".env"), root.join("link.txt")).unwrap();

    let fs: Arc<dyn Fs> = RealFs::new(None, cx.executor());
    let project = Project::test(fs, [root.as_path()], cx).await;
    let root_text = root.to_str().unwrap();
    let repository = {
        let mut found = None;
        for _ in 0..100 {
            cx.run_until_parked();
            found = project.read_with(cx, |project, cx| {
                project
                    .active_repository(cx)
                    .filter(|repository| repository.read(cx).status().next().is_some())
            });
            if found.is_some() {
                break;
            }
            cx.background_executor
                .timer(Duration::from_millis(50))
                .await;
        }
        found.unwrap()
    };
    assert!(!fixture.store_dir().exists(), "opening copies nothing");
    repository
        .update(cx, |repository, cx| repository.stash_tracked(None, cx))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "feature\n"
    );
    repository
        .update(cx, |repository, _| {
            repository.change_branch("main".to_string())
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "committed\n"
    );

    let recorded = listed(&project, root_text, "a.txt", cx);
    let recorded = pairs(&recorded);
    assert!(
        recorded.contains(&("Before Git stash", "uncommitted\n")),
        "{recorded:?}"
    );
    for label in [
        "Before Git stash",
        "After Git stash",
        "Before Git checkout",
        "After Git checkout",
    ] {
        assert!(recorded.contains(&(label, "")), "{recorded:?}");
    }

    #[cfg(unix)]
    {
        let buffer = open(&project, "link.txt", cx).await;
        type_text(&buffer, " edited", cx);
        save(&project, &buffer, cx).await;
        assert_eq!(
            std::fs::read_to_string(root.join(".env")).unwrap(),
            "SECRET edited"
        );
        delete(&project, "link.txt", false, cx).await;
        assert!(
            entries(&project, root_text, "link.txt", cx)
                .iter()
                .all(|entry| entry.is_label())
        );
    }
    for path in [".env", "ignored.txt"] {
        std::fs::write(root.join(path), "SECRET from outside").unwrap();
    }
    std::fs::write(root.join("a.txt"), "from outside\n").unwrap();
    for _ in 0..100 {
        if listed(&project, root_text, "a.txt", cx).contains(&(
            LABEL_EXTERNAL_CHANGE.to_string(),
            "from outside\n".to_string(),
        )) {
            break;
        }
        cx.background_executor
            .timer(Duration::from_millis(50))
            .await;
    }
    assert_eq!(
        pairs(&listed(&project, root_text, "a.txt", cx))[0],
        (LABEL_EXTERNAL_CHANGE, "from outside\n")
    );
    assert!(!fixture.stored_text().contains(SECRET));
}

#[gpui::test]
async fn records_resets_pulls_and_unstashes_of_a_real_repository(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let _fixture = Fixture::new(cx);
    let directory = tempfile::tempdir().unwrap();
    let directory = std::fs::canonicalize(directory.path()).unwrap();
    let origin = directory.join("origin");
    let root = directory.join("clone");
    std::fs::create_dir(&origin).unwrap();
    std::fs::write(origin.join("a.txt"), "one\n").unwrap();
    std::fs::write(origin.join("b.txt"), "one\n").unwrap();
    git(&origin, &["init", "--initial-branch=main"]).await;
    git(&origin, &["add", "."]).await;
    git(&origin, &["commit", "-m", "one"]).await;
    git(&directory, &["clone", "origin", "clone"]).await;
    std::fs::write(origin.join("b.txt"), "pulled\n").unwrap();
    git(&origin, &["commit", "-am", "two"]).await;
    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    git(&root, &["stash"]).await;
    std::fs::write(root.join("a.txt"), "local\n").unwrap();
    git(&root, &["commit", "-am", "local"]).await;

    let fs: Arc<dyn Fs> = RealFs::new(None, cx.executor());
    let project = Project::test(fs, [root.as_path()], cx).await;
    let root_text = root.to_str().unwrap();
    let mut repository = None;
    for _ in 0..100 {
        cx.run_until_parked();
        repository = project.read_with(cx, |project, cx| project.active_repository(cx));
        if repository.is_some() {
            break;
        }
        cx.background_executor
            .timer(Duration::from_millis(50))
            .await;
    }
    let repository = repository.unwrap();
    let assert_recorded = |operation: &str, cx: &mut TestAppContext| {
        let recorded = listed(&project, root_text, "a.txt", cx);
        let labels: Vec<_> = pairs(&recorded)
            .into_iter()
            .filter(|(label, text)| text.is_empty() && label.ends_with(operation))
            .map(|(label, _)| label.to_string())
            .collect();
        assert_eq!(
            labels,
            [format!("After {operation}"), format!("Before {operation}")],
            "{recorded:?}"
        );
    };

    repository
        .update(cx, |repository, cx| {
            repository.reset("HEAD~".to_string(), ResetMode::Mixed, cx)
        })
        .await
        .unwrap()
        .unwrap();
    assert_recorded("Git reset", cx);

    git(&root, &["checkout", "a.txt"]).await;
    repository
        .update(cx, |repository, cx| {
            let askpass = AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {});
            repository.pull(Some("main".into()), "origin".into(), false, askpass, cx)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("b.txt")).unwrap(),
        "pulled\n"
    );
    assert_recorded("Git pull", cx);

    repository
        .update(cx, |repository, cx| repository.stash_pop(None, cx))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "stashed\n"
    );
    assert_recorded("Git unstash", cx);
}

/// Run with `--ignored --nocapture`.
#[gpui::test]
#[ignore]
async fn benchmark_recording(cx: &mut TestAppContext) {
    let _fixture = Fixture::new(cx);
    let fs = FakeFs::new(cx.executor());
    let line = "let value = compute(argument, other_argument);\n";
    fs.insert_tree(
        "/root",
        json!({ "a.rs": line.repeat(200_000 / line.len()) }),
    )
    .await;
    fs.create_dir(Path::new("/root/src")).await.unwrap();
    for index in 0..500 {
        fs.insert_file(
            format!("/root/src/{index}.rs"),
            line.repeat(170).into_bytes(),
        )
        .await;
    }
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    let buffer = open(&project, "a.rs", cx).await;
    let history = history(&project, cx);

    let foreground =
        |name: &str, action: &mut dyn FnMut(&mut TestAppContext), cx: &mut TestAppContext| {
            let started = Instant::now();
            action(cx);
            println!(
                "foreground, {name}: {:.3} ms",
                started.elapsed().as_secs_f64() * 1000.0
            );
        };
    foreground(
        "first edit of a 200 KB file",
        &mut |cx| {
            history.update(cx, |history, cx| {
                history.on_buffer_event(
                    buffer.clone(),
                    &BufferEvent::Edited {
                        source: language::BufferEditSource::User,
                    },
                    cx,
                );
            });
        },
        cx,
    );
    let (buffer_store, path) = project.read_with(cx, |project, cx| {
        let file = buffer.read(cx).file().unwrap();
        let path = ProjectPath {
            worktree_id: file.worktree_id(cx),
            path: file.path().clone(),
        };
        (project.buffer_store().clone(), path)
    });
    let saved = buffer.read_with(cx, |buffer, _| SavedText {
        text: buffer.as_rope().clone(),
        line_ending: LineEnding::Unix,
        encoding: encoding_rs::UTF_8,
        has_bom: false,
    });
    for _ in 0..3 {
        foreground(
            "save of a 200 KB file",
            &mut |cx| {
                history.update(cx, |history, cx| {
                    for event in [
                        BufferStoreEvent::BufferSaving(path.clone()),
                        BufferStoreEvent::BufferSaved {
                            path: path.clone(),
                            saved: Some(saved.clone()),
                        },
                    ] {
                        history.on_buffer_store_event(buffer_store.clone(), &event, cx);
                    }
                });
            },
            cx,
        );
    }
    let changes: UpdatedEntriesSet = project.read_with(cx, |project, cx| {
        let worktree = project.visible_worktrees(cx).next().unwrap().read(cx);
        worktree
            .entries(false, 0)
            .filter(|entry| entry.is_file())
            .map(|entry| (entry.path.clone(), entry.id, PathChange::Updated))
            .collect()
    });
    assert_eq!(changes.len(), 501);
    let worktree_store = project.read_with(cx, |project, _| project.worktree_store());
    foreground(
        "batch of 500 changed files",
        &mut |cx| {
            history.update(cx, |history, cx| {
                history.on_worktree_store_event(
                    worktree_store.clone(),
                    &WorktreeStoreEvent::WorktreeUpdatedEntries(path.worktree_id, changes.clone()),
                    cx,
                );
            });
        },
        cx,
    );
    let started = Instant::now();
    cx.run_until_parked();
    println!(
        "background, all of the above: {:.1} ms",
        started.elapsed().as_secs_f64() * 1000.0
    );
}
