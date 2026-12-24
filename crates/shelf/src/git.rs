use anyhow::{Context as _, Result, anyhow, bail};
use collections::{BTreeMap, BTreeSet, HashMap};
use futures::AsyncWriteExt as _;
use std::{
    path::{Path, PathBuf},
    process::Output,
    sync::Arc,
};
use util::command::{Stdio, new_command};

/// These would make Git work on something else than the repository, its index and its files.
const REMOVED_VARIABLES: &[&str] = &[
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_ATTR_SOURCE",
    "GIT_COMMON_DIR",
    "GIT_CONFIG",
    "GIT_DIFF_OPTS",
    "GIT_DIR",
    "GIT_EXTERNAL_DIFF",
    "GIT_GLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
    "GIT_INDEX_FILE",
    "GIT_LITERAL_PATHSPECS",
    "GIT_NAMESPACE",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_OBJECT_DIRECTORY",
    "GIT_PREFIX",
    "GIT_WORK_TREE",
];

const OVERRIDDEN_CONFIG: &[&str] = &[
    "core.fsmonitor=false",
    "core.hooksPath=/dev/null",
    "core.quotePath=true",
    "core.safecrlf=false",
];

pub(crate) const SUBMODULE_MODE: u32 = 0o160000;
pub(crate) const LINK_MODE: u32 = 0o120000;

/// Runs Git in the working copy of one repository.
#[derive(Clone, Debug)]
pub struct Git {
    binary: PathBuf,
    work_directory: PathBuf,
    environment: Arc<HashMap<String, String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TreeEntry {
    pub mode: u32,
    pub object: String,
}

/// The files of the last commit and of an index.
#[derive(Debug, Default)]
pub(crate) struct Listing {
    pub head: BTreeMap<String, TreeEntry>,
    pub index: BTreeMap<String, TreeEntry>,
    pub unmerged: BTreeSet<String>,
    /// Files that Git was told not to compare with the ones on disk.
    pub hidden: BTreeSet<String>,
}

impl Git {
    pub fn new(
        binary: PathBuf,
        work_directory: PathBuf,
        environment: Arc<HashMap<String, String>>,
    ) -> Self {
        Self {
            binary,
            work_directory,
            environment,
        }
    }

    pub fn work_directory(&self) -> &Path {
        &self.work_directory
    }

    pub(crate) async fn output(
        &self,
        index: Option<&Path>,
        arguments: &[&str],
        input: &[u8],
        variables: &[(&str, &str)],
    ) -> Result<Output> {
        let mut command = new_command(&self.binary);
        command.current_dir(&self.work_directory);
        command.envs(self.environment.iter());
        for variable in REMOVED_VARIABLES {
            command.env_remove(variable);
        }
        for (name, value) in variables {
            command.env(name, value);
        }
        command.args(["--no-optional-locks", "--no-pager"]);
        for config in OVERRIDDEN_CONFIG {
            command.args(["-c", config]);
        }
        if let Some(index) = index {
            command.env("GIT_INDEX_FILE", index);
            command.args([
                "-c",
                "core.splitIndex=false",
                "-c",
                "core.sparseCheckout=false",
            ]);
        }
        command.args(arguments);
        command.stdin(Stdio::piped());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());

        let mut child = command.spawn().context("starting git")?;
        let mut stdin = child.stdin.take().context("git takes no input")?;
        let write = async move {
            let result = stdin.write_all(input).await;
            let closed = stdin.close().await;
            result.and(closed)
        };
        let (written, output) = futures::join!(write, child.output());
        let output = output.context("running git")?;
        if output.status.success() {
            written.context("sending input to git")?;
        }
        Ok(output)
    }

    pub(crate) async fn run(
        &self,
        index: Option<&Path>,
        arguments: &[&str],
        input: &[u8],
    ) -> Result<Vec<u8>> {
        self.run_with(index, arguments, input, &[]).await
    }

    pub(crate) async fn run_with(
        &self,
        index: Option<&Path>,
        arguments: &[&str],
        input: &[u8],
        variables: &[(&str, &str)],
    ) -> Result<Vec<u8>> {
        let output = self.output(index, arguments, input, variables).await?;
        if !output.status.success() {
            let message = String::from_utf8_lossy(&output.stderr);
            bail!(
                "git {} failed: {}",
                arguments.first().copied().unwrap_or_default(),
                message.trim()
            );
        }
        Ok(output.stdout)
    }

    pub(crate) async fn line(&self, index: Option<&Path>, arguments: &[&str]) -> Result<String> {
        let output = self.run(index, arguments, b"").await?;
        let text = String::from_utf8(output).context("git printed something unexpected")?;
        Ok(text.trim_end_matches(['\n', '\r']).to_string())
    }

    pub(crate) async fn git_directory(&self) -> Result<PathBuf> {
        Ok(self
            .line(None, &["rev-parse", "--absolute-git-dir"])
            .await?
            .into())
    }

    /// The tree of the last commit, or `None` if there is no commit yet.
    pub(crate) async fn head_tree(&self) -> Result<Option<String>> {
        let output = self
            .output(
                None,
                &["rev-parse", "--verify", "--quiet", "HEAD^{tree}"],
                b"",
                &[],
            )
            .await?;
        if output.status.success() {
            return Ok(Some(String::from_utf8(output.stdout)?.trim().to_string()));
        }
        // Only a branch without commits may be treated as empty, not a damaged repository.
        self.line(None, &["symbolic-ref", "HEAD"]).await?;
        let branch = self
            .output(
                None,
                &["rev-parse", "--verify", "--quiet", "HEAD"],
                b"",
                &[],
            )
            .await?;
        if branch.status.success() {
            bail!("The last commit cannot be read");
        }
        Ok(None)
    }

    pub(crate) async fn read_tree(&self, index: &Path, tree: Option<&str>) -> Result<()> {
        self.run(Some(index), &["read-tree", tree.unwrap_or("--empty")], b"")
            .await?;
        Ok(())
    }

    pub(crate) async fn write_tree(&self, index: &Path) -> Result<String> {
        self.line(Some(index), &["write-tree"]).await
    }

    pub(crate) async fn listing(&self, head_tree: Option<&str>) -> Result<Listing> {
        let mut listing = Listing::default();
        if let Some(tree) = head_tree {
            listing.head = self.tree_entries(tree).await?;
        }
        let output = self
            .run(None, &["ls-files", "-v", "--stage", "-z"], b"")
            .await?;
        for record in records(&output) {
            let Some((fields, path)) = split_record(record)? else {
                continue;
            };
            let [tag, mode, object, stage] = fields.as_slice() else {
                bail!("git printed an unexpected list of files");
            };
            if *stage != "0" {
                listing.unmerged.insert(path.to_string());
                continue;
            }
            if *tag != "H" {
                listing.hidden.insert(path.to_string());
            }
            listing
                .index
                .insert(path.to_string(), tree_entry(mode, object)?);
        }
        Ok(listing)
    }

    pub(crate) async fn tree_entries(&self, tree: &str) -> Result<BTreeMap<String, TreeEntry>> {
        let output = self
            .run(None, &["ls-tree", "-r", "-z", "--full-tree", tree], b"")
            .await?;
        let mut entries = BTreeMap::default();
        for record in records(&output) {
            let Some((fields, path)) = split_record(record)? else {
                continue;
            };
            let [mode, _, object] = fields.as_slice() else {
                bail!("git printed an unexpected list of files");
            };
            entries.insert(path.to_string(), tree_entry(mode, object)?);
        }
        Ok(entries)
    }

    /// The names of files whose addition was only announced, with an empty content.
    pub(crate) async fn intended_additions(
        &self,
        head_tree: &str,
        candidates: BTreeSet<String>,
    ) -> Result<BTreeSet<String>> {
        if candidates.is_empty() {
            return Ok(candidates);
        }
        let output = self
            .run(
                None,
                &[
                    "diff-index",
                    "--cached",
                    "--ita-invisible-in-index",
                    "--no-renames",
                    "--name-only",
                    "-z",
                    head_tree,
                ],
                b"",
            )
            .await?;
        let staged: BTreeSet<_> = records(&output).collect();
        Ok(candidates
            .into_iter()
            .filter(|path| !staged.contains(path.as_bytes()))
            .collect())
    }

    /// Replaces entries of an index without looking at the files.
    pub(crate) async fn update_index(&self, index: Option<&Path>, lines: &[u8]) -> Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        self.run(index, &["update-index", "-z", "--index-info"], lines)
            .await?;
        Ok(())
    }

    pub(crate) async fn blobs(
        &self,
        objects: &BTreeSet<String>,
    ) -> Result<HashMap<String, Vec<u8>>> {
        let mut blobs = HashMap::default();
        if objects.is_empty() {
            return Ok(blobs);
        }
        let output = self
            .run(None, &["cat-file", "--batch"], &lines_of(objects))
            .await?;
        let mut rest = output.as_slice();
        for object in objects {
            let end = rest
                .iter()
                .position(|byte| *byte == b'\n')
                .context("git printed an unexpected object")?;
            let header = std::str::from_utf8(&rest[..end])?;
            let mut fields = header.split(' ');
            if fields.next() != Some(object.as_str()) || fields.next() != Some("blob") {
                bail!("git cannot read an object: {header}");
            }
            let length: usize = fields.next().context("the object has no size")?.parse()?;
            let start = end + 1;
            let content = rest
                .get(start..start + length)
                .context("git printed an incomplete object")?;
            blobs.insert(object.clone(), content.to_vec());
            rest = rest
                .get(start + length + 1..)
                .context("git printed an incomplete object")?;
        }
        Ok(blobs)
    }

    /// The full names of the objects that are blobs of this repository.
    pub(crate) async fn resolve_blobs(
        &self,
        objects: &BTreeSet<String>,
    ) -> Result<HashMap<String, String>> {
        let mut resolved = HashMap::default();
        if objects.is_empty() {
            return Ok(resolved);
        }
        let output = self
            .run(None, &["cat-file", "--batch-check"], &lines_of(objects))
            .await?;
        let output = String::from_utf8_lossy(&output);
        let mut lines = output.lines();
        for object in objects {
            let line = lines.next().unwrap_or_default();
            // An ambiguous name is followed by hints on the error output only.
            if let Some((name, rest)) = line.split_once(' ')
                && rest.starts_with("blob ")
                && name.starts_with(object.as_str())
            {
                resolved.insert(object.clone(), name.to_string());
            }
        }
        Ok(resolved)
    }

    pub(crate) async fn write_blob(&self, object: &str, content: &[u8]) -> Result<()> {
        let output = self
            .run(
                None,
                &["hash-object", "-w", "--no-filters", "--stdin"],
                content,
            )
            .await?;
        if String::from_utf8_lossy(&output).trim() != object {
            bail!("git stored a shelved file under an unexpected name");
        }
        Ok(())
    }

    /// Whether `--attr-source` exists.
    pub(crate) async fn has_attribute_source(&self) -> Result<bool> {
        let version = self.line(None, &["version"]).await?;
        let mut numbers = version
            .trim_start_matches("git version ")
            .split('.')
            .map(|number| number.parse::<u32>().unwrap_or(0));
        let version = (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0));
        Ok(version >= (2, 42))
    }
}

pub(crate) fn records(output: &[u8]) -> impl Iterator<Item = &[u8]> {
    output
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
}

/// `None` for a path that is not UTF-8, which can never be selected.
fn split_record(record: &[u8]) -> Result<Option<(Vec<&str>, &str)>> {
    let tab = record
        .iter()
        .position(|byte| *byte == b'\t')
        .ok_or_else(|| anyhow!("git printed an unexpected list of files"))?;
    let fields = std::str::from_utf8(&record[..tab])?;
    Ok(std::str::from_utf8(&record[tab + 1..])
        .ok()
        .map(|path| (fields.split_ascii_whitespace().collect(), path)))
}

fn tree_entry(mode: &str, object: &str) -> Result<TreeEntry> {
    Ok(TreeEntry {
        mode: u32::from_str_radix(mode, 8)?,
        object: object.to_string(),
    })
}

fn lines_of(objects: &BTreeSet<String>) -> Vec<u8> {
    let mut lines = Vec::new();
    for object in objects {
        lines.extend(object.as_bytes());
        lines.push(b'\n');
    }
    lines
}

/// Input for [`Git::update_index`].
#[derive(Default)]
pub(crate) struct IndexLines {
    pub bytes: Vec<u8>,
}

impl IndexLines {
    pub fn set(&mut self, path: &str, entry: Option<&TreeEntry>, no_object: &str) {
        match entry {
            Some(entry) => self.push(entry.mode, &entry.object, 0, path),
            None => self.push(0, no_object, 0, path),
        }
    }

    pub fn conflict(&mut self, path: &str, stages: &[Option<TreeEntry>; 3], no_object: &str) {
        self.push(0, no_object, 0, path);
        for (stage, entry) in (1..).zip(stages) {
            if let Some(entry) = entry {
                self.push(entry.mode, &entry.object, stage, path);
            }
        }
    }

    fn push(&mut self, mode: u32, object: &str, stage: u8, path: &str) {
        self.bytes
            .extend(format!("{mode:o} {object} {stage}\t{path}\0").bytes());
    }
}
