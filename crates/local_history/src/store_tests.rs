use super::*;
use std::{
    cell::RefCell,
    sync::atomic::{AtomicI64, Ordering},
};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// Noon, so that whole days later is another day in every time zone.
const START_MS: i64 = 1_700_000_000_000;

struct Peak {
    root: PathBuf,
    folders: Vec<PathBuf>,
    project_bytes: u64,
    total_bytes: u64,
}

thread_local! {
    static PEAK: RefCell<Option<Peak>> = const { RefCell::new(None) };
}

/// Called while a write's temporary file exists, which is when the store is largest.
pub(super) fn observe_disk(root: &Path) {
    PEAK.with_borrow_mut(|peak| {
        if let Some(peak) = peak
            && peak.root == root
        {
            let project_bytes = peak.folders.iter().map(|dir| disk_bytes(dir)).sum();
            peak.project_bytes = peak.project_bytes.max(project_bytes);
            peak.total_bytes = peak.total_bytes.max(disk_bytes(root));
        }
    });
}

pub(super) fn observe_disk_of(path: &Path) {
    let root = PEAK.with_borrow(|peak| peak.as_ref().map(|peak| peak.root.clone()));
    if let Some(root) = root
        && path.starts_with(&root)
    {
        observe_disk(&root);
    }
}

fn watch_disk(store: &HistoryStore, projects: &[&Arc<Path>]) {
    PEAK.set(Some(Peak {
        root: store.root.clone(),
        folders: projects
            .iter()
            .map(|project| store.project_dir(&project_key(project)))
            .collect(),
        project_bytes: 0,
        total_bytes: 0,
    }));
}

fn peak_bytes() -> (u64, u64) {
    PEAK.with_borrow(|peak| {
        let peak = peak.as_ref().unwrap();
        (peak.project_bytes, peak.total_bytes)
    })
}

/// What all files below `dir` take on disk, by their length and by their allocated blocks.
fn disk_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .map(|entry| {
            let entry = entry.unwrap();
            let metadata = entry.metadata().unwrap();
            if metadata.is_dir() {
                return disk_bytes(&entry.path());
            }
            #[cfg(unix)]
            let allocated = std::os::unix::fs::MetadataExt::blocks(&metadata) * 512;
            #[cfg(not(unix))]
            let allocated = 0;
            metadata.len().max(allocated)
        })
        .sum()
}

struct Fixture {
    directory: tempfile::TempDir,
    clock: Arc<AtomicI64>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            directory: tempfile::tempdir().unwrap(),
            clock: Arc::new(AtomicI64::new(START_MS)),
        }
    }

    fn store(&self, limits: Limits) -> HistoryStore {
        let clock = self.clock.clone();
        let store = HistoryStore::with_clock(self.directory.path().join("history"), move || {
            clock.load(Ordering::SeqCst)
        });
        store.set_limits(limits);
        store
    }

    fn advance(&self, milliseconds: i64) {
        self.clock.fetch_add(milliseconds, Ordering::SeqCst);
    }
}

fn project(name: &str) -> Arc<Path> {
    Path::new("/projects").join(name).into()
}

fn revision(path: &str, content: impl Into<Vec<u8>>) -> NewEntry {
    NewEntry::Revision {
        path: path.into(),
        content: content.into(),
        label: LABEL_SAVED.into(),
        when: RecordWhen::Changed,
        modified_ms: None,
    }
}

fn label(label: &str) -> NewEntry {
    NewEntry::Label {
        label: label.into(),
    }
}

fn append(store: &HistoryStore, project: &Arc<Path>, entry: NewEntry) -> Appended {
    store
        .append(project, std::slice::from_ref(project), vec![entry])
        .unwrap()
}

fn labels(entries: &[HistoryEntry]) -> Vec<&str> {
    entries.iter().map(|entry| entry.label.as_ref()).collect()
}

fn text(store: &HistoryStore, project: &Path, entry: &HistoryEntry) -> String {
    String::from_utf8(store.content(project, entry.content_id().unwrap()).unwrap()).unwrap()
}

/// Text that no other seed produces.
fn unique_text(seed: usize, length: usize) -> String {
    let mut text = format!("{seed:020}\n");
    while text.len() < length {
        text.push_str("0123456789abcdef");
    }
    text.truncate(length);
    text
}

#[test]
fn records_lists_and_skips_unchanged_content() {
    let fixture = Fixture::new();
    let store = fixture.store(Limits::default());
    let (root, other_root) = (project("a"), project("b"));
    assert!(!store.root().exists(), "creating a store writes nothing");
    assert!(store.list(&root, "").unwrap().is_empty());
    assert!(!store.root().exists(), "reading writes nothing");

    assert_eq!(
        append(&store, &root, revision("src/main.rs", "v1")).entries,
        1
    );
    assert_eq!(
        append(&store, &root, revision("src/main.rs", "v1")).entries,
        0
    );
    fixture.advance(2);
    append(&store, &root, revision("src/main.rs", "v2"));
    fixture.advance(2);
    // The same content again, but not as the last revision.
    assert_eq!(
        append(&store, &root, revision("src/main.rs", "v1")),
        Appended {
            entries: 1,
            stored_bytes: 0
        }
    );
    append(&store, &root, revision("src/main.rs.orig", "other"));

    let entries = store.list(&root, "src/main.rs").unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(text(&store, &root, &entries[1]), "v2");
    assert_eq!(entries[0].kind, entries[2].kind);
    assert_eq!(store.list(&root, "src").unwrap().len(), 4);
    assert!(store.list(&root, "sr").unwrap().is_empty());
    assert!(store.list(&other_root, "").unwrap().is_empty());
    assert!(store.content(&root, ContentId::of(b"unknown")).is_err());

    let store = fixture.store(Limits::default());
    assert_eq!(store.list(&root, "src/main.rs").unwrap(), entries);
    assert_eq!(
        append(&store, &root, revision("src/main.rs", "v1")).entries,
        0
    );
}

#[test]
fn keeps_exact_bytes() {
    let fixture = Fixture::new();
    let store = fixture.store(Limits::default());
    let root = project("a");
    for content in [
        &b"@echo off\r\necho one\r\n"[..],
        b"\xEF\xBB\xBFone\ntwo\r\nthree",
        b"",
    ] {
        append(&store, &root, revision("file", content));
        let entry = &store.list(&root, "file").unwrap()[0];
        assert_eq!(
            store.content(&root, entry.content_id().unwrap()).unwrap(),
            content
        );
        fixture.advance(1);
    }
    // Only the line endings differ: a revision of its own.
    assert_eq!(append(&store, &root, revision("file", "a\n")).entries, 1);
    assert_eq!(append(&store, &root, revision("file", "a\r\n")).entries, 1);
}

#[test]
fn never_copies_large_or_binary_files() {
    let fixture = Fixture::new();
    let store = fixture.store(Limits::default());
    let root = project("a");
    let limit = MAX_FILE_BYTES as usize;
    let mut late_nul = vec![b'x'; 20_000];
    late_nul.push(0);
    for content in [
        vec![b'x'; limit + 1],
        b"a\0b".to_vec(),
        late_nul,
        b"caf\xE9".to_vec(),
    ] {
        assert_eq!(
            append(&store, &root, revision("a", content.clone())).entries,
            0
        );
        let deleting = NewEntry::Deleting {
            path: "a".into(),
            content,
        };
        assert_eq!(append(&store, &root, deleting).entries, 0);
    }
    assert_eq!(
        append(&store, &root, revision("a", vec![b'x'; limit])).entries,
        1
    );
}

#[test]
fn deletions_and_labels() {
    let fixture = Fixture::new();
    let store = fixture.store(Limits::default());
    let root = project("a");
    append(&store, &root, revision("kept", "kept"));
    append(&store, &root, revision("gone", "last content"));
    append(&store, &root, label("  Before Git checkout "));
    assert!(
        store
            .append(&root, &[], vec![label("  ")])
            .is_err_and(|error| error.to_string().contains("empty"))
    );
    append(&store, &root, label(&"long".repeat(10_000)));

    let paths = ["kept".into(), "gone".into(), "unknown".into()];
    assert_eq!(store.tracked(&root, &paths).unwrap(), paths[..2]);
    for path in ["gone", "gone", "unknown"] {
        append(&store, &root, NewEntry::Deleted { path: path.into() });
    }
    assert_eq!(store.tracked(&root, &paths).unwrap(), paths[..1]);
    let entries = store.list(&root, "gone").unwrap();
    assert_eq!(entries[0].label.as_ref(), LABEL_DELETED);
    assert_eq!(entries[1].label.chars().count(), MAX_LABEL_CHARS);
    assert_eq!(entries[2].label.as_ref(), "Before Git checkout");
    assert_eq!(entries[3].label.as_ref(), LABEL_SAVED);
    assert_eq!(entries.len(), 4);
    assert_eq!(text(&store, &root, &entries[0]), "last content");
    assert!(
        entries[3].timestamp_ms < entries[2].timestamp_ms,
        "what was recorded before a label is older, even within a millisecond"
    );

    // The file is back with its old content.
    assert_eq!(
        append(&store, &root, revision("gone", "last content")).entries,
        1
    );
    let entries = store.list(&root, "gone").unwrap();
    assert_eq!(entries[0].label.as_ref(), LABEL_SAVED);
    // The event shows although the content was known.
    let deleting = NewEntry::Deleting {
        path: "gone".into(),
        content: b"last content".to_vec(),
    };
    assert_eq!(
        append(&store, &root, deleting),
        Appended {
            entries: 1,
            stored_bytes: 0
        }
    );
}

#[test]
fn the_original_is_dated_by_the_file_and_recorded_once() {
    let fixture = Fixture::new();
    let store = fixture.store(Limits::default());
    let root = project("a");
    let original = |path: &str, modified_ms| NewEntry::Revision {
        path: path.into(),
        content: b"as it was".to_vec(),
        label: LABEL_ORIGINAL.into(),
        when: RecordWhen::Unrecorded,
        modified_ms: Some(modified_ms),
    };
    append(&store, &root, revision("other", "x"));
    fixture.advance(10);
    append(&store, &root, label("checkpoint"));
    fixture.advance(10);
    append(&store, &root, original("old", START_MS - 30 * DAY_MS));
    append(&store, &root, original("new", START_MS + 15));
    assert_eq!(append(&store, &root, original("old", 0)).entries, 0);

    let old = &store.list(&root, "old").unwrap();
    assert_eq!(labels(old), ["checkpoint", LABEL_ORIGINAL]);
    assert_eq!(old[1].timestamp_ms, START_MS - 1);
    let new = &store.list(&root, "new").unwrap();
    assert_eq!(labels(new), [LABEL_ORIGINAL, "checkpoint"]);
}

#[test]
fn keeps_days_with_changes() {
    let fixture = Fixture::new();
    let store = fixture.store(Limits::default());
    let (root, sibling) = (project("a"), project("b"));
    let folders = [root.clone(), sibling.clone()];
    // Days 0, 10, 20, 30 have changes, day 35 only a label.
    for day in 0..4 {
        store
            .append(&root, &folders, vec![revision("a", format!("day {day}"))])
            .unwrap();
        if day == 0 {
            store
                .append(&sibling, &folders, vec![revision("b", "day 0")])
                .unwrap();
        }
        fixture.advance(10 * DAY_MS);
    }
    fixture.advance(-5 * DAY_MS);
    append(&store, &root, label("label"));
    fixture.advance(5 * DAY_MS);
    store
        .append(&root, &folders, vec![revision("a", "day 4")])
        .unwrap();
    assert_eq!(store.list(&root, "a").unwrap().len(), 6, "five days");
    assert_eq!(store.list(&sibling, "b").unwrap().len(), 1);

    let oldest = store.list(&root, "a").unwrap()[5].clone();
    fixture.advance(DAY_MS);
    // An unchanged file does not start a day.
    store
        .append(&root, &folders, vec![revision("a", "day 4")])
        .unwrap();
    assert_eq!(store.list(&root, "a").unwrap().len(), 6);
    append(&store, &root, label("today"));
    store
        .append(&root, &folders, vec![revision("a", "day 5")])
        .unwrap();
    let entries = store.list(&root, "a").unwrap();
    assert_eq!(entries.len(), 7);
    assert!(!entries.contains(&oldest));
    assert!(store.content(&root, oldest.content_id().unwrap()).is_err());
    assert!(
        store.list(&sibling, "b").unwrap().is_empty(),
        "the days are those of the whole project"
    );

    let limits = Limits {
        working_days: 1,
        ..Default::default()
    };
    store.set_limits(limits);
    store.enforce_limits(&folders).unwrap();
    assert_eq!(
        labels(&store.list(&root, "").unwrap()),
        [LABEL_SAVED, "today"]
    );
}

#[test]
fn never_exceeds_the_limits_while_writing() {
    let fixture = Fixture::new();
    let limits = Limits {
        working_days: 5,
        project_bytes: 2 * MEGABYTE,
        total_bytes: 5 * MEGABYTE,
    };
    let store = fixture.store(limits);
    // The first two folders are open in one project.
    let projects: Vec<_> = (0..5).map(|index| project(&index.to_string())).collect();
    let shared_folders = &projects[..2];
    watch_disk(&store, &[&projects[0], &projects[1]]);
    let mut written = 0;
    for seed in 0..3000 {
        let project = &projects[seed * 7 % 5];
        let folders = if seed * 7 % 5 < 2 {
            shared_folders
        } else {
            std::slice::from_ref(project)
        };
        let length = [30, 5_000, 30_000, 300, 70_000][seed / 5 % 5];
        let path = format!("folder/{}.txt", seed % 40);
        let mut entries = vec![revision(&path, unique_text(seed, length))];
        if seed % 3 == 0 {
            entries.push(label("Before Git checkout"));
        }
        if seed % 11 == 0 {
            entries.push(NewEntry::Deleted {
                path: path.as_str().into(),
            });
        }
        let appended = store.append(project, folders, entries).unwrap();
        assert!(appended.entries > 0);
        written += appended.stored_bytes;
        fixture.advance(1);
        observe_disk(&store.root);
    }
    let (project_peak, total_peak) = peak_bytes();
    assert!(written > 60 * MEGABYTE, "{written}");
    assert!(project_peak <= limits.project_bytes, "{project_peak}");
    assert!(total_peak <= limits.total_bytes, "{total_peak}");
    assert!(
        project_peak > limits.project_bytes * 7 / 10,
        "{project_peak}"
    );
    assert!(total_peak > limits.total_bytes * 7 / 10, "{total_peak}");

    // What is listed can be read.
    for project in &projects {
        for entry in store.list(project, "").unwrap() {
            if let Some(id) = entry.content_id() {
                store.content(project, id).unwrap();
            }
        }
    }
}

#[test]
fn labels_and_deletions_are_bounded() {
    let fixture = Fixture::new();
    let limits = Limits {
        working_days: 5,
        project_bytes: MEGABYTE,
        total_bytes: 4 * MEGABYTE,
    };
    let store = fixture.store(limits);
    let root = project("a");
    watch_disk(&store, &[&root]);
    for batch in 0..40 {
        let entries = (0..100)
            .map(|index| label(&format!("Before Git checkout {batch} {index}")))
            .collect();
        store.append(&root, &[], entries).unwrap();
        fixture.advance(1);
    }
    assert!(peak_bytes().0 <= limits.project_bytes);
    let index_bytes = fs::metadata(store.index_path(&project_key(&root)))
        .unwrap()
        .len();
    assert!(index_bytes <= limits.index_bytes(), "{index_bytes}");
    let entries = store.list(&root, "").unwrap();
    assert_eq!(entries[0].label.as_ref(), "Before Git checkout 39 99");
    assert!(entries.len() < 4000);
}

#[test]
fn pruning_leaves_room_for_the_next_writes() {
    let fixture = Fixture::new();
    let limits = Limits {
        project_bytes: 4 * MEGABYTE,
        ..Default::default()
    };
    let store = fixture.store(limits);
    let root = project("a");
    let mut generations = HashSet::default();
    for seed in 0..400 {
        append(&store, &root, revision("a", unique_text(seed, 20_000)));
        fixture.advance(1);
        let state = store.state.lock();
        generations.insert(state.indexes[&project_key(&root)].generation.clone());
    }
    // 400 writes of 20 KB with 400 KB freed each time.
    assert!(generations.len() < 25, "{}", generations.len());
    let entries = store.list(&root, "a").unwrap();
    assert_eq!(
        text(&store, &root, &entries[0]),
        unique_text(399, 20_000),
        "the newest stay"
    );
    assert!(entries.len() > 150);
}

#[test]
fn the_oldest_go_first_across_projects() {
    let fixture = Fixture::new();
    let limits = Limits {
        working_days: 5,
        project_bytes: 2 * MEGABYTE,
        total_bytes: 3 * MEGABYTE,
    };
    let (old, new, other) = (project("old"), project("new"), project("other"));
    let store = fixture.store(limits);
    for seed in 0..100 {
        // The project written last also has the oldest revisions.
        let project = if seed < 10 || seed >= 70 { &new } else { &old };
        append(&store, project, revision("a", unique_text(seed, 20_000)));
        fixture.advance(1000);
    }
    assert_eq!(store.list(&old, "").unwrap().len(), 60);
    assert_eq!(store.list(&new, "").unwrap().len(), 40);
    drop(store);

    // Another process, which has not read these projects.
    let store = fixture.store(limits);
    for seed in 100..150 {
        append(&store, &other, revision("a", unique_text(seed, 20_000)));
        fixture.advance(1000);
    }
    assert!(store.state.lock().indexes.len() == 1);
    let left: Vec<i64> = [&old, &new, &other]
        .iter()
        .flat_map(|project| store.list(project, "").unwrap())
        .map(|entry| (entry.timestamp_ms - START_MS) / 1000)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let first = left[0];
    assert!(first > 10);
    assert_eq!(left, (first..150).collect::<Vec<_>>());
}

#[test]
fn a_revision_that_cannot_fit_is_not_recorded() {
    let fixture = Fixture::new();
    let limits = Limits {
        project_bytes: MEGABYTE,
        ..Default::default()
    };
    let store = fixture.store(limits);
    let root = project("a");
    watch_disk(&store, &[&root]);
    let appended = append(&store, &root, revision("a", unique_text(1, 1_100_000)));
    assert_eq!(appended.entries, 0);
    assert_eq!(append(&store, &root, revision("a", "small")).entries, 1);
    assert!(peak_bytes().0 <= limits.project_bytes);
}

#[test]
fn two_instances_share_a_store() {
    let fixture = Fixture::new();
    let limits = Limits {
        working_days: 5,
        project_bytes: 2 * MEGABYTE,
        total_bytes: 3 * MEGABYTE,
    };
    let root = project("shared");
    let stores = [fixture.store(limits), fixture.store(limits)];
    // Without pruning, nothing may be missing.
    std::thread::scope(|scope| {
        for (writer, store) in stores.iter().enumerate() {
            let root = &root;
            scope.spawn(move || {
                for step in 0..60 {
                    let path = format!("{writer}/{step}");
                    append(store, root, revision(&path, format!("{writer} {step}")));
                }
            });
        }
    });
    for store in &stores {
        let entries = store.list(&root, "").unwrap();
        assert_eq!(entries.len(), 120);
        for entry in &entries {
            assert_eq!(text(store, &root, entry), entry.path.replace('/', " "));
        }
    }

    // Both prune while the other one writes, in the same project and in one of their own. They go
    // step by step, as the revisions of one that was ahead would be the oldest.
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for (writer, store) in stores.iter().enumerate() {
            let (root, clock, barrier) = (&root, &fixture.clock, &barrier);
            scope.spawn(move || {
                let own = project(&writer.to_string());
                for step in 0..300 {
                    barrier.wait();
                    clock.fetch_add(1, Ordering::SeqCst);
                    let content = unique_text(writer * 1000 + step, 20_000);
                    append(store, root, revision(&format!("{writer}"), content.clone()));
                    append(store, &own, revision("own", content));
                }
            });
        }
    });
    assert!(disk_bytes(stores[0].root()) <= limits.total_bytes);
    let entries = stores[0].list(&root, "").unwrap();
    assert_eq!(entries, stores[1].list(&root, "").unwrap());
    for (writer, store) in stores.iter().enumerate() {
        let newest = &store.list(&root, &writer.to_string()).unwrap()[0];
        assert_eq!(
            text(store, &root, newest),
            unique_text(writer * 1000 + 299, 20_000)
        );
    }
    for entry in &entries {
        stores[1]
            .content(&root, entry.content_id().unwrap())
            .unwrap();
    }
    // The size kept beside the store is the real one.
    let measured = stores[0].measure().unwrap();
    let usage: Usage =
        serde_json::from_slice(&fs::read(stores[0].root.join(USAGE_FILE)).unwrap()).unwrap();
    for (key, measured) in measured {
        assert_eq!(usage[&key].charge(), measured.charge());
    }
}

#[test]
fn a_torn_index_line_loses_only_itself() {
    let fixture = Fixture::new();
    let store = fixture.store(Limits::default());
    let root = project("a");
    append(&store, &root, revision("a", "one"));
    let index_path = store.index_path(&project_key(&root));
    let append_bytes = |bytes: &[u8]| {
        let mut file = OpenOptions::new().append(true).open(&index_path).unwrap();
        file.write_all(bytes).unwrap();
    };
    append_bytes(b"{\"k\":\"r\",\"t\":17000,\"p\":\"b\",\"l\":\"Sav\xC3");

    // For the instance that wrote before, and for a new one.
    assert_eq!(store.list(&root, "").unwrap().len(), 1);
    let new_store = fixture.store(Limits::default());
    assert_eq!(new_store.list(&root, "").unwrap().len(), 1);
    fixture.advance(1);
    append(&new_store, &root, revision("a", "two"));
    fixture.advance(1);
    append(&store, &root, revision("a", "three"));
    append_bytes(b"\0\0\0\0\n");
    for store in [store, new_store, fixture.store(Limits::default())] {
        let entries = store.list(&root, "").unwrap();
        let contents: Vec<_> = entries
            .iter()
            .map(|entry| text(&store, &root, entry))
            .collect();
        assert_eq!(contents, ["three", "two", "one"]);
    }

    // A torn header.
    fs::write(&index_path, b"{\"format\":1,\"gen").unwrap();
    let store = fixture.store(Limits::default());
    assert!(store.list(&root, "").unwrap().is_empty());
    append(&store, &root, revision("a", "four"));
    assert_eq!(store.list(&root, "").unwrap().len(), 1);
    let store = fixture.store(Limits::default());
    assert_eq!(store.list(&root, "").unwrap().len(), 1);
}

#[test]
fn leftovers_of_a_crash_are_cleaned_up_and_counted() {
    let fixture = Fixture::new();
    let store = fixture.store(Limits::default());
    let root = project("a");
    append(&store, &root, revision("a", "content"));
    let key = project_key(&root);
    let id = store.list(&root, "a").unwrap()[0].content_id().unwrap();
    // A copy without an entry, a temporary file, a short copy, and an outdated size.
    fs::write(store.blobs_dir(&key).join("0".repeat(64)), "orphan").unwrap();
    fs::write(store.project_dir(&key).join("index.x.tmp"), "torn").unwrap();
    fs::write(store.blob_path(&key, id), "con").unwrap();
    fs::write(store.root.join(USAGE_FILE), "{\"a").unwrap();
    assert!(
        store
            .content(&root, id)
            .is_err_and(|error| error.to_string().contains("damaged"))
    );

    let store = fixture.store(Limits::default());
    append(&store, &root, revision("b", "content"));
    assert_eq!(store.content(&root, id).unwrap(), b"content");
    assert_eq!(fs::read_dir(store.blobs_dir(&key)).unwrap().count(), 1);
    assert_eq!(fs::read_dir(store.project_dir(&key)).unwrap().count(), 3);
}

fn external(path: &str, content: impl Into<Vec<u8>>) -> NewEntry {
    NewEntry::Revision {
        path: path.into(),
        content: content.into(),
        label: LABEL_EXTERNAL_CHANGE.into(),
        when: RecordWhen::Changed,
        modified_ms: None,
    }
}

fn path_usage(store: &HistoryStore, project: &Path, path: &str) -> PathUsage {
    store.state.lock().indexes[&project_key(project)].paths[path].usage
}

/// What the copies of `path` take on disk, by the files themselves.
fn copied_bytes(store: &HistoryStore, project: &Path, path: &str) -> u64 {
    let key = project_key(project);
    store
        .list(project, path)
        .unwrap()
        .iter()
        .filter_map(HistoryEntry::content_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .map(|id| on_disk(fs::metadata(store.blob_path(&key, id)).unwrap().len()))
        .sum()
}

#[test]
fn a_file_rewritten_for_hours_leaves_the_history_of_others() {
    let fixture = Fixture::new();
    let limits = Limits {
        project_bytes: 64 * MEGABYTE,
        ..Default::default()
    };
    let store = fixture.store(limits);
    let root = project("a");
    watch_disk(&store, &[&root]);
    for seed in 0..200 {
        append(
            &store,
            &root,
            revision(&format!("src/{}.rs", seed % 20), unique_text(seed, 10_000)),
        );
        append(&store, &root, label(&format!("label {seed}")));
        fixture.advance(1000);
    }
    let others = |store: &HistoryStore| {
        let mut entries = store.list(&root, "").unwrap();
        entries.retain(|entry| entry.path.as_ref() != "out.log");
        entries
    };
    let before = others(&store);
    assert_eq!(before.len(), 400);

    // Four hours of 64 KB per second would be 900 MB.
    let cap = limits.path_bytes();
    assert_eq!(cap, 8 * MEGABYTE);
    let mut written = 0;
    let mut generations = HashSet::default();
    for seed in 0..450 {
        written += append(
            &store,
            &root,
            external("out.log", unique_text(1000 + seed, 2_000_000)),
        )
        .stored_bytes;
        fixture.advance(32_000);
        assert!(path_usage(&store, &root, "out.log").copies <= cap);
        generations.insert(
            store.state.lock().indexes[&project_key(&root)]
                .generation
                .clone(),
        );
    }
    assert!(written > 850 * MEGABYTE, "{written}");
    assert!(generations.len() < 250, "{}", generations.len());
    assert_eq!(others(&store), before);
    for entry in &before {
        if let Some(id) = entry.content_id() {
            store.content(&root, id).unwrap();
        }
    }
    assert!(copied_bytes(&store, &root, "out.log") <= cap);
    assert!(peak_bytes().0 <= limits.project_bytes);
    assert_eq!(
        text(&store, &root, &store.list(&root, "out.log").unwrap()[0]),
        unique_text(1449, 2_000_000)
    );
}

#[test]
fn what_the_user_saved_outlives_external_changes() {
    let fixture = Fixture::new();
    let limits = Limits {
        project_bytes: 64 * MEGABYTE,
        ..Default::default()
    };
    let store = fixture.store(limits);
    let root = project("a");
    for seed in 0..30 {
        append(&store, &root, revision("a", unique_text(seed, 100_000)));
        fixture.advance(1);
    }
    for seed in 100..400 {
        append(&store, &root, external("a", unique_text(seed, 100_000)));
        fixture.advance(1);
        // A program that writes the file by deleting it first.
        append(&store, &root, NewEntry::Deleted { path: "a".into() });
        fixture.advance(1);
    }
    let entries = store.list(&root, "a").unwrap();
    let count = |label: &str| {
        entries
            .iter()
            .filter(|entry| entry.label.as_ref() == label)
            .count()
    };
    assert_eq!(count(LABEL_SAVED), 30);
    assert!(count(LABEL_EXTERNAL_CHANGE) < 80);
    assert_eq!(entries[0].label.as_ref(), LABEL_DELETED);
    assert_eq!(
        entries[1].label.as_ref(),
        LABEL_EXTERNAL_CHANGE,
        "the newest revision stays"
    );

    // Its own saves go from the oldest on.
    for seed in 400..600 {
        append(&store, &root, revision("a", unique_text(seed, 100_000)));
        fixture.advance(1);
    }
    let entries = store.list(&root, "a").unwrap();
    assert_eq!(
        labels(&entries)
            .iter()
            .filter(|label| **label == LABEL_DELETED)
            .count(),
        1,
        "the last deletion stays"
    );
    let saved: Vec<_> = entries
        .iter()
        .filter(|entry| entry.label.as_ref() == LABEL_SAVED)
        .map(|entry| text(&store, &root, entry))
        .collect();
    assert!(saved.len() > 30);
    let expected: Vec<_> = (0..saved.len())
        .map(|index| unique_text(599 - index, 100_000))
        .collect();
    assert!(saved == expected);
}

#[test]
fn a_copy_another_path_needs_outlives_the_limit_per_path() {
    let fixture = Fixture::new();
    let store = fixture.store(Limits {
        project_bytes: 32 * MEGABYTE,
        ..Default::default()
    });
    let root = project("a");
    let shared = unique_text(0, 1_000_000);
    append(&store, &root, external("busy", shared.clone()));
    append(&store, &root, revision("other", shared.clone()));
    for seed in 1..20 {
        fixture.advance(1);
        append(
            &store,
            &root,
            external("busy", unique_text(seed, 1_000_000)),
        );
    }
    let id = ContentId::of(shared.as_bytes());
    let busy = store.list(&root, "busy").unwrap();
    assert!(busy.iter().all(|entry| entry.content_id() != Some(id)));
    let other = store.list(&root, "other").unwrap();
    assert_eq!(other.len(), 1);
    assert!(text(&store, &root, &other[0]) == shared);
}

#[test]
fn the_limit_per_path_holds_after_reopening() {
    let fixture = Fixture::new();
    let limits = Limits {
        project_bytes: 64 * MEGABYTE,
        ..Default::default()
    };
    let root = project("a");
    for round in 0..6 {
        let store = fixture.store(limits);
        for seed in 0..5 {
            append(
                &store,
                &root,
                external("a", unique_text(round * 5 + seed, 1_000_000)),
            );
            fixture.advance(1);
            assert!(copied_bytes(&store, &root, "a") <= limits.path_bytes());
        }
        let usage = path_usage(&store, &root, "a");
        assert_eq!(usage.copies, copied_bytes(&store, &root, "a"));
        let reopened = fixture.store(limits);
        reopened.list(&root, "a").unwrap();
        assert_eq!(path_usage(&reopened, &root, "a"), usage);
    }

    // A lower limit applies to what is there.
    let store = fixture.store(limits);
    append(&store, &root, revision("b", "b"));
    let lower = Limits {
        project_bytes: 32 * MEGABYTE,
        ..limits
    };
    store.set_limits(lower);
    store.enforce_limits(std::slice::from_ref(&root)).unwrap();
    assert!(copied_bytes(&store, &root, "a") <= lower.path_bytes());
    assert_eq!(
        text(&store, &root, &store.list(&root, "a").unwrap()[0]),
        unique_text(29, 1_000_000)
    );
    assert_eq!(store.list(&root, "b").unwrap().len(), 1);
}

#[test]
fn the_largest_file_keeps_two_copies_at_the_smallest_limit() {
    let fixture = Fixture::new();
    let limits = Limits {
        project_bytes: 16 * MEGABYTE,
        ..Default::default()
    };
    let store = fixture.store(limits);
    assert_eq!(limits.path_bytes(), 4 * MEGABYTE);
    let root = project("a");
    let content = |seed| unique_text(seed, MAX_FILE_BYTES as usize);
    append(&store, &root, revision("a", content(0)));
    for seed in 1..10 {
        fixture.advance(1);
        assert_eq!(
            append(&store, &root, external("a", content(seed))).entries,
            1
        );
        let entries = store.list(&root, "a").unwrap();
        assert_eq!(labels(&entries), [LABEL_EXTERNAL_CHANGE, LABEL_SAVED]);
        assert!(text(&store, &root, &entries[0]) == content(seed));
        assert!(text(&store, &root, &entries[1]) == content(0));
    }
    // Deleted with content that was never recorded.
    fixture.advance(1);
    append(
        &store,
        &root,
        NewEntry::Deleting {
            path: "a".into(),
            content: content(10).into_bytes(),
        },
    );
    let entries = store.list(&root, "a").unwrap();
    assert_eq!(labels(&entries), [LABEL_DELETED, LABEL_EXTERNAL_CHANGE]);
    assert!(copied_bytes(&store, &root, "a") <= limits.path_bytes());
}

#[test]
fn entries_that_share_their_copies_are_limited_per_path() {
    let fixture = Fixture::new();
    let limits = Limits {
        project_bytes: 16 * MEGABYTE,
        ..Default::default()
    };
    let store = fixture.store(limits);
    let root = project("a");
    append(&store, &root, revision("other", "other"));
    append(&store, &root, revision("a", "saved"));
    for round in 0..100 {
        let entries = (0..200)
            .map(|index| external("a", if index % 2 == 0 { "on" } else { "off" }))
            .collect();
        fixture.advance(1);
        assert_eq!(
            store.append(&root, &[], entries).unwrap().entries,
            200,
            "{round}"
        );
        assert!(path_usage(&store, &root, "a").index <= limits.path_index_bytes());
    }
    assert_eq!(store.list(&root, "other").unwrap().len(), 1);
    let entries = store.list(&root, "a").unwrap();
    assert_eq!(entries.last().unwrap().label.as_ref(), LABEL_SAVED);
}

#[test]
fn lower_limits_apply_at_once() {
    let fixture = Fixture::new();
    let store = fixture.store(Limits::default());
    let (root, other) = (project("a"), project("b"));
    for seed in 0..100 {
        append(&store, &root, revision("a", unique_text(seed, 40_000)));
        append(&store, &other, revision("a", unique_text(seed, 40_000)));
        fixture.advance(1);
    }
    let project_dir = store.project_dir(&project_key(&root));
    assert!(disk_bytes(&project_dir) > 3 * MEGABYTE);
    let limits = Limits {
        project_bytes: MEGABYTE,
        total_bytes: 3 * MEGABYTE,
        ..Default::default()
    };
    store.set_limits(limits);
    store.enforce_limits(std::slice::from_ref(&root)).unwrap();
    assert!(disk_bytes(&project_dir) <= MEGABYTE);
    assert!(disk_bytes(store.root()) <= 3 * MEGABYTE);
    assert!(!store.list(&root, "a").unwrap().is_empty());
    assert!(!store.list(&other, "a").unwrap().is_empty());
}

#[test]
fn clearing_deletes_only_this_project() {
    let fixture = Fixture::new();
    let store = fixture.store(Limits::default());
    let other_store = fixture.store(Limits::default());
    let (root, other) = (project("a"), project("b"));
    append(&store, &root, revision("a", "secret"));
    append(&store, &other, revision("a", "kept"));
    assert_eq!(other_store.list(&root, "").unwrap().len(), 1);
    store.clear(std::slice::from_ref(&root)).unwrap();
    assert!(!store.project_dir(&project_key(&root)).exists());
    for store in [&store, &other_store] {
        assert!(store.list(&root, "").unwrap().is_empty());
        assert_eq!(store.list(&other, "").unwrap().len(), 1);
    }
    append(&other_store, &root, revision("a", "secret"));
    assert_eq!(store.list(&root, "").unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn only_the_user_can_read_the_store() {
    use std::os::unix::fs::PermissionsExt as _;

    fn check(path: &Path) -> usize {
        let metadata = fs::metadata(path).unwrap();
        let mode = metadata.permissions().mode() & 0o777;
        if metadata.is_file() {
            assert_eq!(mode, 0o600, "{path:?}");
            return 1;
        }
        assert_eq!(mode, 0o700, "{path:?}");
        fs::read_dir(path)
            .unwrap()
            .map(|entry| check(&entry.unwrap().path()))
            .sum()
    }

    let fixture = Fixture::new();
    let limits = Limits {
        project_bytes: MEGABYTE,
        ..Default::default()
    };
    let store = fixture.store(limits);
    for seed in 0..40 {
        append(
            &store,
            &project("a"),
            revision("a", unique_text(seed, 40_000)),
        );
    }
    assert!(check(store.root()) > 5);
}

#[test]
fn knows_its_own_files() {
    let fixture = Fixture::new();
    let store = fixture.store(Limits::default());
    append(&store, &project("a"), revision("a", "a"));
    let lock = store.root().join(LOCK_FILE);
    assert!(store.contains(&lock));
    assert!(store.contains(&fs::canonicalize(&lock).unwrap()));
    assert!(!store.contains(fixture.directory.path()));
}

/// Run with `--ignored --nocapture`.
#[test]
#[ignore]
fn benchmark_store() {
    let fixture = Fixture::new();
    let store = fixture.store(Limits::default());
    let root = project("a");
    let measure = |name: &str, action: &mut dyn FnMut()| {
        let started = Instant::now();
        action();
        println!("{name}: {:.2} ms", started.elapsed().as_secs_f64() * 1000.0);
    };
    measure("first save of a 200 KB file", &mut || {
        append(&store, &root, revision("a", unique_text(0, 200_000)));
    });
    let mut seed = 1;
    measure("20 more saves of a 200 KB file", &mut || {
        for _ in 0..20 {
            append(&store, &root, revision("a", unique_text(seed, 200_000)));
            seed += 1;
        }
    });
    measure("saving a 200 KB file without a change", &mut || {
        append(&store, &root, revision("a", unique_text(seed - 1, 200_000)));
    });
    measure("batch of 500 files of 8 KB", &mut || {
        let entries = (0..500)
            .map(|index| revision(&format!("src/{index}.rs"), unique_text(seed + index, 8_000)))
            .collect();
        assert_eq!(store.append(&root, &[], entries).unwrap().entries, 500);
    });

    let indexed = project("indexed");
    let entries = (0..20_000)
        .map(|index| {
            fixture.advance(1);
            NewEntry::Revision {
                path: format!("crates/some_crate/src/module_{}.rs", index % 2000).into(),
                content: format!("{}", index % 50).into_bytes(),
                label: LABEL_SAVED.into(),
                when: RecordWhen::Always,
                modified_ms: None,
            }
        })
        .collect();
    assert_eq!(
        store.append(&indexed, &[], entries).unwrap().entries,
        20_000
    );
    let new_store = fixture.store(Limits::default());
    measure("opening an index with 20,000 entries", &mut || {
        assert_eq!(new_store.list(&indexed, "none").unwrap().len(), 0);
    });
    measure("first write of a process", &mut || {
        append(&new_store, &indexed, revision("a", "a"));
    });

    let mut seed = 2_000_000;
    let mut slowest = Duration::ZERO;
    for _ in 0..200 {
        seed += 1;
        fixture.advance(1);
        let content = unique_text(seed, 200_000);
        let started = Instant::now();
        append(&new_store, &indexed, revision("busy", content));
        slowest = slowest.max(started.elapsed());
    }
    println!(
        "slowest of 200 saves of a 200 KB file, among 20,000 entries: {:.2} ms",
        slowest.as_secs_f64() * 1000.0
    );

    let full = project("full");
    let mut seed = 1_000_000;
    let generation = |store: &HistoryStore| {
        store
            .state
            .lock()
            .indexes
            .get(&project_key(&full))
            .map(|index| index.generation.clone())
    };
    append(&store, &full, revision("a", unique_text(seed, 20_000)));
    let first_generation = generation(&store);
    let mut slowest = Duration::ZERO;
    while generation(&store) == first_generation {
        seed += 1;
        fixture.advance(1);
        let content = unique_text(seed, 20_000);
        let started = Instant::now();
        append(
            &store,
            &full,
            revision(&format!("src/{}.rs", seed % 3000), content),
        );
        slowest = started.elapsed();
    }
    println!(
        "pruning a full 256 MB store ({} revisions of 20 KB): {:.2} ms",
        seed - 1_000_000,
        slowest.as_secs_f64() * 1000.0
    );
}
