use crate::patch;
use anyhow::{Context as _, Result, anyhow, bail};
use collections::HashMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

const METADATA_FILE: &str = "shelf.json";
const LOCK_FILE: &str = ".lock";
const TEMPORARY_PREFIX: &str = ".tmp-";
const FORMAT_VERSION: u32 = 1;
const LOCK_TIMEOUT: Duration = Duration::from_secs(10);

/// Bytes in the content file of a shelf.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentRef {
    offset: u64,
    length: u64,
    sha256: String,
}

/// A file as Git stores it, which can differ from the bytes on disk because of line ending
/// conversion and filters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitVersion {
    pub mode: u32,
    pub object: String,
    pub content: ContentRef,
}

/// A file as it is on disk. The content of a link is its target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskVersion {
    pub is_link: bool,
    pub permissions: u32,
    pub content: ContentRef,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedVersion {
    /// `None` if the deletion of the file was staged.
    pub version: Option<GitVersion>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShelfSide {
    Base,
    Shelved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShelvedFile {
    /// Relative to the root of the repository, with forward slashes.
    pub path: String,
    pub base: Option<GitVersion>,
    pub base_disk: Option<DiskVersion>,
    pub shelved: Option<GitVersion>,
    pub shelved_disk: Option<DiskVersion>,
    /// What was staged, if that differed from the last commit.
    pub staged: Option<StagedVersion>,
}

impl ShelvedFile {
    pub fn kind(&self) -> ChangeKind {
        match (&self.base, &self.shelved) {
            (None, _) => ChangeKind::Added,
            (Some(_), None) => ChangeKind::Deleted,
            (Some(_), Some(_)) => ChangeKind::Modified,
        }
    }

    fn contents_mut(&mut self) -> impl Iterator<Item = &mut ContentRef> {
        let staged = self
            .staged
            .as_mut()
            .and_then(|staged| staged.version.as_mut());
        [self.base.as_mut(), self.shelved.as_mut(), staged]
            .into_iter()
            .flatten()
            .map(|version| &mut version.content)
            .chain(
                [self.base_disk.as_mut(), self.shelved_disk.as_mut()]
                    .into_iter()
                    .flatten()
                    .map(|version| &mut version.content),
            )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Metadata {
    version: u32,
    name: String,
    created_ms: i64,
    /// Part of the names of the files that belong to this metadata, which are never overwritten.
    generation: u64,
    patch_sha256: String,
    files: Vec<ShelvedFile>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shelf {
    pub id: String,
    pub name: String,
    pub created_ms: i64,
    pub files: Vec<ShelvedFile>,
    generation: u64,
    patch_sha256: String,
}

#[derive(Clone, Debug, Default)]
pub struct ShelfList {
    /// Newest first.
    pub shelves: Vec<Shelf>,
    /// Folders in the storage that are not a readable shelf. They are never deleted.
    pub unreadable: Vec<PathBuf>,
}

/// The shelves of one repository.
#[derive(Clone, Debug)]
pub struct ShelfStore {
    root: PathBuf,
}

/// Held while shelves are changed, also by another running instance.
pub(crate) struct StoreLock {
    _file: File,
}

fn content_file(generation: u64) -> String {
    format!("content-{generation}")
}

fn patch_file(generation: u64) -> String {
    format!("shelved-{generation}.patch")
}

fn is_valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

impl ShelfStore {
    /// Touches nothing on disk. Linked worktrees of a repository have the same common folder and
    /// thus the same shelves.
    pub fn new(shelf_directory: &Path, common_git_directory: &Path) -> Self {
        let common_git_directory = common_git_directory
            .canonicalize()
            .unwrap_or_else(|_| common_git_directory.to_path_buf());
        let digest = Sha256::digest(common_git_directory.as_os_str().as_encoded_bytes());
        Self {
            root: shelf_directory.join(hex::encode(&digest[..8])),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn directory(&self, id: &str) -> Result<PathBuf> {
        if !is_valid_id(id) {
            bail!("“{id}” is not a shelf");
        }
        Ok(self.root.join(id))
    }

    pub(crate) fn lock(&self) -> Result<StoreLock> {
        create_private_dir(&self.root)?;
        let file = private_file_options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(self.root.join(LOCK_FILE))
            .context("opening the lock of the shelf")?;
        let started = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if started.elapsed() < LOCK_TIMEOUT => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(TryLockError::WouldBlock) => {
                    bail!("Another shelf operation is still running")
                }
                Err(TryLockError::Error(error)) => {
                    return Err(error).context("locking the shelf");
                }
            }
        }
        self.remove_leftovers();
        Ok(StoreLock { _file: file })
    }

    /// Only called with the lock, when nothing can still be writing a temporary folder.
    fn remove_leftovers(&self) {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return;
        };
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(TEMPORARY_PREFIX)
                && let Err(error) = fs::remove_dir_all(entry.path())
            {
                log::warn!("cannot remove a temporary folder of the shelf: {error}");
            }
        }
    }

    pub fn list(&self) -> Result<ShelfList> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(ShelfList::default()),
            Err(error) => return Err(error).context("reading the shelf"),
        };
        let mut list = ShelfList::default();
        for entry in entries {
            let entry = entry.context("reading the shelf")?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || !entry.path().is_dir() {
                continue;
            }
            match self.load(&name) {
                Ok(shelf) => list.shelves.push(shelf),
                // It may have been deleted since the folder was listed.
                Err(_) if !entry.path().exists() => {}
                Err(error) => {
                    log::error!("cannot read the shelf {name}: {error:#}");
                    list.unreadable.push(entry.path());
                }
            }
        }
        list.shelves
            .sort_by(|left, right| (right.created_ms, &right.id).cmp(&(left.created_ms, &left.id)));
        Ok(list)
    }

    pub fn load(&self, id: &str) -> Result<Shelf> {
        let text = match fs::read(self.directory(id)?.join(METADATA_FILE)) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                bail!("The shelf no longer exists")
            }
            Err(error) => return Err(error).context("reading the shelf"),
        };
        let metadata: Metadata =
            serde_json::from_slice(&text).context("reading the description of the shelf")?;
        if metadata.version != FORMAT_VERSION {
            bail!("The shelf was written by a newer version of the application");
        }
        Ok(Shelf {
            id: id.to_string(),
            name: metadata.name,
            created_ms: metadata.created_ms,
            files: metadata.files,
            generation: metadata.generation,
            patch_sha256: metadata.patch_sha256,
        })
    }

    pub(crate) fn content(&self, shelf: &Shelf, content: &ContentRef) -> Result<Vec<u8>> {
        let mut file = File::open(
            self.directory(&shelf.id)?
                .join(content_file(shelf.generation)),
        )
        .context("reading a shelved file")?;
        read_content(&mut file, content)
    }

    /// The whole patch of a shelf, in the format of `git diff --binary`.
    pub(crate) fn patch(&self, shelf: &Shelf) -> Result<Vec<u8>> {
        let patch = fs::read(self.patch_path(shelf)?).context("reading a shelved patch")?;
        if hex::encode(Sha256::digest(&patch)) != shelf.patch_sha256 {
            bail!("The patch of the shelf “{}” is damaged", shelf.name);
        }
        Ok(patch)
    }

    fn patch_path(&self, shelf: &Shelf) -> Result<PathBuf> {
        Ok(self
            .directory(&shelf.id)?
            .join(patch_file(shelf.generation)))
    }

    /// Reads every byte of a shelf back from disk.
    pub(crate) fn verify(&self, shelf: &Shelf) -> Result<()> {
        let stored = self.load(&shelf.id)?;
        if stored != *shelf {
            bail!("The shelf was not stored correctly");
        }
        self.patch(&stored)?;
        let mut file = File::open(
            self.directory(&stored.id)?
                .join(content_file(stored.generation)),
        )
        .context("reading the shelved files")?;
        let mut files = stored.files;
        for content in files.iter_mut().flat_map(ShelvedFile::contents_mut) {
            read_content(&mut file, content)?;
        }
        Ok(())
    }

    pub fn rename(&self, id: &str, name: &str) -> Result<()> {
        let _lock = self.lock()?;
        let mut shelf = self.load(id)?;
        shelf.name = name.to_string();
        write_metadata(&self.directory(id)?, &shelf)
    }

    /// Deletes files from a shelf, or the whole shelf.
    pub fn delete(&self, id: &str, paths: Option<&[String]>) -> Result<()> {
        let lock = self.lock()?;
        match paths {
            None => self.delete_shelf(&lock, id),
            Some(paths) => self
                .remove_files(&lock, id, |file| paths.contains(&file.path))
                .map(|_| ()),
        }
    }

    /// The patch of some files of a shelf, or of all of them.
    pub fn export(&self, id: &str, paths: Option<&[String]>) -> Result<Vec<u8>> {
        let shelf = self.load(id)?;
        let patch = self.patch(&shelf)?;
        Ok(match paths {
            None => patch,
            Some(paths) => patch::sections_of(&patch, paths.iter().map(String::as_str)),
        })
    }

    /// The bytes that one side of a shelved change has on disk. `None` if the file does not exist
    /// on that side.
    pub fn file_content(&self, id: &str, path: &str, side: ShelfSide) -> Result<Option<Vec<u8>>> {
        let shelf = self.load(id)?;
        let file = shelf
            .files
            .iter()
            .find(|file| file.path == path)
            .context("The file is no longer on the shelf")?;
        let version = match side {
            ShelfSide::Base => &file.base_disk,
            ShelfSide::Shelved => &file.shelved_disk,
        };
        version
            .as_ref()
            .map(|version| self.content(&shelf, &version.content))
            .transpose()
    }

    pub(crate) fn delete_shelf(&self, _lock: &StoreLock, id: &str) -> Result<()> {
        let directory = self.directory(id)?;
        // A half deleted shelf must not be listed.
        let doomed = self
            .root
            .join(format!("{TEMPORARY_PREFIX}{}", Uuid::new_v4()));
        match fs::rename(&directory, &doomed) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).context("deleting the shelf"),
        }
        sync_directory(&self.root)?;
        fs::remove_dir_all(&doomed).context("deleting the shelf")
    }

    /// Removes files from a shelf, and the shelf when nothing is left in it. Returns whether the
    /// shelf still exists.
    pub(crate) fn remove_files(
        &self,
        lock: &StoreLock,
        id: &str,
        is_removed: impl Fn(&ShelvedFile) -> bool,
    ) -> Result<bool> {
        let shelf = self.load(id)?;
        let mut remaining = shelf.clone();
        remaining.files.retain(|file| !is_removed(file));
        if remaining.files.is_empty() {
            self.delete_shelf(lock, id)?;
            return Ok(false);
        }
        if remaining.files.len() == shelf.files.len() {
            return Ok(true);
        }

        let directory = self.directory(id)?;
        remaining.generation = shelf.generation + 1;
        let patch = patch::sections_of(
            &self.patch(&shelf)?,
            remaining.files.iter().map(|file| file.path.as_str()),
        );
        remaining.patch_sha256 = hex::encode(Sha256::digest(&patch));
        write_synced(&directory.join(patch_file(remaining.generation)), &patch)?;

        let mut source = File::open(directory.join(content_file(shelf.generation)))
            .context("reading the shelved files")?;
        let mut contents =
            ContentWriter::create(&directory.join(content_file(remaining.generation)))?;
        for content in remaining
            .files
            .iter_mut()
            .flat_map(ShelvedFile::contents_mut)
        {
            *content = contents.add(&read_content(&mut source, content)?)?;
        }
        contents.finish()?;
        write_metadata(&directory, &remaining)?;

        for obsolete in [content_file(shelf.generation), patch_file(shelf.generation)] {
            if let Err(error) = fs::remove_file(directory.join(obsolete)) {
                log::warn!("cannot remove an obsolete file of the shelf: {error}");
            }
        }
        Ok(true)
    }

    pub(crate) fn create(&self, _lock: &StoreLock) -> Result<ShelfWriter> {
        let directory = self
            .root
            .join(format!("{TEMPORARY_PREFIX}{}", Uuid::new_v4()));
        create_private_dir(&directory)?;
        let contents = ContentWriter::create(&directory.join(content_file(0)));
        let mut writer = ShelfWriter {
            store: self.clone(),
            directory,
            contents: None,
        };
        writer.contents = Some(contents?);
        Ok(writer)
    }
}

/// A shelf that is listed only once it is complete and on the disk.
pub(crate) struct ShelfWriter {
    store: ShelfStore,
    directory: PathBuf,
    contents: Option<ContentWriter>,
}

impl ShelfWriter {
    pub(crate) fn add(&mut self, content: &[u8]) -> Result<ContentRef> {
        self.contents
            .as_mut()
            .context("the shelf is already complete")?
            .add(content)
    }

    pub(crate) fn finish(
        mut self,
        name: &str,
        created_ms: i64,
        files: Vec<ShelvedFile>,
        patch: &[u8],
    ) -> Result<Shelf> {
        self.contents
            .take()
            .context("the shelf is already complete")?
            .finish()?;
        write_synced(&self.directory.join(patch_file(0)), patch)?;
        let id = format!("{created_ms}-{}", &Uuid::new_v4().simple().to_string()[..8]);
        let shelf = Shelf {
            id,
            name: name.to_string(),
            created_ms,
            files,
            generation: 0,
            patch_sha256: hex::encode(Sha256::digest(patch)),
        };
        write_metadata(&self.directory, &shelf)?;
        fs::rename(&self.directory, self.store.directory(&shelf.id)?)
            .context("storing the shelf")?;
        sync_directory(&self.store.root)?;
        Ok(shelf)
    }
}

impl Drop for ShelfWriter {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.directory)
            && error.kind() != ErrorKind::NotFound
        {
            log::warn!("cannot remove a temporary folder of the shelf: {error}");
        }
    }
}

struct ContentWriter {
    file: File,
    length: u64,
    contents: HashMap<String, ContentRef>,
}

impl ContentWriter {
    fn create(path: &Path) -> Result<Self> {
        let file = private_file_options()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
            .context("creating a file of the shelf")?;
        Ok(Self {
            file,
            length: 0,
            contents: HashMap::default(),
        })
    }

    fn add(&mut self, content: &[u8]) -> Result<ContentRef> {
        let sha256 = hex::encode(Sha256::digest(content));
        if let Some(existing) = self.contents.get(&sha256) {
            return Ok(existing.clone());
        }
        self.file
            .write_all(content)
            .context("writing the shelved files")?;
        let reference = ContentRef {
            offset: self.length,
            length: content.len() as u64,
            sha256: sha256.clone(),
        };
        self.length += reference.length;
        self.contents.insert(sha256, reference.clone());
        Ok(reference)
    }

    fn finish(self) -> Result<()> {
        self.file.sync_all().context("writing the shelved files")
    }
}

fn read_content(file: &mut File, content: &ContentRef) -> Result<Vec<u8>> {
    let length = usize::try_from(content.length).context("the shelved file is too large")?;
    let available = file.metadata().context("reading a shelved file")?.len();
    if content
        .offset
        .checked_add(content.length)
        .is_none_or(|end| end > available)
    {
        bail!("The shelf is damaged");
    }
    file.seek(SeekFrom::Start(content.offset))
        .context("reading a shelved file")?;
    let mut bytes = vec![0; length];
    file.read_exact(&mut bytes)
        .context("reading a shelved file")?;
    if hex::encode(Sha256::digest(&bytes)) != content.sha256 {
        bail!("The shelf is damaged");
    }
    Ok(bytes)
}

fn write_metadata(directory: &Path, shelf: &Shelf) -> Result<()> {
    let metadata = Metadata {
        version: FORMAT_VERSION,
        name: shelf.name.clone(),
        created_ms: shelf.created_ms,
        generation: shelf.generation,
        patch_sha256: shelf.patch_sha256.clone(),
        files: shelf.files.clone(),
    };
    let temporary_path = directory.join(format!("{TEMPORARY_PREFIX}{METADATA_FILE}"));
    write_synced(&temporary_path, &serde_json::to_vec_pretty(&metadata)?)?;
    fs::rename(&temporary_path, directory.join(METADATA_FILE))
        .map_err(|error| anyhow!(error).context("writing the description of the shelf"))?;
    sync_directory(directory)
}

fn write_synced(path: &Path, content: &[u8]) -> Result<()> {
    private_file_options()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .and_then(|mut file| {
            file.write_all(content)?;
            file.sync_all()
        })
        .context("writing the shelf")
}

pub(crate) fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)
        .and_then(|directory| directory.sync_all())
        .with_context(|| format!("writing the folder {}", path.display()))?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(crate) fn private_file_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options
}

pub(crate) fn create_private_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .with_context(|| format!("creating the folder {}", path.display()))
}
