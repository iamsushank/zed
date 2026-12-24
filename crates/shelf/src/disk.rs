//! Reading and replacing files of the working copy without following links.

use anyhow::{Context as _, Result, anyhow, bail};
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{ErrorKind, Write as _},
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct DiskFile {
    pub is_link: bool,
    pub permissions: u32,
    /// The target of a link.
    pub bytes: Vec<u8>,
}

impl DiskFile {
    pub fn is_executable(&self) -> bool {
        !self.is_link && self.permissions & 0o100 != 0
    }

    /// Whether both are the same for Git and for the user, who may have different permissions for
    /// reading.
    pub fn is_same(&self, other: &Self) -> bool {
        self.is_link == other.is_link
            && self.bytes == other.bytes
            && self.is_executable() == other.is_executable()
    }

    pub fn is_text(&self) -> bool {
        !self.is_link && !self.bytes.iter().take(8000).any(|byte| *byte == 0)
    }

    pub fn with_executable(mut self, is_executable: bool) -> Self {
        if is_executable {
            self.permissions |= (self.permissions & 0o444) >> 2;
        } else {
            self.permissions &= !0o111;
        }
        self
    }
}

pub(crate) fn is_same(left: Option<&DiskFile>, right: Option<&DiskFile>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left.is_same(right),
        (None, None) => true,
        _ => false,
    }
}

fn metadata_of(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(None)
        }
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// Fails if a parent of the file is something else than a folder, so that nothing outside of the
/// repository is ever read or written.
fn check_parents(root: &Path, path: &str) -> Result<()> {
    let mut directory = root.to_path_buf();
    let Some((parents, _)) = path.rsplit_once('/') else {
        return Ok(());
    };
    for component in parents.split('/') {
        directory.push(component);
        match metadata_of(&directory)? {
            None => return Ok(()),
            Some(metadata) if metadata.is_dir() => {}
            Some(metadata) if metadata.is_symlink() => {
                bail!("“{path}” is in a folder that is a symbolic link")
            }
            Some(_) => bail!("“{path}” is in a folder that was replaced by a file"),
        }
    }
    Ok(())
}

pub(crate) fn read(root: &Path, path: &str) -> Result<Option<DiskFile>> {
    check_parents(root, path)?;
    let absolute_path = root.join(path);
    let Some(metadata) = metadata_of(&absolute_path)? else {
        return Ok(None);
    };
    if metadata.is_symlink() {
        let target = fs::read_link(&absolute_path)
            .with_context(|| format!("reading {}", absolute_path.display()))?;
        return Ok(Some(DiskFile {
            is_link: true,
            permissions: 0o777,
            bytes: link_bytes(&target)?,
        }));
    }
    if metadata.is_dir() {
        bail!("“{path}” is a folder with a repository of its own, or replaced a file");
    }
    if !metadata.is_file() {
        bail!("“{path}” is not a regular file");
    }
    let bytes =
        fs::read(&absolute_path).with_context(|| format!("reading {}", absolute_path.display()))?;
    Ok(Some(DiskFile {
        is_link: false,
        permissions: permissions_of(&metadata),
        bytes,
    }))
}

/// Whether both names lead to the same file.
pub(crate) fn is_same_file(left: &Path, right: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        match (fs::symlink_metadata(left), fs::symlink_metadata(right)) {
            (Ok(left), Ok(right)) => (left.dev(), left.ino()) == (right.dev(), right.ino()),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        match (left.canonicalize(), right.canonicalize()) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        }
    }
}

/// Whether the file has exactly this name, on a disk that ignores case.
pub(crate) fn is_spelled(root: &Path, path: &str) -> Result<bool> {
    let mut directory = root.to_path_buf();
    for component in path.split('/') {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", directory.display()));
            }
        };
        let mut is_found = false;
        for entry in entries {
            if entry?.file_name() == component {
                is_found = true;
                break;
            }
        }
        if !is_found {
            return Ok(false);
        }
        directory.push(component);
    }
    Ok(true)
}

/// Writes a file that is later moved to its place.
pub(crate) fn write_new(path: &Path, file: &DiskFile, is_synced: bool) -> Result<()> {
    let write = || -> Result<()> {
        if file.is_link {
            return create_link(&file.bytes, path);
        }
        let mut created = OpenOptions::new().write(true).create_new(true).open(path)?;
        created.write_all(&file.bytes)?;
        set_permissions(&created, file.permissions)?;
        if is_synced {
            created.sync_all()?;
        }
        Ok(())
    };
    write().with_context(|| format!("writing {}", path.display()))
}

/// Moves a written file over the one in the working copy.
pub(crate) fn move_into_place(root: &Path, written: &Path, path: &str) -> Result<()> {
    check_parents(root, path)?;
    let target = root.join(path);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    match fs::rename(written, &target) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::CrossesDevices => {
            let file = read_written(written)?;
            let sibling = sibling_of(&target);
            write_new(&sibling, &file, true)
                .and_then(|()| {
                    fs::rename(&sibling, &target)
                        .with_context(|| format!("replacing {}", target.display()))
                })
                .inspect_err(|_| {
                    if let Err(error) = fs::remove_file(&sibling)
                        && error.kind() != ErrorKind::NotFound
                    {
                        log::warn!("cannot remove {}: {error}", sibling.display());
                    }
                })
        }
        Err(error) => Err(error).with_context(|| format!("replacing {}", target.display())),
    }
}

fn read_written(path: &Path) -> Result<DiskFile> {
    let parent = path.parent().context("the file has no folder")?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("the file has no name")?;
    read(parent, name)?.ok_or_else(|| anyhow!("{} is gone", path.display()))
}

fn sibling_of(target: &Path) -> PathBuf {
    target.with_file_name(format!(".shelf-{}", Uuid::new_v4().simple()))
}

pub(crate) fn remove(root: &Path, path: &str) -> Result<()> {
    check_parents(root, path)?;
    let absolute_path = root.join(path);
    fs::remove_file(&absolute_path).with_context(|| format!("deleting {}", absolute_path.display()))
}

/// Removes the empty folders of `path` that are spelled differently in `renamed_to`, which would
/// otherwise keep their old names.
pub(crate) fn remove_respelled_parents(root: &Path, path: &str, renamed_to: &str) {
    let old: Vec<_> = path.split('/').collect();
    let new: Vec<_> = renamed_to.split('/').collect();
    let Some(first) = old
        .iter()
        .zip(&new)
        .position(|(old, new)| old != new)
        .filter(|first| *first + 1 < old.len())
    else {
        return;
    };
    for length in (first + 1..old.len()).rev() {
        if fs::remove_dir(root.join(old[..length].join("/"))).is_err() {
            return;
        }
    }
}

#[cfg(unix)]
fn permissions_of(metadata: &Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    metadata.permissions().mode() & 0o777
}

#[cfg(not(unix))]
fn permissions_of(_: &Metadata) -> u32 {
    0o644
}

#[cfg(unix)]
fn set_permissions(file: &File, permissions: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    file.set_permissions(fs::Permissions::from_mode(permissions))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_permissions(_: &File, _: u32) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn link_bytes(target: &Path) -> Result<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt as _;
    Ok(target.as_os_str().as_bytes().to_vec())
}

#[cfg(not(unix))]
fn link_bytes(_: &Path) -> Result<Vec<u8>> {
    bail!("Symbolic links cannot be shelved on this system")
}

#[cfg(unix)]
fn create_link(target: &[u8], path: &Path) -> Result<()> {
    use std::os::unix::ffi::OsStrExt as _;
    std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(target), path)?;
    Ok(())
}

#[cfg(not(unix))]
fn create_link(_: &[u8], _: &Path) -> Result<()> {
    bail!("Symbolic links cannot be unshelved on this system")
}
