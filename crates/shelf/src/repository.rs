use crate::{
    disk::{self, DiskFile},
    git::{Git, IndexLines, LINK_MODE, Listing, SUBMODULE_MODE, TreeEntry, records},
    patch,
    store::{
        ContentRef, DiskVersion, GitVersion, Shelf, ShelfStore, ShelfWriter, ShelvedFile,
        StagedVersion, create_private_dir, sync_directory,
    },
};
use anyhow::{Context as _, Result, anyhow, bail};
use collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const DIFF_ARGUMENTS: &[&str] = &[
    "diff-tree",
    "-r",
    "-p",
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--no-renames",
    "--no-relative",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    "--submodule=short",
    "--binary",
    "--full-index",
    "-U3",
];

const APPLY_ARGUMENTS: &[&str] = &[
    "apply",
    "--cached",
    "--binary",
    "--whitespace=nowarn",
    "--no-ignore-whitespace",
    "-p1",
];

/// Steps between which tests make an operation fail or change files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checkpoint {
    /// The files were read, and nothing was stored.
    Captured,
    /// The shelf is on the disk but was not read back.
    Stored,
    /// The shelf was read back. Nothing in the repository was changed.
    Verified,
    /// The new files are written but not in their places.
    Prepared,
    /// The index is changed and no file is.
    IndexUpdated,
}

type OnCheckpoint = Arc<dyn Fn(Checkpoint) -> Result<()> + Send + Sync>;

/// A file that an operation left alone, although it was asked to change it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetAsideFile {
    pub path: String,
    pub reason: String,
}

#[derive(Clone, Debug)]
pub struct ShelveOutcome {
    pub shelf: Shelf,
    pub reverted: Vec<String>,
    /// These are on the shelf and still changed in the working copy.
    pub not_reverted: Vec<SetAsideFile>,
}

#[derive(Clone, Debug, Default)]
pub struct UnshelveOutcome {
    pub applied: Vec<String>,
    pub conflicted: Vec<String>,
    /// These are unchanged in the working copy.
    pub failed: Vec<SetAsideFile>,
    /// Applied, but what was staged of them is only on the shelf.
    pub without_staged: Vec<String>,
    /// Whether files that applied could not be removed from the shelf, and why.
    pub removal_error: Option<String>,
}

/// Shelves and unshelves changes of one working copy. Everything here blocks and must not run on
/// the foreground thread.
#[derive(Clone)]
pub struct ShelfRepository {
    git: Git,
    store: ShelfStore,
    on_checkpoint: Option<OnCheckpoint>,
}

/// One selected path. Several names of the same file, on a disk that ignores case, form a group.
#[derive(Clone)]
struct PathState {
    path: String,
    group: usize,
    head: Option<TreeEntry>,
    /// Without additions that were only announced.
    index: Option<TreeEntry>,
    /// `None` if the file on the disk belongs to another name of the group.
    disk: Option<DiskFile>,
    /// What would be staged by adding the file.
    worktree: Option<TreeEntry>,
}

impl PathState {
    fn is_unchanged(&self) -> bool {
        self.index == self.head && self.worktree == self.head
    }
}

enum IndexTarget {
    Keep,
    Entry(Option<TreeEntry>),
    Conflict([Option<TreeEntry>; 3]),
}

/// What happens to one path.
struct Change {
    path: String,
    group: usize,
    expected: Option<DiskFile>,
    /// `None` leaves the file as it is.
    new_file: Option<Option<DiskFile>>,
    old_index: Option<TreeEntry>,
    index: IndexTarget,
}

struct Snapshot {
    head_tree: Option<String>,
    listing: Listing,
    /// All zeros, in the length of the object names of the repository.
    no_object: String,
    empty_tree: String,
}

impl Snapshot {
    fn head_tree(&self) -> &str {
        self.head_tree.as_deref().unwrap_or(&self.empty_tree)
    }
}

/// A private folder that is removed at the end.
struct TemporaryDirectory(PathBuf);

impl TemporaryDirectory {
    fn new(parent: &Path) -> Result<Self> {
        let path = parent.join(format!("shelf-{}", Uuid::new_v4().simple()));
        create_private_dir(&path)?;
        Ok(Self(path))
    }

    fn join(&self, name: impl AsRef<Path>) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TemporaryDirectory {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            log::warn!("cannot remove {}: {error}", self.0.display());
        }
    }
}

impl ShelfRepository {
    pub fn new(git: Git, store: ShelfStore) -> Self {
        Self {
            git,
            store,
            on_checkpoint: None,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn on_checkpoint(
        mut self,
        on_checkpoint: impl Fn(Checkpoint) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.on_checkpoint = Some(Arc::new(on_checkpoint));
        self
    }

    pub fn store(&self) -> &ShelfStore {
        &self.store
    }

    fn reach(&self, checkpoint: Checkpoint) -> Result<()> {
        match &self.on_checkpoint {
            Some(on_checkpoint) => on_checkpoint(checkpoint),
            None => Ok(()),
        }
    }

    fn root(&self) -> &Path {
        self.git.work_directory()
    }

    /// Stores the changes of the files and reverts them to the last commit. On an error nothing
    /// was changed.
    pub async fn shelve(&self, name: &str, paths: &[String]) -> Result<ShelveOutcome> {
        let lock = self.store.lock()?;
        let git_directory = self.git.git_directory().await?;
        check_no_operation(&git_directory, "shelve")?;
        let temporary = TemporaryDirectory::new(&git_directory)?;

        let snapshot = self.snapshot(&temporary).await?;
        let selection: BTreeSet<String> = paths.iter().cloned().collect();
        let mut states = self
            .states(&snapshot, &selection, &git_directory, &temporary)
            .await?;
        let changed_groups: HashSet<usize> = states
            .iter()
            .filter(|state| !state.is_unchanged())
            .map(|state| state.group)
            .collect();
        states.retain(|state| changed_groups.contains(&state.group));
        if states.is_empty() {
            bail!("No changes to shelve");
        }

        let shelved_tree = self.worktree_tree(&snapshot, &states, &temporary).await?;

        let base_paths: Vec<_> = states
            .iter()
            .filter(|state| state.head.is_some())
            .map(|state| state.path.as_str())
            .collect();
        // Once the changes are reverted, the attributes of the last commit apply to its files.
        let is_attributes = |path: &str| path.rsplit('/').next() == Some(".gitattributes");
        let attributes = if states.iter().any(|state| is_attributes(&state.path)) {
            if !self.git.has_attribute_source().await? {
                bail!("Shelving .gitattributes needs Git 2.42 or newer");
            }
            Some(snapshot.head_tree())
        } else {
            None
        };
        let base_files = self
            .checked_out(&temporary, snapshot.head_tree(), &base_paths, attributes)
            .await?;

        let mut writer = self.store.create(&lock)?;
        let patch = self.diff(snapshot.head_tree(), &shelved_tree).await?;
        let files = self.store_files(&mut writer, &states, &base_files).await?;
        self.reach(Checkpoint::Captured)?;
        let shelf = writer.finish(name, now_ms(), files, &patch)?;

        let reverted = async {
            self.reach(Checkpoint::Stored)?;
            self.verify(&shelf, &temporary, snapshot.head_tree(), &shelved_tree)
                .await?;
            self.reach(Checkpoint::Verified)?;
            if self.git.head_tree().await? != snapshot.head_tree {
                bail!("Another commit was checked out in the meantime");
            }
            let changes = states
                .iter()
                .map(|state| {
                    let base = base_files.get(&state.path);
                    let new_file = if state.worktree == state.head {
                        None
                    } else {
                        Some(base.map(|base| with_permissions_of(base, state.disk.as_ref())))
                    };
                    Change {
                        path: state.path.clone(),
                        group: state.group,
                        expected: state.disk.clone(),
                        new_file,
                        old_index: state.index.clone(),
                        index: if self.raw_index_entry(&snapshot, state) != state.head {
                            IndexTarget::Entry(state.head.clone())
                        } else {
                            IndexTarget::Keep
                        },
                    }
                })
                .collect();
            self.execute(changes, &snapshot, &temporary, false).await
        }
        .await;
        let not_reverted = match reverted {
            Ok(not_reverted) => not_reverted,
            Err(error) => {
                // Nothing was reverted, so that this would only be a confusing copy.
                if let Err(delete_error) = self.store.delete_shelf(&lock, &shelf.id) {
                    log::error!("cannot remove the shelf of a failed operation: {delete_error:#}");
                }
                return Err(error);
            }
        };
        self.refresh_index().await;

        let reverted = shelf
            .files
            .iter()
            .map(|file| file.path.clone())
            .filter(|path| not_reverted.iter().all(|file| file.path != *path))
            .collect();
        Ok(ShelveOutcome {
            shelf,
            reverted,
            not_reverted,
        })
    }

    /// The last commit with the files as they are on disk.
    async fn worktree_tree(
        &self,
        snapshot: &Snapshot,
        states: &[PathState],
        temporary: &TemporaryDirectory,
    ) -> Result<String> {
        let index = temporary.join("capture");
        self.git
            .read_tree(&index, snapshot.head_tree.as_deref())
            .await?;
        let mut lines = IndexLines::default();
        for state in states {
            lines.set(&state.path, state.worktree.as_ref(), &snapshot.no_object);
        }
        self.git.update_index(Some(&index), &lines.bytes).await?;
        self.git.write_tree(&index).await
    }

    /// The changes of the files since the last commit. Nothing is changed.
    pub async fn patch(&self, paths: &[String]) -> Result<Vec<u8>> {
        let git_directory = self.git.git_directory().await?;
        let temporary = TemporaryDirectory::new(&git_directory)?;
        let snapshot = self.snapshot(&temporary).await?;
        let selection: BTreeSet<String> = paths.iter().cloned().collect();
        let states = self
            .states(&snapshot, &selection, &git_directory, &temporary)
            .await?;
        if states.iter().all(PathState::is_unchanged) {
            bail!("No changes to create a patch of");
        }
        let tree = self.worktree_tree(&snapshot, &states, &temporary).await?;
        self.diff(snapshot.head_tree(), &tree).await
    }

    /// The entry in the index, also if the addition was only announced.
    fn raw_index_entry(&self, snapshot: &Snapshot, state: &PathState) -> Option<TreeEntry> {
        snapshot.listing.index.get(&state.path).cloned()
    }

    async fn snapshot(&self, temporary: &TemporaryDirectory) -> Result<Snapshot> {
        let head_tree = self.git.head_tree().await?;
        let index = temporary.join("empty");
        self.git.read_tree(&index, None).await?;
        let empty_tree = self.git.write_tree(&index).await?;
        Ok(Snapshot {
            listing: self.git.listing(head_tree.as_deref()).await?,
            no_object: "0".repeat(empty_tree.len()),
            head_tree,
            empty_tree,
        })
    }

    /// Reads the selected files and every other name they have on a disk that ignores case.
    async fn states(
        &self,
        snapshot: &Snapshot,
        selection: &BTreeSet<String>,
        git_directory: &Path,
        temporary: &TemporaryDirectory,
    ) -> Result<Vec<PathState>> {
        let listing = &snapshot.listing;
        for path in selection {
            check_path(path)?;
        }
        let ignores_case =
            disk::is_same_file(&git_directory.join("HEAD"), &git_directory.join("hEaD"));
        let mut groups: BTreeMap<String, BTreeSet<&str>> = BTreeMap::default();
        for path in selection {
            let key = if ignores_case {
                path.to_lowercase()
            } else {
                path.clone()
            };
            groups.entry(key).or_default().insert(path);
        }
        if ignores_case {
            for path in listing
                .head
                .keys()
                .chain(listing.index.keys())
                .chain(&listing.unmerged)
            {
                if let Some(names) = groups.get_mut(&path.to_lowercase()) {
                    names.insert(path);
                }
            }
        }

        let selected = || groups.values().flatten().copied();
        for path in selected() {
            if listing.unmerged.contains(path) {
                bail!("“{path}” has conflicts that must be resolved first");
            }
            if listing.hidden.contains(path) {
                bail!("“{path}” is hidden from Git with skip-worktree or assume-unchanged");
            }
            let is_submodule = [&listing.head, &listing.index]
                .iter()
                .filter_map(|entries| entries.get(path))
                .any(|entry| entry.mode == SUBMODULE_MODE);
            if is_submodule {
                bail!("“{path}” is a submodule, and submodules cannot be shelved");
            }
        }
        let announced = {
            let empty_blob = self.git.line(None, &["hash-object", "--stdin"]).await?;
            let candidates = selected()
                .filter(|path| {
                    !listing.head.contains_key(*path)
                        && listing
                            .index
                            .get(*path)
                            .is_some_and(|entry| entry.object == empty_blob)
                })
                .map(String::from)
                .collect();
            self.git
                .intended_additions(snapshot.head_tree(), candidates)
                .await?
        };

        let mut states = Vec::new();
        let mut files: HashMap<String, usize> = HashMap::default();
        for (group, names) in groups.values().enumerate() {
            let owner = self.owner(listing, names)?;
            for path in names {
                let disk = if owner == Some(*path) {
                    disk::read(self.root(), path)?
                } else {
                    None
                };
                if disk.is_some() {
                    files.insert(path.to_string(), group);
                }
                states.push(PathState {
                    path: path.to_string(),
                    group,
                    head: listing.head.get(*path).cloned(),
                    index: listing
                        .index
                        .get(*path)
                        .filter(|_| !announced.contains(*path))
                        .cloned(),
                    disk,
                    worktree: None,
                });
            }
        }

        let index = temporary.join("worktree");
        self.git
            .read_tree(&index, snapshot.head_tree.as_deref())
            .await?;
        // Whether line endings are converted depends on the version in the index.
        let mut lines = IndexLines::default();
        let mut added = Vec::new();
        for state in &states {
            lines.set(&state.path, state.index.as_ref(), &snapshot.no_object);
            if state.disk.is_some() {
                added.extend(state.path.bytes());
                added.push(0);
            }
        }
        self.git.update_index(Some(&index), &lines.bytes).await?;
        if !added.is_empty() {
            self.git
                .run(
                    Some(&index),
                    &["update-index", "--add", "-z", "--stdin"],
                    &added,
                )
                .await?;
        }
        let tree = self.git.write_tree(&index).await?;
        let mut entries = self.git.tree_entries(&tree).await?;
        for state in &mut states {
            if let Some(file) = &state.disk {
                let entry = entries
                    .remove(&state.path)
                    .with_context(|| format!("git did not read “{}”", state.path))?;
                if (entry.mode == LINK_MODE) != file.is_link {
                    bail!(
                        "“{}” is a symbolic link that is not one on disk",
                        state.path
                    );
                }
                state.worktree = Some(entry);
            }
        }
        Ok(states)
    }

    /// The name that the file on disk belongs to.
    fn owner<'a>(&self, listing: &Listing, names: &BTreeSet<&'a str>) -> Result<Option<&'a str>> {
        if names.len() == 1 {
            return Ok(names.first().copied());
        }
        let refuse = || {
            let names: Vec<_> = names.iter().copied().collect();
            anyhow!("{} are the same file on this disk", names.join(", "))
        };
        if names
            .iter()
            .filter(|name| listing.head.contains_key(**name))
            .count()
            > 1
        {
            return Err(refuse());
        }
        let mut tracked = names
            .iter()
            .filter(|name| listing.index.contains_key(**name));
        if let Some(name) = tracked.next() {
            return match tracked.next() {
                Some(_) => Err(refuse()),
                None => Ok(Some(*name)),
            };
        }
        for name in names {
            if disk::is_spelled(self.root(), name)? {
                return Ok(Some(*name));
            }
        }
        match names.first() {
            Some(name) if disk::read(self.root(), name)?.is_some() => Err(refuse()),
            _ => Ok(None),
        }
    }

    /// Files of a tree with the bytes that a checkout would write.
    async fn checked_out(
        &self,
        temporary: &TemporaryDirectory,
        tree: &str,
        paths: &[&str],
        attributes: Option<&str>,
    ) -> Result<HashMap<String, DiskFile>> {
        let mut files = HashMap::default();
        if paths.is_empty() {
            return Ok(files);
        }
        let name = format!("checkout-{}", Uuid::new_v4().simple());
        let index = temporary.join(format!("{name}-index"));
        let directory = temporary.join(&name);
        fs::create_dir(&directory).context("creating a temporary folder")?;
        self.git.read_tree(&index, Some(tree)).await?;
        let mut input = Vec::new();
        for path in paths {
            input.extend(path.bytes());
            input.push(0);
        }
        let prefix = format!(
            "--prefix={}/",
            directory
                .to_str()
                .context("the path of the repository is not valid Unicode")?
        );
        let source;
        let mut arguments = Vec::new();
        if let Some(attributes) = attributes {
            source = format!("--attr-source={attributes}");
            arguments.push(source.as_str());
        }
        arguments.extend(["checkout-index", "-z", "--stdin", &prefix]);
        self.git.run(Some(&index), &arguments, &input).await?;
        for path in paths {
            let file = disk::read(&directory, path)?
                .with_context(|| format!("git did not check out “{path}”"))?;
            files.insert(path.to_string(), file);
        }
        fs::remove_dir_all(&directory).context("removing a temporary folder")?;
        Ok(files)
    }

    async fn diff(&self, old_tree: &str, new_tree: &str) -> Result<Vec<u8>> {
        let mut arguments = DIFF_ARGUMENTS.to_vec();
        arguments.extend([old_tree, new_tree]);
        self.git.run(None, &arguments, b"").await
    }

    async fn store_files(
        &self,
        writer: &mut ShelfWriter,
        states: &[PathState],
        base_files: &HashMap<String, DiskFile>,
    ) -> Result<Vec<ShelvedFile>> {
        let objects = states
            .iter()
            .flat_map(|state| [&state.head, &state.index, &state.worktree])
            .flatten()
            .map(|entry| entry.object.clone())
            .collect();
        let blobs = self.git.blobs(&objects).await?;
        let git_version = |writer: &mut ShelfWriter, entry: &TreeEntry| -> Result<GitVersion> {
            let content = blobs
                .get(&entry.object)
                .context("git did not print an object")?;
            Ok(GitVersion {
                mode: entry.mode,
                object: entry.object.clone(),
                content: writer.add(content)?,
            })
        };
        let disk_version = |writer: &mut ShelfWriter, file: &DiskFile| -> Result<DiskVersion> {
            Ok(DiskVersion {
                is_link: file.is_link,
                permissions: file.permissions,
                content: writer.add(&file.bytes)?,
            })
        };
        let mut files = Vec::new();
        for state in states {
            let staged = if state.index == state.head {
                None
            } else {
                Some(StagedVersion {
                    version: state
                        .index
                        .as_ref()
                        .map(|entry| git_version(writer, entry))
                        .transpose()?,
                })
            };
            files.push(ShelvedFile {
                path: state.path.clone(),
                base: state
                    .head
                    .as_ref()
                    .map(|entry| git_version(writer, entry))
                    .transpose()?,
                base_disk: base_files
                    .get(&state.path)
                    .map(|file| disk_version(writer, file))
                    .transpose()?,
                shelved: state
                    .worktree
                    .as_ref()
                    .map(|entry| git_version(writer, entry))
                    .transpose()?,
                shelved_disk: state
                    .disk
                    .as_ref()
                    .map(|file| disk_version(writer, file))
                    .transpose()?,
                staged,
            });
        }
        Ok(files)
    }

    /// Reads the shelf back from the disk and applies its patch to the base, which must give
    /// exactly what is about to be reverted.
    async fn verify(
        &self,
        shelf: &Shelf,
        temporary: &TemporaryDirectory,
        base_tree: &str,
        shelved_tree: &str,
    ) -> Result<()> {
        self.store
            .verify(shelf)
            .context("The changes were not shelved, because the shelf could not be read back")?;
        if base_tree == shelved_tree {
            return Ok(());
        }
        let index = temporary.join("verify");
        self.git.read_tree(&index, Some(base_tree)).await?;
        self.git
            .run(Some(&index), APPLY_ARGUMENTS, &self.store.patch(shelf)?)
            .await?;
        if self.git.write_tree(&index).await? != shelved_tree {
            bail!("The changes were not shelved, because the patch does not reproduce them");
        }
        Ok(())
    }

    /// Changes the index and the files, and returns the files that it left alone. On an error
    /// nothing was changed.
    async fn execute(
        &self,
        changes: Vec<Change>,
        snapshot: &Snapshot,
        temporary: &TemporaryDirectory,
        is_synced: bool,
    ) -> Result<Vec<SetAsideFile>> {
        let mut written = HashMap::default();
        for (number, change) in changes.iter().enumerate() {
            if let Some(Some(file)) = &change.new_file {
                let path = temporary.join(format!("new-{number}"));
                disk::write_new(&path, file, is_synced)?;
                written.insert(number, path);
            }
        }
        self.reach(Checkpoint::Prepared)?;

        let mut failed_groups: HashMap<usize, String> = HashMap::default();
        let listing = self.git.listing(snapshot.head_tree.as_deref()).await?;
        for change in &changes {
            let entry = |listing: &Listing| {
                (
                    listing.index.get(&change.path).cloned(),
                    listing.unmerged.contains(&change.path),
                )
            };
            if entry(&listing) != entry(&snapshot.listing) {
                failed_groups.insert(change.group, "It was staged in the meantime".into());
            } else if let Some(reason) = self.reason_not_to_touch(change, true) {
                failed_groups.insert(change.group, reason);
            }
        }

        let mut lines = IndexLines::default();
        for change in &changes {
            if !failed_groups.contains_key(&change.group) {
                match &change.index {
                    IndexTarget::Keep => {}
                    IndexTarget::Entry(entry) => {
                        lines.set(&change.path, entry.as_ref(), &snapshot.no_object)
                    }
                    IndexTarget::Conflict(stages) => {
                        lines.conflict(&change.path, stages, &snapshot.no_object)
                    }
                }
            }
        }
        self.git.update_index(None, &lines.bytes).await?;
        let groups_in_index: HashSet<_> = changes
            .iter()
            .map(|change| change.group)
            .filter(|group| !failed_groups.contains_key(group))
            .collect();
        // From here on every failure concerns single files.
        if let Err(error) = self.reach(Checkpoint::IndexUpdated) {
            for group in &groups_in_index {
                failed_groups.insert(*group, error.to_string());
            }
        }

        let mut touched_groups = HashSet::default();
        for change in &changes {
            if change.new_file.as_ref().is_none_or(Option::is_some)
                || change.expected.is_none()
                || failed_groups.contains_key(&change.group)
            {
                continue;
            }
            let removed = match self.reason_not_to_touch(change, false) {
                Some(reason) => Err(reason),
                None => {
                    disk::remove(self.root(), &change.path).map_err(|error| format!("{error:#}"))
                }
            };
            match removed {
                Ok(()) => {
                    touched_groups.insert(change.group);
                    if let Some(renamed) = changes.iter().find(|other| {
                        other.group == change.group && matches!(other.new_file, Some(Some(_)))
                    }) {
                        disk::remove_respelled_parents(self.root(), &change.path, &renamed.path);
                    }
                }
                Err(reason) => {
                    failed_groups.insert(change.group, reason);
                }
            }
        }
        for (number, change) in changes.iter().enumerate() {
            let Some(path) = written.get(&number) else {
                continue;
            };
            if failed_groups.contains_key(&change.group) {
                continue;
            }
            let moved = match self.reason_not_to_touch(change, false) {
                Some(reason) => Err(reason),
                None => disk::move_into_place(self.root(), path, &change.path)
                    .map_err(|error| format!("{error:#}")),
            };
            match moved {
                Ok(()) => {
                    if is_synced
                        && let Some(parent) = self.root().join(&change.path).parent()
                        && let Err(error) = sync_directory(parent)
                    {
                        log::warn!("{error:#}");
                    }
                }
                Err(mut reason) => {
                    if touched_groups.contains(&change.group) {
                        // The other name of the file was already removed.
                        for other in changes.iter().filter(|other| other.group == change.group) {
                            if let (Some(None), Some(file)) = (&other.new_file, &other.expected)
                                && let Err(error) =
                                    self.put_back(temporary, &other.path, file, number)
                            {
                                reason = format!("{reason}. {error:#}");
                            }
                        }
                    }
                    failed_groups.insert(change.group, reason);
                }
            }
        }

        let mut lines = IndexLines::default();
        for change in &changes {
            if failed_groups.contains_key(&change.group)
                && groups_in_index.contains(&change.group)
                && !matches!(change.index, IndexTarget::Keep)
            {
                lines.set(&change.path, change.old_index.as_ref(), &snapshot.no_object);
            }
        }
        let restored = self.git.update_index(None, &lines.bytes).await;
        Ok(changes
            .into_iter()
            .filter_map(|change| {
                let mut reason = failed_groups.get(&change.group)?.clone();
                if let Err(error) = &restored {
                    reason = format!("{reason}. What was staged could not be restored: {error:#}");
                }
                Some(SetAsideFile {
                    path: change.path,
                    reason,
                })
            })
            .collect())
    }

    fn put_back(
        &self,
        temporary: &TemporaryDirectory,
        path: &str,
        file: &DiskFile,
        number: usize,
    ) -> Result<()> {
        let written = temporary.join(format!("old-{number}"));
        disk::write_new(&written, file, true)?;
        disk::move_into_place(self.root(), &written, path)
            .with_context(|| format!("“{path}” is only on the shelf now"))
    }

    fn reason_not_to_touch(&self, change: &Change, has_other_name: bool) -> Option<String> {
        change.new_file.as_ref()?;
        match disk::read(self.root(), &change.path) {
            // The other name of this file is only removed later.
            Ok(Some(_))
                if has_other_name
                    && change.expected.is_none()
                    && !self.is_own_name(&change.path) =>
            {
                None
            }
            Ok(file) if disk::is_same(file.as_ref(), change.expected.as_ref()) => None,
            Ok(_) => Some("It was changed in the meantime".into()),
            Err(error) => Some(format!("{error:#}")),
        }
    }

    fn is_own_name(&self, path: &str) -> bool {
        disk::is_spelled(self.root(), path).unwrap_or(true)
    }

    async fn refresh_index(&self) {
        // This only saves Git from comparing the files again, and fails for unmerged ones.
        if let Err(error) = self
            .git
            .output(None, &["update-index", "-q", "--refresh"], b"", &[])
            .await
        {
            log::warn!("cannot refresh the index: {error:#}");
        }
    }

    /// Applies shelved changes. If one of them cannot be applied, nothing is changed and the
    /// error names the files. `paths` of `None` are all of them.
    pub async fn unshelve(
        &self,
        id: &str,
        paths: Option<&[String]>,
        is_applied_removed: bool,
    ) -> Result<UnshelveOutcome> {
        let lock = self.store.lock()?;
        let shelf = self.store.load(id)?;
        let git_directory = self.git.git_directory().await?;
        check_no_operation(&git_directory, "unshelve")?;
        let temporary = TemporaryDirectory::new(&git_directory)?;

        let files: Vec<&ShelvedFile> = match paths {
            None => shelf.files.iter().collect(),
            Some(paths) => {
                // A file whose name differs only in case was renamed, which is one change.
                let keys: HashSet<_> = paths.iter().map(|path| path.to_lowercase()).collect();
                let files: Vec<_> = shelf
                    .files
                    .iter()
                    .filter(|file| {
                        paths.contains(&file.path)
                            || (keys.contains(&file.path.to_lowercase())
                                && shelf.files.iter().any(|other| {
                                    paths.contains(&other.path) && is_case_rename(file, other)
                                }))
                    })
                    .collect();
                if paths
                    .iter()
                    .any(|path| files.iter().all(|file| file.path != *path))
                {
                    bail!("A file is no longer on the shelf");
                }
                files
            }
        };

        let snapshot = self.snapshot(&temporary).await?;
        let selection = files.iter().map(|file| file.path.clone()).collect();
        let states = self
            .states(&snapshot, &selection, &git_directory, &temporary)
            .await?;
        let mut groups: BTreeMap<usize, Vec<&PathState>> = BTreeMap::default();
        for state in &states {
            groups.entry(state.group).or_default().push(state);
        }

        let mut outcome = UnshelveOutcome::default();
        let mut changes = Vec::new();
        let mut objects: BTreeMap<&str, &ContentRef> = BTreeMap::default();
        let mut refused = Vec::new();
        for states in groups.values() {
            let planned = match states.as_slice() {
                [state] => {
                    let file = files
                        .iter()
                        .find(|file| file.path == state.path)
                        .context("a shelved file was lost")?;
                    self.plan(&shelf, file, state, &temporary)
                        .await
                        .map(|plan| vec![(*file, *state, plan)])
                }
                states => self.plan_rename(&shelf, &files, states),
            };
            let planned = match planned {
                Ok(planned) => planned,
                Err(error) => {
                    let names: Vec<_> = states.iter().map(|state| state.path.as_str()).collect();
                    refused.push(format!("{}: {error:#}", names.join(", ")));
                    continue;
                }
            };
            for (file, state, plan) in planned {
                let mut index = IndexTarget::Keep;
                if let Some(stages) = plan.conflict {
                    for version in [&file.base, &file.shelved].into_iter().flatten() {
                        objects.insert(&version.object, &version.content);
                    }
                    index = IndexTarget::Conflict(stages);
                    outcome.conflicted.push(file.path.clone());
                } else {
                    outcome.applied.push(file.path.clone());
                }
                if let Some(staged) = &file.staged {
                    let is_restorable = matches!(index, IndexTarget::Keep)
                        && state.index == state.head
                        && state.head == tree_entry_of(file.base.as_ref());
                    if is_restorable {
                        if let Some(version) = &staged.version {
                            objects.insert(&version.object, &version.content);
                        }
                        index = IndexTarget::Entry(tree_entry_of(staged.version.as_ref()));
                    } else if staged.version.as_ref().is_some_and(|version| {
                        [&file.base, &file.shelved]
                            .into_iter()
                            .flatten()
                            .all(|other| other.object != version.object)
                    }) && state.index != tree_entry_of(staged.version.as_ref())
                    {
                        outcome.without_staged.push(file.path.clone());
                    }
                }
                changes.push(Change {
                    path: file.path.clone(),
                    group: state.group,
                    expected: state.disk.clone(),
                    new_file: plan.new_file,
                    old_index: state.index.clone(),
                    index,
                });
            }
        }
        if !refused.is_empty() {
            bail!("Nothing was unshelved. {}", refused.join("\n"));
        }

        let names = objects.keys().map(|object| object.to_string()).collect();
        let existing = self.git.resolve_blobs(&names).await?;
        for (object, content) in objects {
            if !existing.contains_key(object) {
                self.git
                    .write_blob(object, &self.store.content(&shelf, content)?)
                    .await?;
            }
        }
        self.reach(Checkpoint::Verified)?;
        if self.git.head_tree().await? != snapshot.head_tree {
            bail!("Nothing was unshelved, because another commit was checked out in the meantime");
        }
        outcome.failed = self
            .execute(changes, &snapshot, &temporary, is_applied_removed)
            .await?;
        self.refresh_index().await;

        let is_done = |path: &String| outcome.failed.iter().all(|failed| failed.path != *path);
        outcome.applied.retain(is_done);
        outcome.conflicted.retain(is_done);
        outcome.without_staged.retain(is_done);
        if is_applied_removed {
            let removed = self.store.remove_files(&lock, id, |file| {
                outcome.applied.contains(&file.path) && !outcome.without_staged.contains(&file.path)
            });
            outcome.removal_error = removed.err().map(|error| format!("{error:#}"));
        }
        Ok(outcome)
    }

    fn disk_file(&self, shelf: &Shelf, version: Option<&DiskVersion>) -> Result<Option<DiskFile>> {
        version
            .map(|version| {
                Ok(DiskFile {
                    is_link: version.is_link,
                    permissions: version.permissions & 0o777,
                    bytes: self.store.content(shelf, &version.content)?,
                })
            })
            .transpose()
    }

    async fn plan(
        &self,
        shelf: &Shelf,
        file: &ShelvedFile,
        state: &PathState,
        temporary: &TemporaryDirectory,
    ) -> Result<Plan> {
        let base = self.disk_file(shelf, file.base_disk.as_ref())?;
        let shelved = self.disk_file(shelf, file.shelved_disk.as_ref())?;
        let current = state.disk.as_ref();
        let keep = Plan {
            new_file: None,
            conflict: None,
        };
        // The change may be only a staged one, in which case the file must not be touched.
        let has_change = file.base != file.shelved;
        if !has_change || disk::is_same(current, shelved.as_ref()) {
            return Ok(keep);
        }
        let is_base = disk::is_same(current, base.as_ref())
            || (state.worktree.is_some() && state.worktree == tree_entry_of(file.base.as_ref()));
        if is_base {
            return Ok(Plan {
                new_file: Some(shelved),
                conflict: None,
            });
        }

        let is_clean = state.is_unchanged();
        let refuse_unless_clean = || {
            if is_clean {
                Ok(())
            } else if state.head.is_none() && state.index.is_none() {
                bail!("there is already another file with this name, which is not in Git")
            } else {
                bail!("it has uncommitted changes that conflict with the shelved ones")
            }
        };
        let stages = || {
            [
                tree_entry_of(file.base.as_ref()),
                state.head.clone(),
                tree_entry_of(file.shelved.as_ref()),
            ]
        };
        let conflict = |new_file| Plan {
            new_file,
            conflict: Some(stages()),
        };

        let (Some(current), Some(new)) = (current, &shelved) else {
            refuse_unless_clean()?;
            // One side deleted the file that the other one changed. The changed one stays.
            return Ok(conflict(state.disk.is_none().then_some(shelved)));
        };
        let is_text =
            current.is_text() && new.is_text() && base.as_ref().is_none_or(DiskFile::is_text);
        if !is_text {
            refuse_unless_clean()?;
            return Ok(conflict(None));
        }
        let old = base.as_ref().map(|base| base.bytes.as_slice());
        let (merged, has_conflicts) = self
            .merge(
                temporary,
                &current.bytes,
                old.unwrap_or_default(),
                &new.bytes,
            )
            .await?;
        let is_executable = match &base {
            Some(base) if base.is_executable() == new.is_executable() => current.is_executable(),
            _ => new.is_executable(),
        };
        let merged = DiskFile {
            bytes: merged,
            ..current.clone()
        }
        .with_executable(is_executable);
        if has_conflicts {
            refuse_unless_clean()?;
            return Ok(conflict(Some(Some(merged))));
        }
        Ok(Plan {
            new_file: (!merged.is_same(current)).then_some(Some(merged)),
            conflict: None,
        })
    }

    /// A rename that only changes the case of a name is either applied exactly or not at all.
    fn plan_rename<'a>(
        &self,
        shelf: &Shelf,
        files: &[&'a ShelvedFile],
        states: &[&'a PathState],
    ) -> Result<Vec<(&'a ShelvedFile, &'a PathState, Plan)>> {
        let mut planned = Vec::new();
        for state in states {
            let Some(file) = files.iter().find(|file| file.path == state.path) else {
                bail!("another file has the same name on this disk");
            };
            let base = self.disk_file(shelf, file.base_disk.as_ref())?;
            let is_base = state.is_unchanged()
                && state.head == tree_entry_of(file.base.as_ref())
                && state.disk.is_some() == base.is_some();
            if !is_base {
                bail!("the file was changed, and its new name differs only in case");
            }
            let shelved = self.disk_file(shelf, file.shelved_disk.as_ref())?;
            planned.push((
                *file,
                *state,
                Plan {
                    new_file: (file.base != file.shelved).then_some(shelved),
                    conflict: None,
                },
            ));
        }
        Ok(planned)
    }

    async fn merge(
        &self,
        temporary: &TemporaryDirectory,
        current: &[u8],
        base: &[u8],
        shelved: &[u8],
    ) -> Result<(Vec<u8>, bool)> {
        let write = |name: &str, bytes: &[u8]| -> Result<String> {
            let path = temporary.join(name);
            fs::write(&path, bytes).context("writing a temporary file")?;
            Ok(path
                .to_str()
                .context("the path of the repository is not valid Unicode")?
                .to_string())
        };
        let current = write("merge-current", current)?;
        let base = write("merge-base", base)?;
        let shelved = write("merge-shelved", shelved)?;
        let arguments = [
            "merge-file",
            "-p",
            "-L",
            "Local",
            "-L",
            "Base",
            "-L",
            "Shelved",
            &current,
            &base,
            &shelved,
        ];
        let output = self.git.output(None, &arguments, b"", &[]).await?;
        match output.status.code() {
            Some(0) => Ok((output.stdout, false)),
            // The number of conflicts.
            Some(1..=127) => Ok((output.stdout, true)),
            _ => bail!(
                "git could not merge it: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        }
    }

    /// Puts a patch on the shelf without changing the working copy.
    pub async fn import(&self, name: &str, patch: &[u8]) -> Result<Shelf> {
        let lock = self.store.lock()?;
        let git_directory = self.git.git_directory().await?;
        let temporary = TemporaryDirectory::new(&git_directory)?;
        let snapshot = self.snapshot(&temporary).await?;
        let index = temporary.join("import");
        self.git
            .read_tree(&index, snapshot.head_tree.as_deref())
            .await?;

        // Where possible the patch is applied to the versions it was made from, so that later
        // changes to the files are merged when it is unshelved.
        let bases: Vec<_> = patch::sections(patch)
            .into_iter()
            .filter_map(patch::base_of)
            .filter(|base| check_path(&base.path).is_ok())
            .collect();
        let objects = bases.iter().map(|base| base.object.clone()).collect();
        let resolved = self.git.resolve_blobs(&objects).await?;
        let mut lines = IndexLines::default();
        for base in &bases {
            let head = snapshot.listing.head.get(&base.path);
            if base.object.bytes().all(|byte| byte == b'0') {
                lines.set(&base.path, None, &snapshot.no_object);
            } else if let Some(object) = resolved.get(&base.object) {
                let mode = base
                    .mode
                    .or(head.map(|entry| entry.mode))
                    .unwrap_or(0o100644);
                let entry = TreeEntry {
                    mode,
                    object: object.clone(),
                };
                lines.set(&base.path, Some(&entry), &snapshot.no_object);
            }
        }
        self.git.update_index(Some(&index), &lines.bytes).await?;
        let base_tree = self.git.write_tree(&index).await?;
        self.git
            .run(Some(&index), APPLY_ARGUMENTS, patch)
            .await
            .context("The patch does not fit the files of the repository")?;
        let shelved_tree = self.git.write_tree(&index).await?;

        let changed = self
            .git
            .run(
                None,
                &[
                    "diff-tree",
                    "-r",
                    "-z",
                    "--no-renames",
                    "--name-only",
                    &base_tree,
                    &shelved_tree,
                ],
                b"",
            )
            .await?;
        let paths: BTreeSet<String> = records(&changed)
            .map(|path| Ok(std::str::from_utf8(path)?.to_string()))
            .collect::<Result<_>>()
            .context("The patch contains names that are not valid Unicode")?;
        if paths.is_empty() {
            bail!("The patch contains no changes");
        }
        let base_entries = self.git.tree_entries(&base_tree).await?;
        let shelved_entries = self.git.tree_entries(&shelved_tree).await?;
        let mut states = Vec::new();
        for (group, path) in paths.iter().enumerate() {
            check_path(path)?;
            let head = base_entries.get(path).cloned();
            let worktree = shelved_entries.get(path).cloned();
            if [&head, &worktree]
                .into_iter()
                .flatten()
                .any(|entry| entry.mode == SUBMODULE_MODE)
            {
                bail!("“{path}” is a submodule, and submodules cannot be shelved");
            }
            states.push(PathState {
                path: path.clone(),
                group,
                index: head.clone(),
                head,
                disk: None,
                worktree,
            });
        }
        let existing = |entries: &BTreeMap<String, TreeEntry>| -> Vec<&str> {
            paths
                .iter()
                .filter(|path| entries.contains_key(*path))
                .map(String::as_str)
                .collect()
        };
        let base_files = self
            .checked_out(&temporary, &base_tree, &existing(&base_entries), None)
            .await?;
        let mut shelved_files = self
            .checked_out(&temporary, &shelved_tree, &existing(&shelved_entries), None)
            .await?;
        for state in &mut states {
            state.disk = shelved_files.remove(&state.path);
        }

        let mut writer = self.store.create(&lock)?;
        let patch = self.diff(&base_tree, &shelved_tree).await?;
        let files = self.store_files(&mut writer, &states, &base_files).await?;
        let shelf = writer.finish(name, now_ms(), files, &patch)?;
        if let Err(error) = self
            .verify(&shelf, &temporary, &base_tree, &shelved_tree)
            .await
        {
            self.store.delete_shelf(&lock, &shelf.id)?;
            return Err(error);
        }
        Ok(shelf)
    }
}

struct Plan {
    /// `None` leaves the file as it is.
    new_file: Option<Option<DiskFile>>,
    conflict: Option<[Option<TreeEntry>; 3]>,
}

fn is_case_rename(left: &ShelvedFile, right: &ShelvedFile) -> bool {
    left.path != right.path
        && left.path.to_lowercase() == right.path.to_lowercase()
        && left.shelved.is_some() != right.shelved.is_some()
}

fn tree_entry_of(version: Option<&GitVersion>) -> Option<TreeEntry> {
    version.map(|version| TreeEntry {
        mode: version.mode,
        object: version.object.clone(),
    })
}

/// The user may have restricted who can read the file, which Git knows nothing about.
fn with_permissions_of(base: &DiskFile, current: Option<&DiskFile>) -> DiskFile {
    match current {
        Some(current) if !current.is_link && !base.is_link => DiskFile {
            permissions: current.permissions,
            ..base.clone()
        }
        .with_executable(base.is_executable()),
        _ => base.clone(),
    }
}

fn check_path(path: &str) -> Result<()> {
    if path.ends_with('/') {
        bail!("“{path}” is a repository of its own, and those cannot be shelved");
    }
    let is_valid = !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\0')
        && path.split('/').all(|component| {
            !matches!(component, "" | "." | "..") && !component.eq_ignore_ascii_case(".git")
        });
    if !is_valid {
        bail!("“{path}” is not a file of the repository");
    }
    Ok(())
}

fn check_no_operation(git_directory: &Path, operation: &str) -> Result<()> {
    for (file, name) in [
        ("MERGE_HEAD", "merge"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
    ] {
        match fs::symlink_metadata(git_directory.join(file)) {
            Ok(_) => bail!("Finish or abort the {name} before you {operation} changes"),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("reading the state of the repository"),
        }
    }
    Ok(())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(all(test, unix))]
#[path = "repository_tests.rs"]
mod tests;
