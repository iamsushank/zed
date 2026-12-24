use anyhow::{Context as _, Result, anyhow, bail};
use chrono::{Datelike as _, TimeZone as _};
use collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::{
    fmt,
    fs::{self, File, OpenOptions, TryLockError},
    io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Files larger than this are never copied.
pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

pub const LABEL_ORIGINAL: &str = "Original";
pub const LABEL_SAVED: &str = "Saved";
pub const LABEL_EXTERNAL_CHANGE: &str = "External change";
pub const LABEL_DELETED: &str = "Deleted";

const MEGABYTE: u64 = 1024 * 1024;
/// Files are charged in whole blocks, since that is what they take on disk.
const BLOCK_BYTES: u64 = 4096;
/// Room for the lock, the usage file and the folder itself.
const STORE_OVERHEAD_BYTES: u64 = 256 * 1024;
/// An index of this size is read in well under a second.
const MAX_INDEX_BYTES: u64 = 64 * MEGABYTE;
/// Room for two copies of the largest file, so that a new one never takes the place of the
/// only other one.
const MIN_PATH_BYTES: u64 = 2 * MAX_FILE_BYTES;
const MIN_PATH_INDEX_BYTES: u64 = 128 * 1024;
const MAX_LABEL_CHARS: usize = 200;
const LOCK_TIMEOUT: Duration = Duration::from_secs(10);
/// A clock that ran ahead for longer than this is not followed.
const MAX_CLOCK_SKEW_MS: i64 = 60_000;

const INDEX_FILE: &str = "index.jsonl";
const BLOBS_DIR: &str = "blobs";
const ROOT_FILE: &str = "project-root";
const USAGE_FILE: &str = "usage.json";
const LOCK_FILE: &str = "lock";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Days on which something was recorded, not calendar days.
    pub working_days: u32,
    pub project_bytes: u64,
    pub total_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            working_days: 5,
            project_bytes: 256 * MEGABYTE,
            total_bytes: 1024 * MEGABYTE,
        }
    }
}

impl Limits {
    /// What the copies of one path may take, so that a file which some program keeps rewriting
    /// does not push out the history of all others.
    fn path_bytes(&self) -> u64 {
        (self.project_bytes / 8).max(MIN_PATH_BYTES)
    }

    /// The same for entries that share their copies.
    fn path_index_bytes(&self) -> u64 {
        (self.index_bytes() / 8).max(MIN_PATH_INDEX_BYTES)
    }

    /// What to prune a path to that would take `needed`, or `None` if that is within the limits.
    /// Half is freed, so that the index is not rewritten for every entry.
    fn path_prune_target(&self, needed: PathUsage) -> Option<PathUsage> {
        let copies_fit = needed.copies <= self.path_bytes();
        let index_fits = needed.index <= self.path_index_bytes();
        (!copies_fit || !index_fits).then(|| PathUsage {
            copies: if copies_fit {
                u64::MAX
            } else {
                self.path_bytes() / 2
            },
            index: if index_fits {
                u64::MAX
            } else {
                self.path_index_bytes() / 2
            },
        })
    }

    /// Entries that add no copy (labels, deletions) only grow the index, so it has its own bound.
    fn index_bytes(&self) -> u64 {
        (self.project_bytes.min(self.total_bytes) / 16).min(MAX_INDEX_BYTES)
    }
}

/// What pruning aims for, so that the next writes do not have to prune again.
fn prune_target(limit: u64) -> u64 {
    limit / 10 * 9
}

/// The SHA-256 of a file's bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ContentId([u8; 32]);

impl ContentId {
    pub fn of(content: &[u8]) -> Self {
        Self(Sha256::digest(content).into())
    }

    fn parse(text: &str) -> Option<Self> {
        let mut bytes = [0; 32];
        hex::decode_to_slice(text, &mut bytes).ok()?;
        Some(Self(bytes))
    }
}

impl fmt::Display for ContentId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&hex::encode(self.0))
    }
}

impl fmt::Debug for ContentId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "ContentId({})", hex::encode(&self.0[..4]))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EntryKind {
    Revision(ContentId),
    /// The file was deleted; its last content is kept.
    Deleted(ContentId),
    /// A named point in the history of every file of the project.
    Label,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub kind: EntryKind,
    /// Relative to the project root with `/` separators; empty for labels.
    pub path: Arc<str>,
    pub label: Arc<str>,
    pub timestamp_ms: i64,
    pub size: u64,
}

impl HistoryEntry {
    pub fn content_id(&self) -> Option<ContentId> {
        match self.kind {
            EntryKind::Revision(id) | EntryKind::Deleted(id) => Some(id),
            EntryKind::Label => None,
        }
    }

    pub fn is_label(&self) -> bool {
        self.kind == EntryKind::Label
    }

    pub fn is_deletion(&self) -> bool {
        matches!(self.kind, EntryKind::Deleted(_))
    }

    fn to_line(&self) -> Result<Vec<u8>> {
        let mut line = serde_json::to_vec(&IndexLine {
            kind: match self.kind {
                EntryKind::Revision(_) => LineKind::Revision,
                EntryKind::Deleted(_) => LineKind::Deleted,
                EntryKind::Label => LineKind::Label,
            },
            timestamp_ms: self.timestamp_ms,
            path: self.path.as_ref().into(),
            label: self.label.as_ref().into(),
            id: self.content_id().map(|id| id.to_string()),
            size: self.size,
        })?;
        line.push(b'\n');
        Ok(line)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordWhen {
    Always,
    /// Unless the content equals the last one recorded for the file.
    Changed,
    /// Only if the file has no history.
    Unrecorded,
}

#[derive(Clone, Debug)]
pub enum NewEntry {
    Revision {
        path: Arc<str>,
        content: Vec<u8>,
        label: Arc<str>,
        when: RecordWhen,
        /// When the file got this content, if that was earlier than now.
        modified_ms: Option<i64>,
    },
    /// The file is about to be deleted with this content.
    Deleting {
        path: Arc<str>,
        content: Vec<u8>,
    },
    /// The file is gone; its last recorded content is what is left of it.
    Deleted {
        path: Arc<str>,
    },
    Label {
        label: Arc<str>,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Appended {
    pub entries: usize,
    /// What the new copies take on disk.
    pub stored_bytes: u64,
}

#[derive(Serialize, Deserialize)]
struct IndexHeader {
    format: u32,
    /// Changes whenever the index is rewritten, so that other processes read it again.
    generation: String,
}

#[derive(Serialize, Deserialize)]
struct IndexLine<'a> {
    #[serde(rename = "k")]
    kind: LineKind,
    #[serde(rename = "t")]
    timestamp_ms: i64,
    #[serde(rename = "p", default, skip_serializing_if = "str::is_empty")]
    path: std::borrow::Cow<'a, str>,
    #[serde(rename = "l")]
    label: std::borrow::Cow<'a, str>,
    #[serde(rename = "h", default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(rename = "s", default)]
    size: u64,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
enum LineKind {
    #[serde(rename = "r")]
    Revision,
    #[serde(rename = "d")]
    Deleted,
    #[serde(rename = "l")]
    Label,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
struct ProjectUsage {
    blobs: u64,
    index: u64,
}

impl ProjectUsage {
    fn charge(&self) -> u64 {
        // The index counts twice, because pruning writes the new one beside the old one.
        self.blobs + 2 * on_disk(self.index) + BLOCK_BYTES
    }
}

type Usage = BTreeMap<String, ProjectUsage>;

fn on_disk(length: u64) -> u64 {
    length.div_ceil(BLOCK_BYTES).max(1) * BLOCK_BYTES
}

/// What the entries of one path add up to.
struct PathHistory {
    /// The last content recorded for the file.
    latest_id: ContentId,
    latest_size: u64,
    is_deleted: bool,
    copies: HashSet<ContentId>,
    usage: PathUsage,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PathUsage {
    /// Includes copies shared with other paths.
    copies: u64,
    index: u64,
}

/// The part of an index file read so far.
#[derive(Default)]
struct ProjectIndex {
    generation: String,
    read_bytes: u64,
    entries: Vec<HistoryEntry>,
    paths: HashMap<Arc<str>, PathHistory>,
    labels: HashSet<Arc<str>>,
    newest_ms: i64,
    /// The day on which old days were last dropped.
    checked_day: Option<i32>,
    swept: bool,
}

impl ProjectIndex {
    fn push(&mut self, mut entry: HistoryEntry, line_bytes: u64) {
        if let Some((path, _)) = self.paths.get_key_value(&entry.path) {
            entry.path = path.clone();
        }
        if let Some(label) = self.labels.get(&entry.label) {
            entry.label = label.clone();
        } else {
            self.labels.insert(entry.label.clone());
        }
        if let Some(id) = entry.content_id() {
            let history = self
                .paths
                .entry(entry.path.clone())
                .or_insert_with(|| PathHistory {
                    latest_id: id,
                    latest_size: entry.size,
                    is_deleted: false,
                    copies: HashSet::default(),
                    usage: PathUsage::default(),
                });
            history.latest_id = id;
            history.latest_size = entry.size;
            history.is_deleted = entry.is_deletion();
            if history.copies.insert(id) {
                history.usage.copies += on_disk(entry.size);
            }
            history.usage.index += line_bytes;
        }
        self.newest_ms = self.newest_ms.max(entry.timestamp_ms);
        self.entries.push(entry);
    }

    fn push_lines(&mut self, bytes: &[u8]) {
        for line in bytes.split(|byte| *byte == b'\n') {
            let line_bytes = line.len() as u64 + 1;
            // A crash can leave a torn line anywhere a write was cut short.
            let Ok(line) = serde_json::from_slice::<IndexLine>(line) else {
                continue;
            };
            let id = line.id.as_deref().and_then(ContentId::parse);
            let kind = match (line.kind, id) {
                (LineKind::Revision, Some(id)) => EntryKind::Revision(id),
                (LineKind::Deleted, Some(id)) => EntryKind::Deleted(id),
                (LineKind::Label, _) => EntryKind::Label,
                _ => continue,
            };
            let entry = HistoryEntry {
                kind,
                path: line.path.into(),
                label: line.label.into(),
                timestamp_ms: line.timestamp_ms,
                size: line.size,
            };
            self.push(entry, line_bytes);
        }
    }

    fn next_timestamp(&self, now: i64) -> i64 {
        if self.newest_ms > now && self.newest_ms - now < MAX_CLOCK_SKEW_MS {
            self.newest_ms
        } else {
            now
        }
    }
}

#[derive(Default)]
struct StoreState {
    limits: Limits,
    indexes: HashMap<String, ProjectIndex>,
    measured: bool,
}

/// Copies of the files of every project, below one folder that several processes can share.
///
/// `<root>/<project>/blobs/<id>` holds contents and `<root>/<project>/index.jsonl` one line per
/// entry. Writers hold `<root>/lock`; readers only rely on lines and renames being complete.
///
/// All methods block on the file system.
pub struct HistoryStore {
    root: PathBuf,
    /// Apart from the state, which stays locked while the disk is busy.
    limits: Mutex<Limits>,
    state: Mutex<StoreState>,
    clock: Box<dyn Fn() -> i64 + Send + Sync>,
}

pub fn now_ms() -> i64 {
    system_time_ms(SystemTime::now())
}

pub fn system_time_ms(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or(0)
}

/// Whether a file with this content may be copied at all: small UTF-8 text.
pub fn is_recordable(content: &[u8]) -> bool {
    content.len() as u64 <= MAX_FILE_BYTES
        && !content.contains(&0)
        && std::str::from_utf8(content).is_ok()
}

fn day_of(timestamp_ms: i64) -> i32 {
    chrono::Local
        .timestamp_millis_opt(timestamp_ms)
        .earliest()
        .map_or(0, |time| time.num_days_from_ce())
}

fn project_key(project: &Path) -> String {
    hex::encode(&Sha256::digest(project.as_os_str().as_encoded_bytes())[..8])
}

impl HistoryStore {
    /// Touches nothing on disk.
    pub fn new(root: PathBuf) -> Self {
        Self::with_clock(root, now_ms)
    }

    pub fn with_clock(root: PathBuf, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        Self {
            root,
            limits: Mutex::default(),
            state: Mutex::default(),
            clock: Box::new(clock),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether `path` is one of the store's own files.
    pub fn contains(&self, path: &Path) -> bool {
        path.starts_with(&self.root)
            || fs::canonicalize(&self.root).is_ok_and(|root| path.starts_with(root))
    }

    fn project_dir(&self, key: &str) -> PathBuf {
        self.root.join(key)
    }

    fn index_path(&self, key: &str) -> PathBuf {
        self.project_dir(key).join(INDEX_FILE)
    }

    fn blobs_dir(&self, key: &str) -> PathBuf {
        self.project_dir(key).join(BLOBS_DIR)
    }

    fn blob_path(&self, key: &str, id: ContentId) -> PathBuf {
        self.blobs_dir(key).join(id.to_string())
    }

    /// Records `entries` for the folder `project`. `folders` are the folders open in the same
    /// project, which share the limit per project.
    pub fn append(
        &self,
        project: &Path,
        folders: &[Arc<Path>],
        entries: Vec<NewEntry>,
    ) -> Result<Appended> {
        let mut state = self.state.lock();
        let _lock = self.lock()?;
        let mut writer = Writer::begin(self, &mut state)?;
        let key = project_key(project);
        let scope = scope_keys(project, folders);
        writer.sweep_once(&key)?;
        let mut appended = Appended::default();
        for entry in entries {
            if let Some(bytes) = writer.append(project, &key, &scope, entry)? {
                appended.entries += 1;
                appended.stored_bytes += bytes;
            }
        }
        if appended.entries > 0 {
            writer.drop_old_days(&scope)?;
        }
        writer.finish()?;
        Ok(appended)
    }

    pub fn limits(&self) -> Limits {
        *self.limits.lock()
    }

    /// Takes effect with the next write, or when [`Self::enforce_limits`] is called.
    pub fn set_limits(&self, limits: Limits) {
        *self.limits.lock() = limits;
    }

    /// Prunes the history of the project with these `folders`, and all history to the total.
    pub fn enforce_limits(&self, folders: &[Arc<Path>]) -> Result<()> {
        let mut state = self.state.lock();
        if !self.root.exists() {
            return Ok(());
        }
        let _lock = self.lock()?;
        let mut writer = Writer::begin(self, &mut state)?;
        let scope: BTreeSet<_> = folders.iter().map(|folder| project_key(folder)).collect();
        writer.drop_old_days(&scope)?;
        for key in &scope {
            writer.enforce_path_limits(key)?;
        }
        writer.make_room(None, &scope, 0, 0)?;
        writer.finish()
    }

    /// Deletes the history of these folders.
    pub fn clear(&self, folders: &[Arc<Path>]) -> Result<()> {
        let mut state = self.state.lock();
        if !self.root.exists() {
            return Ok(());
        }
        let _lock = self.lock()?;
        let mut writer = Writer::begin(self, &mut state)?;
        for folder in folders {
            writer.rewrite(&project_key(folder), Vec::new())?;
        }
        writer.finish()
    }

    /// Those of `paths` that have history and were not recorded as deleted.
    pub fn tracked(&self, project: &Path, paths: &[Arc<str>]) -> Result<Vec<Arc<str>>> {
        let mut state = self.state.lock();
        let index = self.refresh(&mut state, &project_key(project))?;
        Ok(paths
            .iter()
            .filter(|path| {
                index
                    .paths
                    .get(*path)
                    .is_some_and(|history| !history.is_deleted)
            })
            .cloned()
            .collect())
    }

    pub fn has_history(&self, project: &Path) -> Result<bool> {
        let mut state = self.state.lock();
        Ok(!self
            .refresh(&mut state, &project_key(project))?
            .entries
            .is_empty())
    }

    /// The revisions of the file at `path`, or of every file below it, and the project's labels,
    /// newest first.
    pub fn list(&self, project: &Path, path: &str) -> Result<Vec<HistoryEntry>> {
        let mut state = self.state.lock();
        let index = self.refresh(&mut state, &project_key(project))?;
        let mut entries: Vec<_> = index
            .entries
            .iter()
            .rev()
            .filter(|entry| {
                entry.is_label()
                    || path.is_empty()
                    || entry
                        .path
                        .strip_prefix(path)
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
            .cloned()
            .collect();
        drop(state);
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.timestamp_ms));
        Ok(entries)
    }

    /// The exact bytes recorded as `id`.
    pub fn content(&self, project: &Path, id: ContentId) -> Result<Vec<u8>> {
        let content = match fs::read(self.blob_path(&project_key(project), id)) {
            Ok(content) => content,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                bail!("This revision is no longer in Local History")
            }
            Err(error) => return Err(error).context("reading Local History"),
        };
        if ContentId::of(&content) != id {
            bail!("This revision is damaged in Local History");
        }
        Ok(content)
    }

    fn lock(&self) -> Result<File> {
        create_private_dir(&self.root)?;
        let file = private_file_options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(self.root.join(LOCK_FILE))
            .context("opening the Local History lock")?;
        let started = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) if started.elapsed() < LOCK_TIMEOUT => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(TryLockError::WouldBlock) => {
                    bail!("Local History is locked by another process")
                }
                Err(TryLockError::Error(error)) => {
                    return Err(error).context("locking Local History");
                }
            }
        }
    }

    /// Reads what other processes added to the index since the last call.
    fn refresh<'a>(&self, state: &'a mut StoreState, key: &str) -> Result<&'a mut ProjectIndex> {
        let index = state.indexes.entry(key.to_string()).or_default();
        let mut file = match File::open(self.index_path(key)) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if index.read_bytes > 0 {
                    *index = ProjectIndex::default();
                }
                return Ok(index);
            }
            Err(error) => return Err(error).context("opening the Local History index"),
        };
        let length = file.metadata()?.len();
        let mut header = [0; 128];
        let header_length = file.read(&mut header)?;
        let generation = header[..header_length]
            .split(|byte| *byte == b'\n')
            .next()
            .and_then(|line| serde_json::from_slice::<IndexHeader>(line).ok())
            .map(|header| header.generation)
            .unwrap_or_default();
        if generation != index.generation || length < index.read_bytes {
            *index = ProjectIndex {
                generation,
                ..Default::default()
            };
        }
        if length > index.read_bytes {
            file.seek(SeekFrom::Start(index.read_bytes))?;
            let mut added = Vec::new();
            file.read_to_end(&mut added)?;
            if let Some(end) = added.iter().rposition(|byte| *byte == b'\n') {
                index.push_lines(&added[..end]);
                index.read_bytes += end as u64 + 1;
            }
        }
        Ok(index)
    }

    fn measure(&self) -> Result<Usage> {
        let mut usage = Usage::default();
        for project in fs::read_dir(&self.root)? {
            let project = project?;
            if !project.file_type()?.is_dir() {
                continue;
            }
            let key = project.file_name().to_string_lossy().into_owned();
            let mut project_usage = ProjectUsage::default();
            match fs::read_dir(self.blobs_dir(&key)) {
                Ok(blobs) => {
                    for blob in blobs {
                        project_usage.blobs += on_disk(blob?.metadata()?.len());
                    }
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error).context("measuring Local History"),
            }
            for entry in fs::read_dir(project.path())? {
                let entry = entry?;
                let name = entry.file_name();
                if entry.file_type()?.is_file() && name != ROOT_FILE {
                    project_usage.index += entry.metadata()?.len();
                }
            }
            usage.insert(key, project_usage);
        }
        Ok(usage)
    }
}

fn scope_keys(project: &Path, folders: &[Arc<Path>]) -> BTreeSet<String> {
    folders
        .iter()
        .map(|folder| project_key(folder))
        .chain([project_key(project)])
        .collect()
}

/// A change of the store, made with its lock held.
struct Writer<'a> {
    store: &'a HistoryStore,
    state: &'a mut StoreState,
    usage: Usage,
    /// Nobody else writes while the lock is held, so each index is brought up to date once.
    refreshed: HashSet<String>,
}

impl<'a> Writer<'a> {
    fn begin(store: &'a HistoryStore, state: &'a mut StoreState) -> Result<Self> {
        let usage_path = store.root.join(USAGE_FILE);
        let known_usage = if state.measured {
            fs::read(&usage_path)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        } else {
            None
        };
        // Without the file, whoever comes after a crash measures again.
        match fs::remove_file(&usage_path) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("updating the size of Local History"),
        }
        let usage = match known_usage {
            Some(usage) => usage,
            None => store.measure()?,
        };
        state.measured = true;
        let limits = store.limits();
        if state.limits != limits {
            state.limits = limits;
            for index in state.indexes.values_mut() {
                index.checked_day = None;
            }
        }
        Ok(Self {
            store,
            state,
            usage,
            refreshed: HashSet::default(),
        })
    }

    fn index(&mut self, key: &str) -> Result<&mut ProjectIndex> {
        if self.refreshed.contains(key) {
            return Ok(self.state.indexes.entry(key.to_string()).or_default());
        }
        self.refreshed.insert(key.to_string());
        self.store.refresh(self.state, key)
    }

    fn finish(self) -> Result<()> {
        write_private_file(
            &self.store.root.join(USAGE_FILE),
            &serde_json::to_vec(&self.usage)?,
        )
    }

    fn project_usage(&self, key: &str) -> ProjectUsage {
        self.usage.get(key).copied().unwrap_or_default()
    }

    fn charge<'b>(&self, keys: impl IntoIterator<Item = &'b String>) -> u64 {
        keys.into_iter()
            .filter_map(|key| self.usage.get(key))
            .map(ProjectUsage::charge)
            .sum()
    }

    fn total_charge(&self) -> u64 {
        STORE_OVERHEAD_BYTES + self.charge(self.usage.keys())
    }

    /// Returns what the entry's copy takes on disk, or `None` when nothing was recorded.
    fn append(
        &mut self,
        project: &Path,
        key: &str,
        scope: &BTreeSet<String>,
        entry: NewEntry,
    ) -> Result<Option<u64>> {
        let now = (self.store.clock)();
        let index = self.index(key)?;
        let next_timestamp = index.next_timestamp(now);
        let (entry, content) = match entry {
            NewEntry::Revision {
                path,
                content,
                label,
                when,
                modified_ms,
            } => {
                if !is_recordable(&content) {
                    return Ok(None);
                }
                let id = ContentId::of(&content);
                let history = index.paths.get(&path);
                let is_needed = match when {
                    RecordWhen::Always => true,
                    RecordWhen::Changed => !history
                        .is_some_and(|history| history.latest_id == id && !history.is_deleted),
                    RecordWhen::Unrecorded => history.is_none(),
                };
                if !is_needed {
                    return Ok(None);
                }
                let timestamp_ms = match modified_ms {
                    // Not before the oldest entry, or the file would add a day of its own and be
                    // the first to go.
                    Some(modified_ms) => index
                        .entries
                        .iter()
                        .map(|entry| entry.timestamp_ms)
                        .min()
                        .map_or(next_timestamp, |oldest| {
                            modified_ms.max(oldest - 1).min(next_timestamp)
                        }),
                    None => next_timestamp,
                };
                let entry = HistoryEntry {
                    kind: EntryKind::Revision(id),
                    path,
                    label,
                    timestamp_ms,
                    size: content.len() as u64,
                };
                (entry, Some((id, content)))
            }
            NewEntry::Deleting { path, content } => {
                if !is_recordable(&content) {
                    return Ok(None);
                }
                let id = ContentId::of(&content);
                let entry = HistoryEntry {
                    kind: EntryKind::Deleted(id),
                    path,
                    label: LABEL_DELETED.into(),
                    timestamp_ms: next_timestamp,
                    size: content.len() as u64,
                };
                (entry, Some((id, content)))
            }
            NewEntry::Deleted { path } => {
                let Some(history) = index.paths.get(&path).filter(|history| !history.is_deleted)
                else {
                    return Ok(None);
                };
                let entry = HistoryEntry {
                    kind: EntryKind::Deleted(history.latest_id),
                    path,
                    label: LABEL_DELETED.into(),
                    timestamp_ms: next_timestamp,
                    size: history.latest_size,
                };
                (entry, None)
            }
            NewEntry::Label { label } => {
                let label: String = label.trim().chars().take(MAX_LABEL_CHARS).collect();
                if label.is_empty() {
                    bail!("the label is empty");
                }
                let entry = HistoryEntry {
                    kind: EntryKind::Label,
                    path: "".into(),
                    label: label.into(),
                    // After everything recorded before it, so that it tells the two apart.
                    timestamp_ms: next_timestamp.max(
                        index
                            .newest_ms
                            .saturating_add(1)
                            .min(next_timestamp.saturating_add(1)),
                    ),
                    size: 0,
                };
                (entry, None)
            }
        };

        let line = entry.to_line()?;
        self.make_room_in_path(key, &entry, line.len() as u64)?;
        let new_blob_bytes = match &content {
            Some((id, content)) if !self.has_blob(key, *id, content.len()) => {
                on_disk(content.len() as u64)
            }
            _ => 0,
        };
        if !self.make_room(Some(key), scope, new_blob_bytes, line.len() as u64)? {
            return Ok(None);
        }

        let mut stored_bytes = 0;
        if let Some((id, content)) = content {
            // Pruning may just have deleted the copy this entry would have shared.
            if !self.has_blob(key, id, content.len()) {
                stored_bytes = on_disk(content.len() as u64);
                if new_blob_bytes == 0
                    && !self.make_room(Some(key), scope, stored_bytes, line.len() as u64)?
                {
                    return Ok(None);
                }
                self.create_project(project, key)?;
                self.usage.entry(key.to_string()).or_default().blobs += stored_bytes;
                write_private_file(&self.store.blob_path(key, id), &content)?;
            }
        } else if entry.is_deletion() && !self.index(key)?.paths.contains_key(&entry.path) {
            return Ok(None);
        }
        self.create_project(project, key)?;
        self.append_line(key, entry, &line)?;
        Ok(Some(stored_bytes))
    }

    fn has_blob(&self, key: &str, id: ContentId, length: usize) -> bool {
        // A crash can leave a short file, which has to be written again.
        fs::metadata(self.store.blob_path(key, id))
            .is_ok_and(|metadata| metadata.len() == length as u64)
    }

    fn create_project(&mut self, project: &Path, key: &str) -> Result<()> {
        if self.usage.contains_key(key) && self.store.blobs_dir(key).exists() {
            return Ok(());
        }
        create_private_dir(&self.store.blobs_dir(key))?;
        write_private_file(
            &self.store.project_dir(key).join(ROOT_FILE),
            project.as_os_str().as_encoded_bytes(),
        )?;
        self.usage.entry(key.to_string()).or_default();
        Ok(())
    }

    fn append_line(&mut self, key: &str, entry: HistoryEntry, line: &[u8]) -> Result<()> {
        let mut file = private_file_options()
            .create(true)
            .append(true)
            .open(self.store.index_path(key))
            .context("opening the Local History index")?;
        let index = self.index(key)?;
        let length = file.metadata()?.len();
        let mut bytes = Vec::with_capacity(line.len() + 1);
        if length == 0 {
            let header = new_header();
            index.generation = header.generation.clone();
            bytes = serde_json::to_vec(&header)?;
            bytes.push(b'\n');
        } else if length != index.read_bytes {
            // Ends the line a crash cut short.
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(line);
        file.write_all(&bytes)
            .context("writing the Local History index")?;
        index.read_bytes = length + bytes.len() as u64;
        index.push(entry, line.len() as u64);
        let index_bytes = index.read_bytes;
        self.usage.entry(key.to_string()).or_default().index = index_bytes;
        Ok(())
    }

    /// Drops entries of the file that `new_entry` is for, if it would cross the limits per path.
    fn make_room_in_path(
        &mut self,
        key: &str,
        new_entry: &HistoryEntry,
        line_bytes: u64,
    ) -> Result<()> {
        let Some(id) = new_entry.content_id() else {
            return Ok(());
        };
        let limits = self.state.limits;
        let Some(history) = self.index(key)?.paths.get(&new_entry.path) else {
            return Ok(());
        };
        let copy_bytes = if history.copies.contains(&id) {
            0
        } else {
            on_disk(new_entry.size)
        };
        let needed = PathUsage {
            copies: history.usage.copies + copy_bytes,
            index: history.usage.index + line_bytes,
        };
        let Some(target) = limits.path_prune_target(needed) else {
            return Ok(());
        };
        self.prune_paths(
            key,
            HashMap::from_iter([(new_entry.path.clone(), target)]),
            !new_entry.is_deletion(),
        )
    }

    fn enforce_path_limits(&mut self, key: &str) -> Result<()> {
        let limits = self.state.limits;
        let targets: HashMap<_, _> = self
            .index(key)?
            .paths
            .iter()
            .filter_map(|(path, history)| {
                Some((path.clone(), limits.path_prune_target(history.usage)?))
            })
            .collect();
        if targets.is_empty() {
            return Ok(());
        }
        self.prune_paths(key, targets, false)
    }

    /// Drops entries of these paths, and of no others, until each path takes at most its target.
    /// With `before_revision`, a newer revision of the path is about to be added.
    fn prune_paths(
        &mut self,
        key: &str,
        targets: HashMap<Arc<str>, PathUsage>,
        before_revision: bool,
    ) -> Result<()> {
        let index = self.index(key)?;
        let mut path_entries: HashMap<Arc<str>, Vec<(usize, &HistoryEntry)>> = HashMap::default();
        for (position, entry) in index.entries.iter().enumerate() {
            if !entry.is_label() && targets.contains_key(&entry.path) {
                path_entries
                    .entry(entry.path.clone())
                    .or_default()
                    .push((position, entry));
            }
        }
        let mut dropped = HashSet::default();
        for (path, entries) in path_entries {
            if let Some(target) = targets.get(&path) {
                dropped.extend(entries_to_drop(&entries, *target, before_revision)?);
            }
        }
        if dropped.is_empty() {
            return Ok(());
        }
        let kept = std::mem::take(&mut index.entries)
            .into_iter()
            .enumerate()
            .filter_map(|(position, entry)| (!dropped.contains(&position)).then_some(entry))
            .collect();
        self.rewrite(key, kept)
    }

    /// Drops the oldest entries until a copy of `blob_bytes` and an index line of `line_bytes`
    /// fit in every limit. Returns whether they do.
    fn make_room(
        &mut self,
        key: Option<&str>,
        scope: &BTreeSet<String>,
        blob_bytes: u64,
        line_bytes: u64,
    ) -> Result<bool> {
        let limits = self.state.limits;
        let index_limit = limits.index_bytes();
        if let Some(key) = key
            && self.project_usage(key).index + line_bytes > index_limit
        {
            self.prune(
                &BTreeSet::from([key.to_string()]),
                u64::MAX,
                prune_target(index_limit),
            )?;
        }

        // One block more for a line that starts a new one, and for the header of a new index.
        let needed = if line_bytes == 0 {
            blob_bytes
        } else {
            blob_bytes + 2 * (on_disk(line_bytes) + BLOCK_BYTES) + BLOCK_BYTES
        };
        if self.charge(scope) + needed > limits.project_bytes {
            let target = prune_target(limits.project_bytes).saturating_sub(needed);
            self.prune(scope, target, u64::MAX)?;
        }
        if self.total_charge() + needed > limits.total_bytes {
            let target = prune_target(limits.total_bytes)
                .saturating_sub(needed)
                .saturating_sub(STORE_OVERHEAD_BYTES);
            let every_project = self.usage.keys().cloned().collect();
            self.prune(&every_project, target, u64::MAX)?;
        }
        Ok(self.charge(scope) + needed <= limits.project_bytes
            && self.total_charge() + needed <= limits.total_bytes)
    }

    /// Drops the oldest entries of these projects until they take at most `max_charge` together
    /// and none of their indexes is longer than `max_index`.
    fn prune(&mut self, keys: &BTreeSet<String>, max_charge: u64, max_index: u64) -> Result<()> {
        struct Candidate {
            blobs: HashMap<ContentId, (usize, u64)>,
            usage: ProjectUsage,
            dropped: Vec<bool>,
            dropped_count: usize,
        }

        let was_loaded: HashSet<String> = self.state.indexes.keys().cloned().collect();
        let mut order = Vec::new();
        let mut candidates = BTreeMap::default();
        for key in keys {
            if !self.usage.contains_key(key) {
                continue;
            }
            let index = self.index(key)?;
            let mut candidate = Candidate {
                blobs: HashMap::default(),
                usage: ProjectUsage::default(),
                dropped: vec![false; index.entries.len()],
                dropped_count: 0,
            };
            for (position, entry) in index.entries.iter().enumerate() {
                let line_bytes = entry.to_line()?.len() as u64;
                order.push((entry.timestamp_ms, key.clone(), position, line_bytes));
                candidate.usage.index += line_bytes;
                if let Some(id) = entry.content_id() {
                    let blob = candidate
                        .blobs
                        .entry(id)
                        .or_insert((0, on_disk(entry.size)));
                    if blob.0 == 0 {
                        candidate.usage.blobs += blob.1;
                    }
                    blob.0 += 1;
                }
            }
            candidates.insert(key.clone(), candidate);
        }
        order.sort_unstable();

        let mut charge: u64 = candidates
            .values()
            .map(|candidate| candidate.usage.charge())
            .sum();
        for (_, key, position, line_bytes) in order {
            let Some(candidate) = candidates.get_mut(&key) else {
                continue;
            };
            if charge <= max_charge && candidate.usage.index <= max_index {
                break;
            }
            let Some(entry) = self
                .state
                .indexes
                .get(&key)
                .and_then(|index| index.entries.get(position))
            else {
                continue;
            };
            charge -= candidate.usage.charge();
            candidate.usage.index -= line_bytes;
            if let Some(blob) = entry
                .content_id()
                .and_then(|id| candidate.blobs.get_mut(&id))
            {
                blob.0 -= 1;
                if blob.0 == 0 {
                    candidate.usage.blobs -= blob.1;
                }
            }
            if let Some(dropped) = candidate.dropped.get_mut(position) {
                *dropped = true;
            }
            candidate.dropped_count += 1;
            if candidate.dropped_count < candidate.dropped.len() {
                charge += candidate.usage.charge();
            }
        }

        for (key, candidate) in candidates {
            // Rewriting also deletes copies that a crash left without an entry.
            let has_leftovers =
                self.project_usage(&key).blobs > candidate.usage.blobs && max_charge < u64::MAX;
            if candidate.dropped_count == 0 && !has_leftovers {
                continue;
            }
            let entries = self
                .state
                .indexes
                .get_mut(&key)
                .map(|index| std::mem::take(&mut index.entries))
                .unwrap_or_default();
            let kept = entries
                .into_iter()
                .zip(candidate.dropped)
                .filter_map(|(entry, dropped)| (!dropped).then_some(entry))
                .collect();
            self.rewrite(&key, kept)?;
        }
        self.state.indexes.retain(|key, _| was_loaded.contains(key));
        self.refreshed.retain(|key| was_loaded.contains(key));
        Ok(())
    }

    fn drop_old_days(&mut self, scope: &BTreeSet<String>) -> Result<()> {
        let today = day_of((self.store.clock)());
        let is_checked = scope.iter().all(|key| {
            self.state
                .indexes
                .get(key)
                .is_some_and(|index| index.checked_day == Some(today))
        });
        if is_checked {
            return Ok(());
        }
        let mut days = BTreeSet::new();
        for key in scope {
            let index = self.index(key)?;
            let mut last_day = None;
            for entry in &index.entries {
                if entry.is_label() {
                    continue;
                }
                let day = day_of(entry.timestamp_ms);
                if last_day != Some(day) {
                    days.insert(day);
                    last_day = Some(day);
                }
            }
        }
        // A day counts from its first change on, so until then it has to be checked again.
        let checked_day = days.contains(&today).then_some(today);
        let kept_days = self.state.limits.working_days.max(1) as usize;
        let first_day = days.iter().rev().nth(kept_days - 1).copied();
        for key in scope {
            let index = self.index(key)?;
            if let Some(first_day) = first_day
                && index
                    .entries
                    .iter()
                    .any(|entry| day_of(entry.timestamp_ms) < first_day)
            {
                let kept = std::mem::take(&mut index.entries)
                    .into_iter()
                    .filter(|entry| day_of(entry.timestamp_ms) >= first_day)
                    .collect();
                self.rewrite(key, kept)?;
            }
            if let Some(index) = self.state.indexes.get_mut(key) {
                index.checked_day = checked_day;
            }
        }
        Ok(())
    }

    /// Deletes what a crash left in the project's folder, once per process.
    fn sweep_once(&mut self, key: &str) -> Result<()> {
        let index = self.index(key)?;
        if !std::mem::replace(&mut index.swept, true) && self.usage.contains_key(key) {
            self.sweep(key)?;
        }
        Ok(())
    }

    fn sweep(&mut self, key: &str) -> Result<()> {
        let index = self.index(key)?;
        let kept: HashMap<String, u64> = index
            .entries
            .iter()
            .filter_map(|entry| Some((entry.content_id()?.to_string(), on_disk(entry.size))))
            .collect();
        let index_bytes = index.read_bytes;
        let mut blob_bytes = 0;
        match fs::read_dir(self.store.blobs_dir(key)) {
            Ok(blobs) => {
                for blob in blobs {
                    let blob = blob?;
                    if let Some(bytes) = blob.file_name().to_str().and_then(|name| kept.get(name)) {
                        blob_bytes += bytes;
                    } else if let Err(error) = fs::remove_file(blob.path()) {
                        log::warn!("cannot remove an old Local History copy: {error}");
                        blob_bytes += blob
                            .metadata()
                            .map_or(0, |metadata| on_disk(metadata.len()));
                    }
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("cleaning up Local History"),
        }
        for entry in fs::read_dir(self.store.project_dir(key))? {
            let entry = entry?;
            if is_temporary(&entry.path()) {
                fs::remove_file(entry.path())?;
            }
        }
        self.usage.insert(
            key.to_string(),
            ProjectUsage {
                blobs: blob_bytes,
                index: index_bytes,
            },
        );
        Ok(())
    }

    /// Replaces the index and deletes the copies that no entry needs any more, in this order, so
    /// that a crash in between leaves no entry without its copy.
    fn rewrite(&mut self, key: &str, entries: Vec<HistoryEntry>) -> Result<()> {
        let previous = self.state.indexes.remove(key);
        let index_path = self.store.index_path(key);
        if entries.is_empty() {
            for result in [
                fs::remove_file(&index_path),
                fs::remove_dir_all(self.store.project_dir(key)),
            ] {
                match result {
                    Err(error) if error.kind() != ErrorKind::NotFound => {
                        return Err(error).context("deleting Local History");
                    }
                    _ => {}
                }
            }
            self.usage.remove(key);
            self.state.indexes.insert(
                key.to_string(),
                ProjectIndex {
                    swept: true,
                    checked_day: previous.and_then(|index| index.checked_day),
                    ..Default::default()
                },
            );
            return Ok(());
        }

        let header = new_header();
        let mut bytes = serde_json::to_vec(&header)?;
        bytes.push(b'\n');
        let mut index = ProjectIndex::default();
        for entry in entries {
            let line = entry.to_line()?;
            bytes.extend_from_slice(&line);
            index.push(entry, line.len() as u64);
        }
        let temporary_path = temporary_path(&index_path);
        let mut file = private_file_options()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&temporary_path)?;
        file.write_all(&bytes)?;
        // The old index is about to go, so the new one has to survive a power cut.
        file.sync_all()?;
        drop(file);
        #[cfg(test)]
        tests::observe_disk(&self.store.root);
        fs::rename(&temporary_path, &index_path).context("replacing the Local History index")?;

        index.generation = header.generation;
        index.read_bytes = bytes.len() as u64;
        index.swept = true;
        index.checked_day = previous.and_then(|index| index.checked_day);
        self.state.indexes.insert(key.to_string(), index);
        self.sweep(key)
    }
}

/// The positions of those `entries` of one path that have to go until the rest fits `target`:
/// first what programs wrote, then what the user did, each from the oldest on.
fn entries_to_drop(
    entries: &[(usize, &HistoryEntry)],
    target: PathUsage,
    before_revision: bool,
) -> Result<Vec<usize>> {
    let newest_revision = entries
        .iter()
        .rfind(|(_, entry)| !entry.is_deletion())
        .filter(|_| !before_revision)
        .map(|(position, _)| *position);
    let last_deletion = entries
        .iter()
        .rfind(|(_, entry)| entry.is_deletion())
        .map(|(position, _)| *position);
    let is_external = |entry: &HistoryEntry| entry.label.as_ref() == LABEL_EXTERNAL_CHANGE;
    let user_contents: HashSet<_> = entries
        .iter()
        .filter(|(_, entry)| !entry.is_deletion() && !is_external(entry))
        .filter_map(|(_, entry)| entry.content_id())
        .collect();

    let mut usage = PathUsage::default();
    let mut copies: HashMap<ContentId, usize> = HashMap::default();
    let mut order = Vec::with_capacity(entries.len());
    for (position, entry) in entries {
        let Some(id) = entry.content_id() else {
            continue;
        };
        let line_bytes = entry.to_line()?.len() as u64;
        usage.index += line_bytes;
        let uses = copies.entry(id).or_default();
        if *uses == 0 {
            usage.copies += on_disk(entry.size);
        }
        *uses += 1;
        let rank = if is_external(entry) {
            0
        } else if entry.is_deletion() && !user_contents.contains(&id) {
            // A program that keeps deleting and writing the file would otherwise push out what
            // the user saved, because these hold the copies of its external changes.
            1
        } else {
            2
        };
        order.push((
            rank,
            entry.timestamp_ms,
            *position,
            id,
            entry.size,
            line_bytes,
        ));
    }
    order.sort_unstable();

    let mut dropped = Vec::new();
    for (_, _, position, id, size, line_bytes) in order {
        if usage.copies <= target.copies && usage.index <= target.index {
            break;
        }
        if Some(position) == newest_revision || Some(position) == last_deletion {
            continue;
        }
        usage.index -= line_bytes;
        if let Some(uses) = copies.get_mut(&id) {
            *uses -= 1;
            if *uses == 0 {
                usage.copies -= on_disk(size);
            }
        }
        dropped.push(position);
    }
    Ok(dropped)
}

fn new_header() -> IndexHeader {
    IndexHeader {
        format: 1,
        generation: uuid::Uuid::new_v4().simple().to_string(),
    }
}

fn temporary_path(path: &Path) -> PathBuf {
    path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()))
}

fn is_temporary(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "tmp")
}

fn private_file_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options
}

fn create_private_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .context("creating the Local History folder")
}

/// Readers see either no file or the complete one.
fn write_private_file(path: &Path, content: &[u8]) -> Result<()> {
    let temporary_path = temporary_path(path);
    let result = private_file_options()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&temporary_path)
        .and_then(|mut file| file.write_all(content))
        .and_then(|()| {
            #[cfg(test)]
            tests::observe_disk_of(path);
            fs::rename(&temporary_path, path)
        });
    result.map_err(|error| {
        if let Err(cleanup_error) = fs::remove_file(&temporary_path) {
            log::debug!("cannot remove a temporary Local History file: {cleanup_error}");
        }
        anyhow!(error).context("writing Local History")
    })
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
