use super::*;
use crate::{PutLabelModal, recent_changes::RecentChanges};
use fs::{FakeFs, Fs as _};
use gpui::{Action as _, Modifiers, TestAppContext, VisualTestContext, size};
use language::{LineEnding, Point};
use local_history::{EntryKind, LABEL_DELETED, LABEL_EXTERNAL_CHANGE, LABEL_ORIGINAL, LABEL_SAVED};
use project_panel::ProjectPanel;
use serde_json::json;
use util::rel_path::rel_path;
use workspace::{AppState, MultiWorkspace};
use zed_actions::local_history::{
    ClearHistory, PutLabel, RecentChanges as ShowRecentChanges, ShowHistory,
    ShowHistoryForSelection,
};

struct Fixture {
    _directory: tempfile::TempDir,
    store_dir: std::path::PathBuf,
    fs: Arc<FakeFs>,
    project: Entity<Project>,
    workspace: Entity<Workspace>,
}

fn init_app(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let state = AppState::test(cx);
        AppState::set_global(state, cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        project_panel::init(cx);
        crate::init(cx);
    });
}

async fn setup(
    files: serde_json::Value,
    cx: &mut TestAppContext,
) -> (Fixture, &mut VisualTestContext) {
    init_app(cx);
    let directory = tempfile::tempdir().unwrap();
    let store_dir = directory.path().join("history");
    cx.update(|cx| local_history::init(store_dir.clone(), cx));
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/root", files).await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    let (windows, cx) = cx.add_window_view({
        let project = project.clone();
        |window, cx| MultiWorkspace::test_new(project, window, cx)
    });
    let workspace = windows.read_with(cx, |windows, _| windows.workspace().clone());
    cx.simulate_resize(size(px(1200.), px(800.)));
    let fixture = Fixture {
        _directory: directory,
        store_dir,
        fs,
        project,
        workspace,
    };
    (fixture, cx)
}

impl Fixture {
    fn path(&self, path: &str, cx: &mut VisualTestContext) -> ProjectPath {
        self.project.read_with(cx, |project, cx| ProjectPath {
            worktree_id: project.visible_worktrees(cx).next().unwrap().read(cx).id(),
            path: rel_path(path).into(),
        })
    }

    async fn write(&self, path: &str, text: &str, cx: &mut VisualTestContext) {
        self.fs
            .save(
                &Path::new("/root").join(path),
                &text.into(),
                LineEnding::Unix,
            )
            .await
            .unwrap();
        cx.run_until_parked();
    }

    async fn read(&self, path: &str) -> String {
        self.fs.load(&Path::new("/root").join(path)).await.unwrap()
    }

    async fn open(&self, path: &str, cx: &mut VisualTestContext) -> Entity<Editor> {
        let path = self.path(path, cx);
        self.workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_path(path, None, true, window, cx)
            })
            .await
            .unwrap()
            .downcast::<Editor>()
            .unwrap()
    }

    fn show(&self, path: &str, cx: &mut VisualTestContext) -> Entity<LocalHistoryView> {
        let path = self.path(path, cx);
        self.workspace.update_in(cx, |workspace, window, cx| {
            crate::open_history(workspace, path, window, cx)
        });
        self.view(cx)
    }

    fn view(&self, cx: &mut VisualTestContext) -> Entity<LocalHistoryView> {
        cx.run_until_parked();
        self.workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item(cx)
                .unwrap()
                .downcast::<LocalHistoryView>()
                .expect("the history has the focus")
        })
    }

    fn put_label(&self, label: &str, cx: &mut VisualTestContext) {
        let history = cx
            .update(|_, cx| LocalHistory::for_project(&self.project, cx))
            .unwrap();
        history
            .update(cx, |history, cx| history.put_label(label.into(), cx))
            .detach();
        cx.run_until_parked();
    }

    /// The last message to the user, which is then forgotten.
    fn toast(&self, cx: &mut VisualTestContext) -> String {
        cx.run_until_parked();
        let log = self
            .workspace
            .read_with(cx, |workspace, _| workspace.session_notifications().clone());
        log.update(cx, |log, cx| {
            let title = log.entries().first().map(|entry| entry.title.to_string());
            log.clear(cx);
            title.unwrap_or_default()
        })
    }
}

fn labels(view: &Entity<LocalHistoryView>, cx: &mut VisualTestContext) -> Vec<String> {
    view.read_with(cx, |view, _| {
        view.entries
            .iter()
            .map(|entry| entry.label.to_string())
            .collect()
    })
}

fn select(view: &Entity<LocalHistoryView>, index: usize, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        view.change_selection(|selection| selection.select(index), window, cx);
    });
    cx.run_until_parked();
}

fn editor_of(view: &Entity<FileDiffView>, cx: &App) -> Entity<Editor> {
    view.read(cx)
        .act_as_type(TypeId::of::<Editor>(), view, cx)
        .unwrap()
        .downcast()
        .unwrap()
}

/// The message, or both titles and texts of the diff.
fn detail(view: &Entity<LocalHistoryView>, cx: &mut VisualTestContext) -> String {
    view.read_with(cx, |view, cx| match &view.detail {
        Detail::Loading => "loading".to_string(),
        Detail::Message(message) => message.to_string(),
        Detail::Diff { left, right, view } => {
            let multibuffer = editor_of(view, cx).read(cx).buffer().read(cx);
            let buffer = multibuffer.as_singleton().unwrap().read(cx);
            let diff = multibuffer.diff_for(buffer.remote_id()).unwrap();
            format!(
                "{}: {} | {right}: {}",
                left.rsplit(" · ").next().unwrap_or_default(),
                diff.read(cx).base_text(cx).text(),
                buffer.text()
            )
        }
    })
}

fn revert(view: &Entity<LocalHistoryView>, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| view.revert(window, cx));
    cx.run_until_parked();
}

#[gpui::test]
async fn reverts_a_file_and_undoes_it(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({ "a.txt": "one\n" }), cx).await;
    let editor = fixture.open("a.txt", cx).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text("two\n", window, cx);
    });
    let buffer = editor.read_with(cx, |editor, cx| {
        editor.buffer().read(cx).as_singleton().unwrap()
    });
    fixture
        .project
        .update(cx, |project, cx| project.save_buffer(buffer, cx))
        .await
        .unwrap();
    cx.dispatch_action(ShowHistory);
    let view = fixture.view(cx);
    assert_eq!(labels(&view, cx), [LABEL_SAVED, LABEL_ORIGINAL]);
    assert_eq!(detail(&view, cx), "Saved: two\n | Current: two\n");

    select(&view, 1, cx);
    assert_eq!(detail(&view, cx), "Original: one\n | Current: two\n");
    revert(&view, cx);
    let (question, _) = cx.pending_prompt().unwrap();
    assert!(question.starts_with("Revert a.txt to the revision from "));
    assert!(question.ends_with(" (Original)?"));
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(fixture.read("a.txt").await, "two\n");

    revert(&view, cx);
    cx.simulate_prompt_answer("Revert");
    assert_eq!(fixture.toast(cx), "a.txt reverted");
    assert_eq!(fixture.read("a.txt").await, "one\n");
    assert_eq!(
        labels(&view, cx),
        [LABEL_SAVED, LABEL_SAVED, LABEL_ORIGINAL]
    );

    editor.update_in(cx, |editor, window, cx| {
        assert_eq!(editor.text(cx), "one\n");
        editor.undo(&Default::default(), window, cx);
        assert_eq!(editor.text(cx), "two\n");
    });
}

#[gpui::test]
async fn shows_and_restores_the_files_of_a_folder(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({ "dir": { "a.txt": "a1", "b.txt": "b1" } }), cx).await;
    fixture.write("dir/a.txt", "a2", cx).await;
    fixture.write("dir/b.txt", "b2", cx).await;
    fixture.put_label("Release", cx);
    fixture.write("dir/a.txt", "a3", cx).await;
    fixture.write("dir/new.txt", "new", cx).await;
    let deleted = fixture.path("dir/b.txt", cx);
    fixture
        .project
        .update(cx, |project, cx| project.delete_file(deleted, cx))
        .unwrap()
        .await
        .unwrap();

    let view = fixture.show("dir", cx);
    assert_eq!(
        labels(&view, cx),
        [
            LABEL_DELETED,
            LABEL_EXTERNAL_CHANGE,
            LABEL_EXTERNAL_CHANGE,
            "Release",
            LABEL_EXTERNAL_CHANGE,
            LABEL_EXTERNAL_CHANGE
        ]
    );
    assert_eq!(detail(&view, cx), "Deleted: b2 | Deleted: ");

    select(&view, 3, cx);
    assert_eq!(
        detail(&view, cx),
        "Label 'Release' · 2 files recorded before it"
    );
    revert(&view, cx);
    assert_eq!(
        cx.pending_prompt().unwrap().0,
        "Revert 2 files under dir to label 'Release'?"
    );
    cx.simulate_prompt_answer("Revert");
    assert_eq!(fixture.toast(cx), "2 files reverted");
    assert_eq!(fixture.read("dir/a.txt").await, "a2");
    assert_eq!(fixture.read("dir/b.txt").await, "b2");
    assert_eq!(fixture.read("dir/new.txt").await, "new");

    // Narrow enough to put the list above the diff.
    cx.simulate_resize(size(px(500.), px(800.)));
    cx.run_until_parked();
    assert!(view.read_with(cx, |view, _| view.is_stacked()));
}

#[gpui::test]
async fn never_restores_over_a_file_that_appeared(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({ "a.txt": "old" }), cx).await;
    let path = fixture.path("a.txt", cx);
    fixture
        .project
        .update(cx, |project, cx| project.delete_file(path, cx))
        .unwrap()
        .await
        .unwrap();
    let view = fixture.show("a.txt", cx);
    revert(&view, cx);
    fixture.write("a.txt", "another", cx).await;
    cx.simulate_prompt_answer("Revert");
    let toast = fixture.toast(cx);
    assert!(
        toast.starts_with("Cannot revert from Local History: "),
        "{toast}"
    );
    assert_eq!(fixture.read("a.txt").await, "another");
}

#[gpui::test]
async fn reverts_a_file_to_a_label(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({ "a.txt": "1", "b.txt": "1" }), cx).await;
    fixture.put_label("Before all", cx);
    fixture.write("a.txt", "2", cx).await;
    fixture.put_label("Release", cx);
    fixture.write("a.txt", "3", cx).await;

    let view = fixture.show("a.txt", cx);
    select(&view, 1, cx);
    assert_eq!(
        detail(&view, cx),
        "External change: 2 | Current: 3",
        "the state at the label"
    );
    revert(&view, cx);
    assert_eq!(
        cx.pending_prompt().unwrap().0,
        "Revert a.txt to label 'Release'?"
    );
    cx.simulate_prompt_answer("Revert");
    cx.run_until_parked();
    assert_eq!(fixture.read("a.txt").await, "2");

    let last = view.read_with(cx, |view, _| view.entries.len() - 1);
    select(&view, last, cx);
    assert_eq!(detail(&view, cx), "Label 'Before all'");
    revert(&view, cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(fixture.toast(cx), "Nothing recorded before this label");

    let path = fixture.path("a.txt", cx);
    fixture
        .project
        .update(cx, |project, cx| project.delete_file(path, cx))
        .unwrap()
        .await
        .unwrap();
    fixture.put_label("Without it", cx);
    fixture.write("a.txt", "4", cx).await;
    let view = fixture.show("a.txt", cx);
    select(&view, 1, cx);
    revert(&view, cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(
        fixture.toast(cx),
        "a.txt did not exist at label 'Without it'"
    );
}

#[gpui::test]
async fn compares_two_revisions_of_a_file(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({ "a.txt": "", "b.txt": "" }), cx).await;
    for (path, text) in [
        ("b.txt", "b"),
        ("a.txt", "1"),
        ("a.txt", "2"),
        ("a.txt", "3"),
    ] {
        fixture.write(path, text, cx).await;
    }
    let view = fixture.show("", cx);
    let toggle = |index, cx: &mut VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            view.change_selection(|selection| selection.toggle(index), window, cx);
        });
        cx.run_until_parked();
    };
    toggle(2, cx);
    assert!(
        detail(&view, cx).starts_with("External change: 1 | ")
            && detail(&view, cx).ends_with("External change: 3")
    );
    revert(&view, cx);
    assert!(!cx.has_pending_prompt(), "there is no single revision");
    toggle(3, cx);
    assert_eq!(
        detail(&view, cx),
        "Select revisions of one file to compare them"
    );
}

#[gpui::test]
async fn a_click_selects_and_keys_move(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({ "a.txt": "" }), cx).await;
    for text in ["1", "2", "3"] {
        fixture.write("a.txt", text, cx).await;
    }
    let view = fixture.show("a.txt", cx);
    let row = |index: f32, cx: &mut VisualTestContext| {
        let bounds = view.read_with(cx, |view, _| view.bounds);
        bounds.origin + gpui::point(px(40.), px(32. + 44. * index + 20.))
    };
    let position = row(1., cx);
    cx.simulate_click(position, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |view, _| view.selection.active), 1);
    let position = row(2., cx);
    cx.simulate_click(position, Modifiers::shift());
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |view, _| view.selection.rows()),
        BTreeSet::from([1, 2])
    );
    cx.dispatch_action(menu::SelectPrevious);
    assert_eq!(
        view.read_with(cx, |view, _| view.selection.rows()),
        BTreeSet::from([1])
    );
    cx.dispatch_action(menu::SelectFirst);
    assert_eq!(view.read_with(cx, |view, _| view.selection.active), 0);
}

#[gpui::test]
async fn keeps_edits_made_in_the_diff(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({ "a.txt": "", "b.txt": "" }), cx).await;
    fixture.write("a.txt", "a", cx).await;
    fixture.write("b.txt", "b", cx).await;
    let view = fixture.show("", cx);
    let editor = view.read_with(cx, |view, cx| match &view.detail {
        Detail::Diff { view, .. } => editor_of(view, cx),
        _ => panic!("no diff"),
    });
    editor.update_in(cx, |editor, window, cx| editor.insert("typed ", window, cx));
    drop(editor);
    select(&view, 1, cx);
    assert!(view.read_with(cx, |view, cx| view.is_dirty(cx)));
    fixture
        .workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.save_active_item(workspace::SaveIntent::Save, window, cx)
        })
        .await
        .unwrap();
    assert_eq!(fixture.read("b.txt").await, "typed b");
    assert!(!view.read_with(cx, |view, cx| view.is_dirty(cx)));
}

#[gpui::test]
async fn shows_the_history_of_selected_lines(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({ "a.txt": "one\n2\nthree\n" }), cx).await;
    for text in [
        "one\ntwo\nthree\n",
        "one\nTWO\nthree\n",
        "one\nTWO\nthree\nmore\n",
    ] {
        fixture.write("a.txt", text, cx).await;
    }
    let editor = fixture.open("a.txt", cx).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text("one\nnow\nthree\nmore\n", window, cx);
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([Point::new(1, 0)..Point::new(2, 0)]);
        });
    });
    cx.dispatch_action(ShowHistoryForSelection);
    let view = fixture.view(cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(
            view.tab_content_text(0, cx).as_ref(),
            "Local History: a.txt:2-2"
        );
        assert_eq!(view.blocks.len(), 2);
    });
    assert_eq!(detail(&view, cx), "External change: TWO\n | Current: now\n");
    select(&view, 1, cx);
    assert_eq!(detail(&view, cx), "External change: two\n | Current: now\n");
}

#[gpui::test]
async fn shows_the_history_of_the_entry_selected_in_the_project_panel(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({ "a.txt": "", "dir": { "b.txt": "" } }), cx).await;
    fixture.write("dir/b.txt", "b", cx).await;
    fixture.open("a.txt", cx).await;
    let load = cx.update(|window, cx| {
        let workspace = fixture.workspace.downgrade();
        window.spawn(cx, async move |cx| {
            ProjectPanel::load(workspace, cx.clone()).await
        })
    });
    let panel = load.await.unwrap();
    fixture.workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_panel(panel.clone(), window, cx);
        workspace.focus_panel::<ProjectPanel>(window, cx);
    });
    cx.run_until_parked();
    cx.dispatch_action(menu::SelectFirst);
    cx.dispatch_action(menu::SelectNext);
    cx.run_until_parked();
    panel.read_with(cx, |panel, cx| {
        let path = panel.selected_entry_project_path(cx).unwrap();
        assert_eq!(path.path.as_unix_str(), "dir");
    });
    cx.dispatch_action(ShowHistory);
    let view = fixture.view(cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(view.tab_content_text(0, cx).as_ref(), "Local History: dir");
        assert_eq!(view.entries.len(), 1);
    });
}

#[gpui::test]
async fn asks_for_a_file_without_an_editor(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({}), cx).await;
    cx.dispatch_action(ShowHistoryForSelection);
    assert_eq!(
        fixture.toast(cx),
        "Open a file to show the history of its selection"
    );
}

#[gpui::test]
async fn recent_changes_open_their_history(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({ "a.txt": "", "b.txt": "" }), cx).await;
    for (path, text) in [("a.txt", "1"), ("a.txt", "2"), ("b.txt", "1")] {
        fixture.write(path, text, cx).await;
    }
    cx.dispatch_action(ShowRecentChanges);
    cx.run_until_parked();
    let popup = fixture.workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<RecentChanges>(cx).unwrap()
    });
    popup.read_with(cx, |popup, cx| {
        use picker::PickerDelegate as _;
        assert_eq!(popup.picker.read(cx).delegate.match_count(), 2);
    });
    cx.dispatch_action(menu::SelectNext);
    cx.dispatch_action(menu::Confirm);
    let view = fixture.view(cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(
            view.tab_content_text(0, cx).as_ref(),
            "Local History: a.txt"
        );
        assert_eq!(view.entries.len(), 2);
    });
}

#[gpui::test]
async fn puts_a_label(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({ "a.txt": "" }), cx).await;
    cx.dispatch_action(PutLabel);
    cx.run_until_parked();
    let modal = |cx: &mut VisualTestContext| {
        fixture.workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<PutLabelModal>(cx)
        })
    };
    cx.dispatch_action(menu::Confirm);
    assert!(
        modal(cx)
            .unwrap()
            .read_with(cx, |modal, _| modal.is_name_missing)
    );
    cx.simulate_input("Release 1");
    cx.dispatch_action(menu::Confirm);
    assert_eq!(
        fixture.toast(cx),
        "Label 'Release 1' added to Local History"
    );
    assert!(modal(cx).is_none());
    let view = fixture.show("", cx);
    assert_eq!(labels(&view, cx), ["Release 1"]);
}

#[gpui::test]
async fn clears_the_history_after_asking(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({ "a.txt": "" }), cx).await;
    fixture.write("a.txt", "1", cx).await;
    let view = fixture.show("a.txt", cx);
    cx.dispatch_action(ClearHistory);
    cx.run_until_parked();
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(labels(&view, cx).len(), 1);
    cx.dispatch_action(ClearHistory);
    cx.run_until_parked();
    cx.simulate_prompt_answer("Clear");
    assert_eq!(fixture.toast(cx), "Local History cleared");
    assert!(labels(&view, cx).is_empty());
    assert_eq!(detail(&view, cx), "Select a revision");
}

#[gpui::test]
async fn says_so_when_a_revision_or_the_history_is_unreadable(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({ "a.txt": "" }), cx).await;
    fixture.write("a.txt", "1", cx).await;
    for project in std::fs::read_dir(&fixture.store_dir).unwrap() {
        let blobs = project.unwrap().path().join("blobs");
        if blobs.exists() {
            std::fs::remove_dir_all(blobs).unwrap();
        }
    }
    let view = fixture.show("a.txt", cx);
    assert_eq!(
        detail(&view, cx),
        "This revision is no longer in Local History"
    );
}

#[gpui::test]
async fn explains_projects_without_history(cx: &mut TestAppContext) {
    // Like a remote project, it is unknown to Local History.
    init_app(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/root", json!({ "a.txt": "" })).await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    let directory = tempfile::tempdir().unwrap();
    let store_dir = directory.path().join("history");
    cx.update(|cx| local_history::init(store_dir.clone(), cx));
    let (windows, cx) = cx.add_window_view({
        let project = project.clone();
        |window, cx| MultiWorkspace::test_new(project, window, cx)
    });
    let workspace = windows.read_with(cx, |windows, _| windows.workspace().clone());
    let fixture = Fixture {
        _directory: directory,
        store_dir,
        fs,
        project,
        workspace,
    };
    fixture.open("a.txt", cx).await;
    for action in [
        ShowHistory.boxed_clone(),
        ShowHistoryForSelection.boxed_clone(),
        PutLabel.boxed_clone(),
        ShowRecentChanges.boxed_clone(),
        ClearHistory.boxed_clone(),
    ] {
        cx.update(|window, cx| window.dispatch_action(action, cx));
        assert_eq!(
            fixture.toast(cx),
            "Local History is only kept for projects on this computer"
        );
    }
}

#[test]
fn selects_like_a_list() {
    let mut selection = Selection::default();
    selection.select(2);
    selection.extend_to(4);
    assert_eq!(selection.rows(), BTreeSet::from([2, 3, 4]));
    selection.extend_to(1);
    assert_eq!(selection.rows(), BTreeSet::from([1, 2]));
    selection.toggle(5);
    assert_eq!(selection.rows(), BTreeSet::from([1, 2, 5]));
    selection.toggle(2);
    selection.toggle(5);
    assert_eq!(selection.rows(), BTreeSet::from([1]));
    selection.toggle(1);
    assert_eq!(selection.rows(), BTreeSet::from([1]));
}

#[test]
fn finds_the_state_at_a_label() {
    let entry = |path: &str, timestamp_ms, is_label| HistoryEntry {
        kind: if is_label {
            EntryKind::Label
        } else {
            EntryKind::Revision(ContentId::of(b""))
        },
        path: path.into(),
        label: LABEL_SAVED.into(),
        timestamp_ms,
        size: 0,
    };
    let entries = [
        entry("a", 6, false),
        entry("", 5, true),
        entry("a", 4, false),
        entry("b", 3, false),
        entry("a", 2, false),
    ];
    let times: Vec<_> = revisions_before(&entries, &entries[1])
        .iter()
        .map(|entry| entry.timestamp_ms)
        .collect();
    assert_eq!(times, [4, 3]);
    let range = |rows: &[usize]| {
        revision_range(&entries, &rows.iter().copied().collect())
            .map(|(older, newer)| (older.timestamp_ms, newer.timestamp_ms))
    };
    assert_eq!(range(&[0, 1, 2, 4]), Some((2, 6)));
    assert_eq!(range(&[0, 3]), None);
    assert_eq!(range(&[0, 1]), None);
}

#[gpui::test]
async fn shows_new_entries_and_keeps_the_selection(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({ "a.txt": "one\n", "ab.txt": "other\n" }), cx).await;
    fixture.write("a.txt", "two\n", cx).await;
    fixture.write("a.txt", "three\n", cx).await;
    let view = fixture.show("a.txt", cx);
    let count = labels(&view, cx).len();
    select(&view, 0, cx);
    let selected = view.read_with(cx, |view, _| view.active_entry().cloned());
    let shown = |view: &Entity<LocalHistoryView>, cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| match &view.detail {
            Detail::Diff { view, .. } => view.entity_id(),
            _ => panic!("no diff"),
        })
    };
    let diff = shown(&view, cx);

    fixture.write("ab.txt", "changed\n", cx).await;
    assert_eq!(labels(&view, cx).len(), count);
    fixture.write("a.txt", "four\n", cx).await;
    assert_eq!(labels(&view, cx).len(), count + 1);
    fixture.put_label("Named", cx);
    assert_eq!(labels(&view, cx)[0], "Named");
    view.read_with(cx, |view, _| {
        assert_eq!(view.selection.active, 2);
        assert_eq!(view.active_entry().cloned(), selected);
    });
    assert_eq!(shown(&view, cx), diff);
}

#[gpui::test]
async fn shows_new_entries_of_a_folder(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({ "src": { "a.txt": "one\n" }, "b.txt": "one\n" }), cx).await;
    fixture.write("src/a.txt", "two\n", cx).await;
    let view = fixture.show("src", cx);
    let count = labels(&view, cx).len();
    fixture.write("b.txt", "two\n", cx).await;
    assert_eq!(labels(&view, cx).len(), count);
    fixture.write("src/a.txt", "three\n", cx).await;
    assert_eq!(labels(&view, cx).len(), count + 1);
}

#[gpui::test]
async fn a_new_entry_does_not_scroll_the_list(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({ "a.txt": "0\n" }), cx).await;
    for index in 1..80 {
        fixture.write("a.txt", &format!("{index}\n"), cx).await;
    }
    let view = fixture.show("a.txt", cx);
    let last = labels(&view, cx).len() - 1;
    view.update_in(cx, |view, window, cx| {
        view.change_selection(|selection| selection.select(last), window, cx);
    });
    cx.run_until_parked();
    let position = |view: &Entity<LocalHistoryView>, cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| {
            let state = view.list_scroll.0.borrow();
            let offset = state.base_handle.offset().y;
            (offset, state.last_item_size.unwrap().contents.height)
        })
    };
    let (offset, height) = position(&view, cx);
    assert!(offset < px(0.));

    fixture.write("a.txt", "new\n", cx).await;
    let (new_offset, new_height) = position(&view, cx);
    assert!(new_height > height);
    assert_eq!(new_offset - offset, height - new_height);
}

#[gpui::test]
async fn a_hidden_tab_reads_new_entries_when_it_is_shown(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({ "a.txt": "one\n", "b.txt": "" }), cx).await;
    fixture.write("a.txt", "two\n", cx).await;
    let view = fixture.show("a.txt", cx);
    let count = labels(&view, cx).len();
    fixture.open("b.txt", cx).await;
    fixture.write("a.txt", "three\n", cx).await;
    assert_eq!(labels(&view, cx).len(), count);
    fixture.workspace.update_in(cx, |workspace, window, cx| {
        workspace.activate_item(&view, true, true, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(labels(&view, cx).len(), count + 1);
}

#[gpui::test]
async fn the_history_of_lines_follows_a_new_entry(cx: &mut TestAppContext) {
    let (fixture, cx) = setup(json!({ "a.txt": "one\ntwo\n" }), cx).await;
    fixture.write("a.txt", "one\nTWO\n", cx).await;
    let editor = fixture.open("a.txt", cx).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([Point::new(1, 0)..Point::new(1, 3)])
        });
    });
    cx.dispatch_action(ShowHistoryForSelection);
    let view = fixture.view(cx);
    fixture.write("a.txt", "zero\none\nTWO!\n", cx).await;
    view.read_with(cx, |view, _| {
        let selected = view.selected_lines.as_ref().unwrap();
        assert_eq!(block_of(&selected.text, &selected.lines), "TWO!\n");
    });
}
