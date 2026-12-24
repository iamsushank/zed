use crate::{
    Appended, ContentId, HistoryStore, LABEL_EXTERNAL_CHANGE, LABEL_ORIGINAL, LABEL_SAVED,
    LocalHistorySettings, MAX_FILE_BYTES, NewEntry, RecordWhen, is_recordable, system_time_ms,
};
use anyhow::{Context as _, Result, anyhow};
use collections::{HashMap, HashSet};
use fs::{CreateOptions, Fs, RemoveOptions};
use futures::{
    FutureExt as _, StreamExt as _,
    channel::{mpsc, oneshot},
    select_biased,
};
use git::repository::RepoPath;
use gpui::{
    App, AppContext as _, AsyncApp, BackgroundExecutor, Context, Entity, EntityId, EventEmitter,
    Global, Subscription, Task, WeakEntity,
};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use language::{Buffer, BufferEvent, LineEnding};
use project::{
    Project, ProjectPath, ProjectTransaction,
    buffer_store::{BufferStore, BufferStoreEvent, SavedText},
    change_recorder::ChangeRecorder,
    git_store::RepositorySnapshot,
    worktree_store::{WorktreeStore, WorktreeStoreEvent},
};
use settings::{Settings as _, SettingsLocation, SettingsStore};
use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use text::BufferId;
use util::{ResultExt as _, rel_path::RelPath};
use worktree::{PathChange, Snapshot, UpdatedEntriesSet, Worktree, WorktreeId, WorktreeSettings};

/// The most files recorded for one batch of changes on disk, or before one Git operation.
const MAX_FILES_PER_BATCH: usize = 500;
/// The file watcher reports many changes in small pieces, so changes this close to each other
/// count as one batch.
const BATCH_DURATION: Duration = Duration::from_secs(1);
/// The most files recorded for one deletion.
const MAX_FILES_PER_DELETION: usize = 2000;
/// How much is read before it is written to the store.
const CHUNK_BYTES: usize = 8 * 1024 * 1024;
/// A file that keeps changing on disk is copied at this rate at most, or a log would push
/// everything else out of the history.
const EXTERNAL_BYTES_PER_SECOND: u64 = 64 * 1024;
/// A save that was canceled must not hide later changes of the file.
const SAVE_TIMEOUT: Duration = Duration::from_secs(30);
/// A deletion or Git operation goes on after this long even if its files are not recorded yet.
const MAX_WAIT: Duration = Duration::from_secs(20);

struct LocalHistories {
    store: Arc<HistoryStore>,
    by_project: HashMap<EntityId, Entity<LocalHistory>>,
}

impl Global for LocalHistories {}

/// Records the changes of every local project from now on in `store_dir`.
pub fn init(store_dir: PathBuf, cx: &mut App) {
    let store = Arc::new(HistoryStore::new(store_dir));
    store.set_limits(LocalHistorySettings::get_global(cx).limits);
    cx.observe_global::<SettingsStore>({
        let store = store.clone();
        move |cx| store.set_limits(LocalHistorySettings::get_global(cx).limits)
    })
    .detach();
    cx.set_global(LocalHistories {
        store,
        by_project: HashMap::default(),
    });
    cx.observe_new(|project: &mut Project, _, cx| {
        if !project.is_local() {
            return;
        }
        let project_id = cx.entity_id();
        let store = cx.global::<LocalHistories>().store.clone();
        let worktree_store = project.worktree_store();
        let buffer_store = project.buffer_store().clone();
        let fs = project.fs().clone();
        let history = cx.new(|cx| LocalHistory::new(store, worktree_store, &buffer_store, fs, cx));
        cx.global_mut::<LocalHistories>()
            .by_project
            .insert(project_id, history);
        cx.on_release(move |_, cx| {
            cx.global_mut::<LocalHistories>()
                .by_project
                .remove(&project_id);
        })
        .detach();
    })
    .detach();
}

/// New entries for files of a folder.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub folder: Arc<Path>,
    /// Relative to the folder with `/` separators.
    pub paths: Vec<Arc<str>>,
    /// A label belongs to the history of every file.
    pub has_label: bool,
}

impl EventEmitter<Recorded> for LocalHistory {}

/// The Local History of a project. Everything that touches the disk happens in the background, in
/// the order in which it was requested.
pub struct LocalHistory {
    store: Arc<HistoryStore>,
    worktree_store: Entity<WorktreeStore>,
    /// Kept here because the project cannot be read while it deletes something.
    worktrees: Vec<WeakEntity<Worktree>>,
    worktree_settings: HashMap<WorktreeId, Arc<WorktreeSettings>>,
    settings: LocalHistorySettings,
    jobs: mpsc::UnboundedSender<Job>,
    /// Buffers that were not edited since they were opened.
    unedited_buffers: HashMap<BufferId, Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl LocalHistory {
    /// `None` for projects that record nothing, because their files are on another computer.
    pub fn for_project(project: &Entity<Project>, cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<LocalHistories>()?
            .by_project
            .get(&project.entity_id())
            .cloned()
    }

    fn new(
        store: Arc<HistoryStore>,
        worktree_store: Entity<WorktreeStore>,
        buffer_store: &Entity<BufferStore>,
        fs: Arc<dyn Fs>,
        cx: &mut Context<Self>,
    ) -> Self {
        let recorder = Rc::new(Recorder(cx.weak_entity()));
        worktree_store.update(cx, |store, _| store.set_change_recorder(Some(recorder)));
        let subscriptions = vec![
            cx.subscribe(&worktree_store, Self::on_worktree_store_event),
            cx.subscribe(buffer_store, Self::on_buffer_store_event),
            cx.observe_global::<SettingsStore>(Self::settings_changed),
            cx.on_app_quit(|this, _| this.flush()),
        ];

        let (recorded, mut recorded_receiver) = mpsc::unbounded();
        cx.spawn(async move |this, cx| {
            while let Some(recorded) = recorded_receiver.next().await {
                let Ok(()) = this.update(cx, |_, cx| cx.emit(recorded)) else {
                    return;
                };
            }
        })
        .detach();

        let (jobs, receiver) = mpsc::unbounded();
        let worker = Worker {
            recorded,
            fs,
            store: store.clone(),
            executor: cx.background_executor().clone(),
            saving: HashMap::default(),
            next_external_copy: HashMap::default(),
            delayed: HashMap::default(),
            batch_started: None,
            batch_files: 0,
        };
        // Ends by itself after what was requested before the project was closed.
        cx.background_spawn(worker.run(receiver)).detach();

        let mut this = Self {
            store,
            worktree_store,
            worktrees: Vec::new(),
            worktree_settings: HashMap::default(),
            settings: *LocalHistorySettings::get_global(cx),
            jobs,
            unedited_buffers: HashMap::default(),
            _subscriptions: subscriptions,
        };
        this.update_worktrees(cx);
        this
    }

    pub fn store(&self) -> &Arc<HistoryStore> {
        &self.store
    }

    pub fn is_enabled(&self) -> bool {
        self.settings.enabled
    }

    /// The folders of the project, which are the ones with history.
    pub fn folders(&self, cx: &App) -> Vec<Arc<Path>> {
        self.worktrees
            .iter()
            .filter_map(|worktree| {
                let worktree = worktree.upgrade()?;
                let worktree = worktree.read(cx);
                (!worktree.is_single_file()).then(|| worktree.abs_path())
            })
            .collect()
    }

    /// Names the current state of every file of the project.
    pub fn put_label(&mut self, label: String, cx: &mut Context<Self>) -> Task<Result<()>> {
        if !self.settings.enabled {
            return Task::ready(Err(anyhow!("Local History is turned off")));
        }
        let roots = self.roots(cx);
        if roots.is_empty() {
            return Task::ready(Err(anyhow!("the project has no folder")));
        }
        let (done, result) = oneshot::channel();
        self.send(Job::Label { roots, label, done });
        cx.background_spawn(async move { result.await? })
    }

    /// Deletes the history of this project's folders.
    pub fn clear(&self, cx: &App) -> Task<Result<()>> {
        let store = self.store.clone();
        let folders = self.folders(cx);
        let flushed = self.flush();
        cx.background_spawn(async move {
            flushed.await;
            store.clear(&folders)
        })
    }

    /// Resolves when everything requested so far is recorded.
    pub fn flush(&self) -> impl Future<Output = ()> + Send + use<> {
        let (done, flushed) = oneshot::channel();
        self.send(Job::Flush(done));
        // The worker is only gone when there is nothing left to wait for.
        flushed.map(|_| ())
    }

    fn send(&self, job: Job) {
        self.jobs.unbounded_send(job).log_err();
    }

    fn settings_changed(&mut self, cx: &mut Context<Self>) {
        self.worktree_settings.clear();
        let settings = *LocalHistorySettings::get_global(cx);
        let previous = std::mem::replace(&mut self.settings, settings);
        if previous.limits != settings.limits {
            let store = self.store.clone();
            let folders = self.folders(cx);
            store.set_limits(settings.limits);
            cx.background_spawn(async move {
                store.enforce_limits(&folders).log_err();
            })
            .detach();
        }
    }

    fn update_worktrees(&mut self, cx: &mut Context<Self>) {
        self.worktrees = self
            .worktree_store
            .read(cx)
            .visible_worktrees(cx)
            .filter(|worktree| worktree.read(cx).is_local())
            .map(|worktree| worktree.downgrade())
            .collect();
    }

    fn root(&mut self, worktree: &Entity<Worktree>, cx: &App) -> Option<Root> {
        if !self
            .worktrees
            .iter()
            .any(|known_worktree| known_worktree.entity_id() == worktree.entity_id())
        {
            return None;
        }
        let folders = self.folders(cx).into();
        let worktree = worktree.read(cx);
        if worktree.is_single_file() {
            // Nothing tells whether Git ignores the file.
            return None;
        }
        let id = worktree.id();
        let settings = self
            .worktree_settings
            .entry(id)
            .or_insert_with(|| {
                let location = SettingsLocation {
                    worktree_id: id,
                    path: RelPath::empty(),
                };
                Arc::new(WorktreeSettings::get(Some(location), cx).clone())
            })
            .clone();
        Some(Root {
            path: worktree.abs_path(),
            snapshot: worktree.snapshot(),
            settings,
            folders,
        })
    }

    fn roots(&mut self, cx: &App) -> Vec<Root> {
        self.worktrees
            .clone()
            .into_iter()
            .filter_map(|worktree| self.root(&worktree.upgrade()?, cx))
            .collect()
    }

    /// Brings back the content that a file had. A file that was `deleted` gets its exact bytes,
    /// unless there is a file again. Any other file is changed in its buffer, so that this can be
    /// undone, and saved.
    pub fn restore(
        &mut self,
        project: &Entity<Project>,
        root: Arc<Path>,
        path: Arc<str>,
        content: ContentId,
        deleted: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let store = self.store.clone();
        let project = project.clone();
        cx.spawn(async move |this, cx| {
            let relative_path = RelPath::from_unix_str(path.as_ref())?.into_arc();
            let content = cx
                .background_spawn({
                    let root = root.clone();
                    async move { store.content(&root, content) }
                })
                .await?;
            if deleted {
                let fs = project.read_with(cx, |project, _| project.fs().clone());
                let abs_path = root.join(relative_path.as_std_path());
                return cx
                    .background_spawn(
                        async move { create_file(fs.as_ref(), &abs_path, &content).await },
                    )
                    .await;
            }

            let project_path = this.read_with(cx, |this, cx| {
                this.worktrees.iter().find_map(|worktree| {
                    let worktree = worktree.upgrade()?;
                    let worktree = worktree.read(cx);
                    (worktree.abs_path() == root).then(|| ProjectPath {
                        worktree_id: worktree.id(),
                        path: relative_path.clone(),
                    })
                })
            })?;
            let project_path = project_path.context("the folder is no longer in the project")?;
            let buffer = project
                .update(cx, |project, cx| project.open_buffer(project_path, cx))
                .await?;
            this.update(cx, |this, cx| {
                // It may have changed while nothing was watching it.
                if this.settings.enabled {
                    this.record_saved_content(
                        &buffer,
                        LABEL_EXTERNAL_CHANGE.into(),
                        RecordWhen::Changed,
                        cx,
                    );
                }
            })?;
            this.read_with(cx, |this, _| this.flush())?.await;
            replace_text(&buffer, content, cx).await?;
            project
                .update(cx, |project, cx| project.save_buffer(buffer, cx))
                .await
        })
    }

    fn root_for_id(&mut self, id: WorktreeId, cx: &App) -> Option<Root> {
        let worktree = self.worktrees.iter().find_map(|worktree| {
            worktree
                .upgrade()
                .filter(|worktree| worktree.read(cx).id() == id)
        })?;
        self.root(&worktree, cx)
    }

    fn on_worktree_store_event(
        &mut self,
        _: Entity<WorktreeStore>,
        event: &WorktreeStoreEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            WorktreeStoreEvent::WorktreeAdded(_)
            | WorktreeStoreEvent::WorktreeRemoved(..)
            | WorktreeStoreEvent::WorktreeReleased(..)
            | WorktreeStoreEvent::WorktreeOrderChanged => self.update_worktrees(cx),
            WorktreeStoreEvent::WorktreeUpdatedEntries(id, changes) => {
                if self.settings.enabled
                    && changes
                        .iter()
                        .any(|(_, _, change)| *change != PathChange::Loaded)
                    && let Some(root) = self.root_for_id(*id, cx)
                {
                    self.send(Job::Changed {
                        root,
                        changes: changes.clone(),
                    });
                }
            }
            _ => {}
        }
    }

    fn on_buffer_store_event(
        &mut self,
        _: Entity<BufferStore>,
        event: &BufferStoreEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            BufferStoreEvent::BufferAdded(buffer) => {
                let subscription = cx.subscribe(buffer, Self::on_buffer_event);
                self.unedited_buffers
                    .insert(buffer.read(cx).remote_id(), subscription);
            }
            BufferStoreEvent::BufferDropped(id) => {
                self.unedited_buffers.remove(id);
            }
            BufferStoreEvent::BufferSaving(path) => {
                if self.settings.enabled {
                    self.send(Job::Saving(path.worktree_id, path.path.clone()));
                }
            }
            BufferStoreEvent::BufferSaved { path, saved } => {
                if self.settings.enabled
                    && let Some(root) = self.root_for_id(path.worktree_id, cx)
                {
                    self.send(Job::Saved {
                        worktree_id: path.worktree_id,
                        root,
                        path: path.path.clone(),
                        saved: saved.clone(),
                    });
                }
            }
            _ => {}
        }
    }

    fn on_buffer_event(
        &mut self,
        buffer: Entity<Buffer>,
        event: &BufferEvent,
        cx: &mut Context<Self>,
    ) {
        if self.settings.enabled && matches!(event, BufferEvent::Edited { .. }) {
            // Later edits do not get here any more.
            self.unedited_buffers.remove(&buffer.read(cx).remote_id());
            self.record_saved_content(&buffer, LABEL_ORIGINAL.into(), RecordWhen::Unrecorded, cx);
        }
    }

    /// Records what was last read from or written to the buffer's file, which is not affected by
    /// the edits since.
    fn record_saved_content(
        &mut self,
        buffer: &Entity<Buffer>,
        label: Arc<str>,
        when: RecordWhen,
        cx: &App,
    ) {
        let buffer = buffer.read(cx);
        let Some(file) = buffer.file() else {
            return;
        };
        let Some(modified) = buffer.saved_mtime() else {
            return;
        };
        let path = file.path().clone();
        let Some(root) = self.root_for_id(file.worktree_id(cx), cx) else {
            return;
        };
        if !root.may_copy(&path) {
            return;
        }
        self.send(Job::SavedContent {
            root,
            path,
            label,
            when,
            modified_ms: system_time_ms(modified.timestamp_for_user()),
            buffer: buffer.text_snapshot(),
            version: buffer.saved_version().clone(),
            line_ending: buffer.line_ending(),
            encoding: buffer.encoding(),
            has_bom: buffer.has_bom(),
        });
    }
}

struct Recorder(WeakEntity<LocalHistory>);

impl Recorder {
    fn send_and_wait(
        &self,
        cx: &mut App,
        job: impl FnOnce(
            &mut LocalHistory,
            oneshot::Sender<()>,
            &mut Context<LocalHistory>,
        ) -> Option<Job>,
    ) -> Option<Task<()>> {
        self.0
            .update(cx, |this, cx| {
                if !this.settings.enabled {
                    return None;
                }
                let (done, recorded) = oneshot::channel();
                let job = job(this, done, cx)?;
                this.send(job);
                let timeout = cx.background_executor().timer(MAX_WAIT);
                Some(cx.background_spawn(async move {
                    select_biased! {
                        // Fails when the job was dropped, which is no reason to wait either.
                        _ = recorded.fuse() => {}
                        _ = timeout.fuse() => {
                            log::error!("Local History took too long to record files");
                        }
                    }
                }))
            })
            .ok()
            .flatten()
    }
}

impl ChangeRecorder for Recorder {
    fn before_deletion(
        &self,
        worktree: &Entity<Worktree>,
        path: Arc<RelPath>,
        cx: &mut App,
    ) -> Option<Task<()>> {
        self.send_and_wait(cx, |this, done, cx| {
            Some(Job::Deleting {
                root: this.root(worktree, cx)?,
                path,
                done,
            })
        })
    }

    fn before_git_operation(
        &self,
        operation: &'static str,
        repository: RepositorySnapshot,
        paths: Vec<RepoPath>,
        cx: &mut App,
    ) -> Option<Task<()>> {
        self.send_and_wait(cx, |this, done, cx| {
            let roots = this.roots_of_repository(&repository, cx);
            (!roots.is_empty()).then_some(Job::BeforeGitOperation {
                roots,
                operation,
                repository: Box::new(repository),
                paths,
                done,
            })
        })
    }

    fn after_git_operation(
        &self,
        operation: &'static str,
        repository: RepositorySnapshot,
        cx: &mut App,
    ) {
        self.0
            .update(cx, |this, cx| {
                if this.settings.enabled {
                    let roots = this.roots_of_repository(&repository, cx);
                    this.send(Job::AfterGitOperation { roots, operation });
                }
            })
            .ok();
    }

    fn refactored(&self, name: &str, transaction: &ProjectTransaction, cx: &mut App) {
        self.0
            .update(cx, |this, cx| {
                if this.settings.enabled {
                    let label: Arc<str> = format!("Before refactoring: {name}").into();
                    for buffer in transaction.0.keys().take(MAX_FILES_PER_BATCH) {
                        this.record_saved_content(buffer, label.clone(), RecordWhen::Always, cx);
                    }
                }
            })
            .ok();
    }
}

impl LocalHistory {
    fn roots_of_repository(&mut self, repository: &RepositorySnapshot, cx: &App) -> Vec<Root> {
        let directory = &repository.work_directory_abs_path;
        let mut roots = self.roots(cx);
        roots.retain(|root| root.path.starts_with(directory) || directory.starts_with(&root.path));
        roots
    }
}

/// A folder of the project as it was when something happened in it.
#[derive(Clone)]
struct Root {
    path: Arc<Path>,
    snapshot: Snapshot,
    settings: Arc<WorktreeSettings>,
    folders: Arc<[Arc<Path>]>,
}

impl Root {
    /// Whether the file may be copied, as far as the project knows. A file it does not know may
    /// be ignored or private, so it may not.
    fn may_copy(&self, path: &RelPath) -> bool {
        self.snapshot.entry_for_path(path).is_some_and(|entry| {
            entry.is_file()
                && !entry.is_ignored
                && !entry.is_private
                && !entry.is_external
                && !entry.is_fifo
                && entry.canonical_path.is_none()
                && entry.size <= MAX_FILE_BYTES
        }) && !self.settings.is_path_private(path)
            && !self.settings.is_path_excluded(path)
            && !path
                .components()
                .any(|component| component.eq_ignore_ascii_case(".git"))
    }
}

enum Job {
    SavedContent {
        root: Root,
        path: Arc<RelPath>,
        label: Arc<str>,
        when: RecordWhen,
        modified_ms: i64,
        buffer: text::BufferSnapshot,
        version: clock::Global,
        line_ending: LineEnding,
        encoding: &'static encoding_rs::Encoding,
        has_bom: bool,
    },
    Saving(WorktreeId, Arc<RelPath>),
    Saved {
        worktree_id: WorktreeId,
        root: Root,
        path: Arc<RelPath>,
        saved: Option<SavedText>,
    },
    Changed {
        root: Root,
        changes: UpdatedEntriesSet,
    },
    Deleting {
        root: Root,
        path: Arc<RelPath>,
        done: oneshot::Sender<()>,
    },
    BeforeGitOperation {
        roots: Vec<Root>,
        operation: &'static str,
        repository: Box<RepositorySnapshot>,
        paths: Vec<RepoPath>,
        done: oneshot::Sender<()>,
    },
    AfterGitOperation {
        roots: Vec<Root>,
        operation: &'static str,
    },
    Label {
        roots: Vec<Root>,
        label: String,
        done: oneshot::Sender<Result<()>>,
    },
    Flush(oneshot::Sender<()>),
}

type FileKey = (Arc<Path>, Arc<RelPath>);

struct Worker {
    recorded: mpsc::UnboundedSender<Recorded>,
    fs: Arc<dyn Fs>,
    store: Arc<HistoryStore>,
    executor: BackgroundExecutor,
    /// Changes of these files on disk are our own.
    saving: HashMap<(WorktreeId, Arc<RelPath>), Instant>,
    next_external_copy: HashMap<FileKey, Instant>,
    delayed: HashMap<FileKey, Root>,
    batch_started: Option<Instant>,
    batch_files: usize,
}

impl Worker {
    async fn run(mut self, mut jobs: mpsc::UnboundedReceiver<Job>) {
        loop {
            let deadline = self
                .delayed
                .keys()
                .filter_map(|key| self.next_external_copy.get(key))
                .min()
                .copied();
            let job = match deadline {
                Some(deadline) => {
                    let delay = deadline.saturating_duration_since(self.executor.now());
                    select_biased! {
                        job = jobs.next() => job,
                        _ = self.executor.timer(delay).fuse() => {
                            self.record_delayed(false).await;
                            continue;
                        }
                    }
                }
                None => jobs.next().await,
            };
            let Some(job) = job else {
                self.record_delayed(true).await;
                return;
            };
            self.run_job(job).await;
        }
    }

    fn append(&self, root: &Root, entries: Vec<NewEntry>) -> Result<Appended> {
        let mut recorded = Recorded {
            folder: root.path.clone(),
            paths: Vec::new(),
            has_label: false,
        };
        for entry in &entries {
            match entry {
                NewEntry::Revision { path, .. }
                | NewEntry::Deleting { path, .. }
                | NewEntry::Deleted { path } => recorded.paths.push(path.clone()),
                NewEntry::Label { .. } => recorded.has_label = true,
            }
        }
        let appended = self.store.append(&root.path, &root.folders, entries)?;
        if appended.entries > 0 {
            // Nobody listens any more when the project was closed.
            self.recorded.unbounded_send(recorded).ok();
        }
        Ok(appended)
    }

    /// The operation that waits for a job goes on whether or not it could be recorded.
    async fn run_job(&mut self, job: Job) {
        let result = match job {
            Job::SavedContent { .. } => self.record_saved_content(job).await,
            Job::Saving(worktree_id, path) => {
                self.saving.insert((worktree_id, path), self.executor.now());
                Ok(())
            }
            Job::Saved {
                worktree_id,
                root,
                path,
                saved,
            } => {
                self.saving.remove(&(worktree_id, path.clone()));
                match saved {
                    Some(saved) => self.record_save(&root, path, saved).await,
                    None => Ok(()),
                }
            }
            Job::Changed { root, changes } => self.record_changes(root, changes).await,
            Job::Deleting { root, path, done } => {
                let result = self.record_deletion(&root, &path).await;
                done.send(()).ok();
                result
            }
            Job::BeforeGitOperation {
                roots,
                operation,
                repository,
                paths,
                done,
            } => {
                let result = self
                    .record_before_git_operation(&roots, operation, &repository, paths)
                    .await;
                done.send(()).ok();
                result
            }
            Job::AfterGitOperation { roots, operation } => {
                self.record_label(&roots, &format!("After {operation}"))
            }
            Job::Label { roots, label, done } => {
                done.send(self.record_label(&roots, &label)).ok();
                Ok(())
            }
            Job::Flush(done) => {
                self.record_delayed(true).await;
                done.send(()).ok();
                Ok(())
            }
        };
        if let Err(error) = result {
            log::error!("cannot record Local History: {error:#}");
        }
    }

    async fn record_saved_content(&self, job: Job) -> Result<()> {
        let Job::SavedContent {
            root,
            path,
            mut label,
            mut when,
            modified_ms,
            buffer,
            version,
            line_ending,
            encoding,
            has_bom,
        } = job
        else {
            return Ok(());
        };
        let key: Arc<str> = path.as_unix_str().into();
        if when == RecordWhen::Unrecorded
            && !self
                .store
                .tracked(&root.path, std::slice::from_ref(&key))?
                .is_empty()
        {
            // The file may have changed while nothing was watching it.
            label = LABEL_EXTERNAL_CHANGE.into();
            when = RecordWhen::Changed;
        }
        let mut files = self.files(&root).await?;
        if !files.may_copy(&path).await {
            return Ok(());
        }
        let text = buffer.rope_for_version(&version).to_string();
        // The buffer has forgotten mixed line endings, but the file may have been saved again.
        let content = files.read(&path).await.filter(|content| {
            std::str::from_utf8(content).is_ok_and(|content| {
                let mut content = content
                    .strip_prefix('\u{feff}')
                    .unwrap_or(content)
                    .to_string();
                LineEnding::normalize(&mut content);
                content == text
            })
        });
        let content = content.unwrap_or_else(|| {
            encode(SavedText {
                text: text.as_str().into(),
                line_ending,
                encoding,
                has_bom,
            })
        });
        self.append(
            &root,
            vec![NewEntry::Revision {
                path: key,
                content,
                label,
                when,
                modified_ms: (when == RecordWhen::Unrecorded).then_some(modified_ms),
            }],
        )?;
        Ok(())
    }

    async fn record_save(&self, root: &Root, path: Arc<RelPath>, saved: SavedText) -> Result<()> {
        if saved.text.len() as u64 > MAX_FILE_BYTES
            || !root.may_copy(&path)
            || !self.files(root).await?.may_copy(&path).await
        {
            return Ok(());
        }
        self.append(root, vec![revision(&path, encode(saved), LABEL_SAVED)])?;
        Ok(())
    }

    async fn record_changes(&mut self, root: Root, changes: UpdatedEntriesSet) -> Result<()> {
        let now = self.executor.now();
        self.saving
            .retain(|_, started| now.duration_since(*started) < SAVE_TIMEOUT);
        self.next_external_copy.retain(|_, time| *time > now);
        if self
            .batch_started
            .is_none_or(|started| now.duration_since(started) >= BATCH_DURATION)
        {
            self.batch_started = Some(now);
            self.batch_files = 0;
        }

        let worktree_id = root.snapshot.id();
        let mut changed = Vec::new();
        let mut removed = Vec::new();
        for (path, _, change) in changes.iter() {
            match change {
                PathChange::Loaded => {}
                PathChange::Removed => removed.push(path.clone()),
                PathChange::Added | PathChange::Updated | PathChange::AddedOrUpdated => {
                    let key = (root.path.clone(), path.clone());
                    if !root.may_copy(path)
                        || self.saving.contains_key(&(worktree_id, path.clone()))
                    {
                        continue;
                    }
                    if self.next_external_copy.contains_key(&key) {
                        self.delayed.insert(key, root.clone());
                    } else if self.batch_files < MAX_FILES_PER_BATCH {
                        self.batch_files += 1;
                        changed.push(path.clone());
                    }
                }
            }
        }
        self.record_external_changes(&root, changed).await?;

        if removed.is_empty() {
            return Ok(());
        }
        let removed: Vec<Arc<str>> = removed
            .iter()
            .map(|path| path.as_unix_str().into())
            .collect();
        let deleted: Vec<_> = self
            .store
            .tracked(&root.path, &removed)?
            .into_iter()
            .filter(|path| !self.fs.path_exists(&root.path.join(path.as_ref())))
            .take(MAX_FILES_PER_DELETION)
            .map(|path| NewEntry::Deleted { path })
            .collect();
        if !deleted.is_empty() {
            self.append(&root, deleted)?;
        }
        Ok(())
    }

    async fn record_external_changes(
        &mut self,
        root: &Root,
        paths: Vec<Arc<RelPath>>,
    ) -> Result<()> {
        let now = self.executor.now();
        for path in &paths {
            let size = root
                .snapshot
                .entry_for_path(path)
                .map_or(0, |entry| entry.size);
            if size > EXTERNAL_BYTES_PER_SECOND {
                self.next_external_copy.insert(
                    (root.path.clone(), path.clone()),
                    now + Duration::from_millis(size * 1000 / EXTERNAL_BYTES_PER_SECOND),
                );
            }
        }
        self.record_files(root, paths, MAX_FILES_PER_BATCH, |path, content| {
            revision(path, content, LABEL_EXTERNAL_CHANGE)
        })
        .await
    }

    async fn record_delayed(&mut self, all: bool) {
        let now = self.executor.now();
        let due: Vec<_> = self
            .delayed
            .keys()
            .filter(|key| {
                all || self
                    .next_external_copy
                    .get(*key)
                    .is_none_or(|time| *time <= now)
            })
            .cloned()
            .collect();
        for key in due {
            if let Some(root) = self.delayed.remove(&key) {
                self.record_external_changes(&root, vec![key.1])
                    .await
                    .log_err();
            }
        }
    }

    async fn record_deletion(&self, root: &Root, path: &Arc<RelPath>) -> Result<()> {
        let paths: Vec<_> = root
            .snapshot
            .traverse_from_path(true, false, false, path)
            .take_while(|entry| entry.path.starts_with(path))
            .filter(|entry| root.may_copy(&entry.path))
            .take(MAX_FILES_PER_DELETION)
            .map(|entry| entry.path.clone())
            .collect();
        self.record_files(root, paths, MAX_FILES_PER_DELETION, |path, content| {
            NewEntry::Deleting {
                path: path.as_unix_str().into(),
                content,
            }
        })
        .await
    }

    async fn record_before_git_operation(
        &self,
        roots: &[Root],
        operation: &str,
        repository: &RepositorySnapshot,
        paths: Vec<RepoPath>,
    ) -> Result<()> {
        let label = format!("Before {operation}");
        for root in roots {
            let mut seen = HashSet::default();
            let changed = paths
                .iter()
                .cloned()
                .chain(repository.status().map(|entry| entry.repo_path))
                .filter_map(|path| {
                    let path = repository.repo_path_to_abs_path(&path);
                    let path = path.strip_prefix(&root.path).ok()?;
                    Some(
                        RelPath::new(path, root.snapshot.path_style())
                            .ok()?
                            .into_arc(),
                    )
                })
                .filter(|path| root.may_copy(path) && seen.insert(path.clone()))
                .take(MAX_FILES_PER_BATCH)
                .collect();
            // The label comes last, so that reverting to it brings these files back.
            self.record_files(root, changed, MAX_FILES_PER_BATCH, |path, content| {
                revision(path, content, &label)
            })
            .await?;
        }
        self.record_label(roots, &label)
    }

    fn record_label(&self, roots: &[Root], label: &str) -> Result<()> {
        for root in roots {
            self.append(
                root,
                vec![NewEntry::Label {
                    label: label.into(),
                }],
            )?;
        }
        Ok(())
    }

    async fn record_files(
        &self,
        root: &Root,
        paths: Vec<Arc<RelPath>>,
        limit: usize,
        entry: impl Fn(&RelPath, Vec<u8>) -> NewEntry,
    ) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut files = self.files(root).await?;
        // More than this would only push out what the same batch recorded before.
        let max_stored_bytes = self.store.limits().project_bytes / 10 * 9;
        let mut stored_bytes = 0;
        let mut chunk = Vec::new();
        let mut chunk_bytes = 0;
        for path in paths.iter().take(limit) {
            if !files.may_copy(path).await {
                continue;
            }
            let Some(content) = files.read(path).await else {
                continue;
            };
            chunk_bytes += content.len();
            chunk.push(entry(path, content));
            if chunk_bytes >= CHUNK_BYTES {
                let appended = self.append(root, std::mem::take(&mut chunk))?;
                chunk_bytes = 0;
                stored_bytes += appended.stored_bytes;
                if stored_bytes + CHUNK_BYTES as u64 + MAX_FILE_BYTES > max_stored_bytes {
                    log::warn!("Local History has no room for all files of a change");
                    return Ok(());
                }
            }
        }
        if !chunk.is_empty() {
            self.append(root, chunk)?;
        }
        Ok(())
    }

    async fn files<'a>(&'a self, root: &'a Root) -> Result<Files<'a>> {
        Ok(Files {
            fs: self.fs.as_ref(),
            root,
            canonical_root: self
                .fs
                .canonicalize(&root.path)
                .await
                .context("resolving the project folder")?,
            // The folder does not exist before the first copy.
            canonical_store: std::fs::canonicalize(self.store.root())
                .unwrap_or_else(|_| self.store.root().to_path_buf()),
            store: self.store.root(),
            ignores: HashMap::default(),
        })
    }
}

async fn create_file(fs: &dyn Fs, path: &Path, content: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs.create_dir(parent).await?;
    }
    // Fails if there is a file, even one that has only just appeared.
    fs.create_file(path, CreateOptions::default())
        .await
        .context("there is a file with this name again")?;
    if let Err(error) = fs.write(path, content).await {
        fs.remove_file(path, RemoveOptions::default())
            .await
            .log_err();
        return Err(error);
    }
    Ok(())
}

async fn replace_text(buffer: &Entity<Buffer>, content: Vec<u8>, cx: &mut AsyncApp) -> Result<()> {
    let content = String::from_utf8(content)?;
    let has_bom = content.starts_with('\u{feff}');
    let mut text = content.trim_start_matches('\u{feff}').to_string();
    let line_ending = LineEnding::detect(&text);
    LineEnding::normalize(&mut text);
    let text: Arc<str> = text.into();
    loop {
        let diff = buffer
            .update(cx, |buffer, cx| buffer.diff(text.clone(), cx))
            .await;
        let applied = buffer.update(cx, |buffer, cx| {
            // Typed into since; the diff would leave out those places.
            if buffer.version() != diff.base_version {
                return false;
            }
            buffer.finalize_last_transaction();
            buffer.start_transaction();
            buffer.apply_diff(diff, cx);
            buffer.end_transaction(cx);
            buffer.finalize_last_transaction();
            if buffer.line_ending() != line_ending {
                buffer.set_line_ending(line_ending, cx);
            }
            buffer.set_encoding(encoding_rs::UTF_8);
            buffer.set_has_bom(has_bom);
            true
        });
        if applied {
            return Ok(());
        }
    }
}

fn revision(path: &RelPath, content: Vec<u8>, label: &str) -> NewEntry {
    NewEntry::Revision {
        path: path.as_unix_str().into(),
        content,
        label: label.into(),
        when: RecordWhen::Changed,
        modified_ms: None,
    }
}

fn encode(saved: SavedText) -> Vec<u8> {
    let text = saved.text.to_string();
    let text = match saved.line_ending {
        LineEnding::Unix => text,
        LineEnding::Windows => text.replace('\n', "\r\n"),
    };
    file_content::encode_text(text, saved.encoding, saved.has_bom)
}

/// Looks at files as they are on disk now, which the project may not have noticed yet.
struct Files<'a> {
    fs: &'a dyn Fs,
    root: &'a Root,
    canonical_root: PathBuf,
    store: &'a Path,
    canonical_store: PathBuf,
    ignores: HashMap<PathBuf, Option<Gitignore>>,
}

impl Files<'_> {
    async fn may_copy(&mut self, path: &RelPath) -> bool {
        let abs_path = self.root.path.join(path.as_std_path());
        // A symbolic link anywhere below the root could lead to a private file.
        let Ok(canonical_path) = self.fs.canonicalize(&abs_path).await else {
            return false;
        };
        if canonical_path != self.canonical_root.join(path.as_std_path())
            || abs_path.starts_with(self.store)
            || canonical_path.starts_with(&self.canonical_store)
        {
            return false;
        }
        match self.is_ignored(path, &abs_path).await {
            Ok(is_ignored) => !is_ignored,
            Err(error) => {
                log::warn!("not recording a file in Local History: {error:#}");
                false
            }
        }
    }

    async fn is_ignored(&mut self, path: &RelPath, abs_path: &Path) -> Result<bool> {
        for directory in path.ancestors().skip(1) {
            let directory = self.root.path.join(directory.as_std_path());
            if !self.ignores.contains_key(&directory) {
                let ignore = self.load_ignore(&directory).await?;
                self.ignores.insert(directory.clone(), ignore);
            }
            if let Some(Some(ignore)) = self.ignores.get(&directory) {
                let result = ignore.matched_path_or_any_parents(abs_path, false);
                if result.is_ignore() {
                    return Ok(true);
                }
                if result.is_whitelist() {
                    return Ok(false);
                }
            }
        }
        Ok(false)
    }

    async fn load_ignore(&self, directory: &Path) -> Result<Option<Gitignore>> {
        let path = directory.join(".gitignore");
        if self
            .fs
            .metadata(&path)
            .await?
            .is_none_or(|metadata| metadata.is_dir)
        {
            return Ok(None);
        }
        let content = self.fs.load_bytes(&path).await?;
        let mut builder = GitignoreBuilder::new(directory);
        for line in String::from_utf8_lossy(&content).lines() {
            // Git skips patterns it does not understand, too.
            if let Err(error) = builder.add_line(None, line) {
                log::debug!("unknown pattern in a .gitignore file: {error}");
            }
        }
        Ok(Some(builder.build()?))
    }

    async fn read(&self, path: &RelPath) -> Option<Vec<u8>> {
        let abs_path = self.root.path.join(path.as_std_path());
        let metadata = self.fs.metadata(&abs_path).await.ok()??;
        if metadata.is_dir || metadata.is_fifo || metadata.len > MAX_FILE_BYTES {
            return None;
        }
        let content = self.fs.load_bytes(&abs_path).await.log_err()?;
        is_recordable(&content).then_some(content)
    }
}

/// Where the history of all projects is kept.
pub fn default_store_dir() -> PathBuf {
    paths::data_dir().join("local_history")
}

#[cfg(test)]
#[path = "recorder_tests.rs"]
mod tests;
