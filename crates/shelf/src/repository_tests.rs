use super::*;
use crate::store::{ChangeKind, ShelfSide};
use collections::HashMap;
use std::{os::unix::fs::PermissionsExt as _, sync::Mutex};
use tempfile::TempDir;

/// A real repository, whose shelves are in another folder.
struct Fixture {
    directory: TempDir,
}

/// Everything about a file that must survive.
#[derive(Clone, PartialEq, Eq)]
struct FileState {
    is_link: bool,
    permissions: u32,
    bytes: Vec<u8>,
}

impl std::fmt::Debug for FileState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{}{:o} {:?}",
            if self.is_link { "link " } else { "" },
            self.permissions,
            String::from_utf8_lossy(&self.bytes[..self.bytes.len().min(200)])
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RepositoryState {
    files: BTreeMap<String, FileState>,
    status: String,
    index: String,
}

impl Fixture {
    fn new() -> Self {
        let fixture = Self {
            directory: tempfile::tempdir().unwrap(),
        };
        fs::create_dir(fixture.root()).unwrap();
        fixture.git(&["init", "-q", "-b", "main"]);
        for (key, value) in [
            ("user.name", "Test"),
            ("user.email", "test@example.com"),
            ("commit.gpgSign", "false"),
            ("core.autocrlf", "false"),
        ] {
            fixture.git(&["config", key, value]);
        }
        fixture
    }

    fn root(&self) -> PathBuf {
        self.directory.path().canonicalize().unwrap().join("repo")
    }

    fn git_in(&self, directory: &Path, arguments: &[&str]) -> String {
        let output = smol::block_on(
            util::command::new_command("git")
                .current_dir(directory)
                .args(arguments)
                .output(),
        )
        .unwrap();
        assert!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn git(&self, arguments: &[&str]) -> String {
        self.git_in(&self.root(), arguments)
    }

    fn write(&self, path: &str, bytes: impl AsRef<[u8]>) {
        let path = self.root().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn read(&self, path: &str) -> String {
        String::from_utf8(fs::read(self.root().join(path)).unwrap()).unwrap()
    }

    fn remove(&self, path: &str) {
        fs::remove_file(self.root().join(path)).unwrap();
    }

    fn set_permissions(&self, path: &str, permissions: u32) {
        fs::set_permissions(
            self.root().join(path),
            fs::Permissions::from_mode(permissions),
        )
        .unwrap();
    }

    fn commit(&self) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", "commit"]);
    }

    fn repository(&self) -> ShelfRepository {
        self.repository_with(HashMap::default())
    }

    fn repository_with(&self, environment: HashMap<String, String>) -> ShelfRepository {
        ShelfRepository::new(
            Git::new("git".into(), self.root(), Arc::new(environment)),
            ShelfStore::new(
                &self.directory.path().join("shelf"),
                &self.root().join(".git"),
            ),
        )
    }

    fn shelve(&self, paths: &[&str]) -> Result<ShelveOutcome> {
        smol::block_on(self.repository().shelve("Name", &strings(paths)))
    }

    fn unshelve(&self, shelf: &Shelf) -> Result<UnshelveOutcome> {
        smol::block_on(self.repository().unshelve(&shelf.id, None, false))
    }

    fn shelves(&self) -> Vec<Shelf> {
        let list = self.repository().store.list().unwrap();
        assert_eq!(list.unreadable, Vec::<PathBuf>::new());
        list.shelves
    }

    fn status(&self) -> String {
        self.git(&["status", "--porcelain=v1", "-uall", "--no-renames"])
    }

    fn state(&self) -> RepositoryState {
        let mut files = BTreeMap::default();
        collect_files(&self.root(), &self.root(), &mut files);
        RepositoryState {
            files,
            status: self.status(),
            index: self.git(&["ls-files", "--stage"]),
        }
    }

    /// Shelves the paths, checks that the working copy is as it was committed, unshelves them and
    /// checks that everything is as it was before.
    fn round_trip(&self, paths: &[&str]) -> Shelf {
        let changed = self.state();
        let outcome = self.shelve(paths).unwrap();
        assert_eq!(outcome.not_reverted, vec![]);
        assert_eq!(self.status(), "", "after shelving");
        self.git(&["diff", "--exit-code", "HEAD"]);
        self.assert_no_leftovers();

        // What a checkout of the last commit gives.
        let checkout = self.directory.path().join("checkout");
        self.git(&[
            "clone",
            "-q",
            "--no-local",
            self.root().to_str().unwrap(),
            checkout.to_str().unwrap(),
        ]);
        for key in [
            "core.autocrlf",
            "core.eol",
            "core.fileMode",
            "filter.upper.clean",
            "filter.upper.smudge",
        ] {
            let value = smol::block_on(
                util::command::new_command("git")
                    .current_dir(self.root())
                    .args(["config", "--local", key])
                    .output(),
            )
            .unwrap();
            let value = String::from_utf8(value.stdout).unwrap();
            if !value.trim().is_empty() {
                self.git_in(&checkout, &["config", key, value.trim()]);
            }
        }
        for file in self.git(&["ls-files", "-z"]).split_terminator('\0') {
            fs::remove_file(checkout.join(file)).unwrap();
        }
        self.git_in(&checkout, &["checkout", "-q", "-f", "HEAD", "--", "."]);
        let mut expected = BTreeMap::default();
        collect_files(&checkout, &checkout, &mut expected);
        let bytes = |files: BTreeMap<String, FileState>| -> BTreeMap<_, _> {
            files
                .into_iter()
                .map(|(path, file)| (path, (file.is_link, file.permissions & 0o100, file.bytes)))
                .collect()
        };
        assert_eq!(bytes(self.state().files), bytes(expected));
        fs::remove_dir_all(&checkout).unwrap();

        let unshelved = self.unshelve(&outcome.shelf).unwrap();
        assert_eq!(unshelved.conflicted, Vec::<String>::new());
        assert_eq!(unshelved.failed, vec![]);
        assert_eq!(unshelved.without_staged, Vec::<String>::new());
        assert_eq!(self.state(), changed, "after unshelving");
        self.assert_no_leftovers();
        outcome.shelf
    }

    fn assert_no_leftovers(&self) {
        for directory in [
            self.root().join(".git"),
            self.repository().store.root().into(),
        ] {
            for entry in fs::read_dir(directory).unwrap() {
                let name = entry.unwrap().file_name().into_string().unwrap();
                assert!(
                    !name.starts_with("shelf-") && !name.starts_with(".tmp-"),
                    "{name} was left behind"
                );
            }
        }
    }
}

fn strings(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|path| path.to_string()).collect()
}

fn collect_files(root: &Path, directory: &Path, files: &mut BTreeMap<String, FileState>) {
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().unwrap() == ".git" {
            continue;
        }
        let metadata = fs::symlink_metadata(&path).unwrap();
        if metadata.is_dir() {
            collect_files(root, &path, files);
            continue;
        }
        let bytes = if metadata.is_symlink() {
            use std::os::unix::ffi::OsStrExt as _;
            fs::read_link(&path)
                .unwrap()
                .as_os_str()
                .as_bytes()
                .to_vec()
        } else {
            fs::read(&path).unwrap()
        };
        files.insert(
            path.strip_prefix(root).unwrap().to_str().unwrap().into(),
            FileState {
                is_link: metadata.is_symlink(),
                permissions: metadata.permissions().mode() & 0o777,
                bytes,
            },
        );
    }
}

fn ignores_case(fixture: &Fixture) -> bool {
    fixture.root().join(".GIT").exists()
}

#[test]
fn a_modified_file_is_reverted_and_restored() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\ntwo\n");
    fixture.write("b.txt", "same\n");
    fixture.commit();
    fixture.write("a.txt", "one\nchanged\n");
    let shelf = fixture.round_trip(&["a.txt", "b.txt"]);
    assert_eq!(shelf.files.len(), 1, "unchanged files are not shelved");
    assert_eq!(shelf.files[0].kind(), ChangeKind::Modified);
}

#[test]
fn added_untracked_and_deleted_files() {
    let fixture = Fixture::new();
    fixture.write("deleted.txt", "gone\n");
    fixture.write("staged deletion.txt", "gone too\n");
    fixture.write("untracked by hand.txt", "kept on disk\n");
    fixture.commit();
    fixture.remove("deleted.txt");
    fixture.git(&["rm", "-q", "staged deletion.txt"]);
    fixture.git(&["rm", "-q", "--cached", "untracked by hand.txt"]);
    fixture.write("untracked.txt", "new\n");
    fixture.write("folder/added.txt", "added\n");
    fixture.write("added and deleted.txt", "only staged\n");
    fixture.git(&["add", "folder/added.txt", "added and deleted.txt"]);
    fixture.remove("added and deleted.txt");
    let shelf = fixture.round_trip(&[
        "deleted.txt",
        "staged deletion.txt",
        "untracked by hand.txt",
        "untracked.txt",
        "folder/added.txt",
        "added and deleted.txt",
    ]);
    let kinds: Vec<_> = shelf
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.kind()))
        .collect();
    assert_eq!(
        kinds,
        [
            ("added and deleted.txt", ChangeKind::Added),
            ("deleted.txt", ChangeKind::Deleted),
            ("folder/added.txt", ChangeKind::Added),
            ("staged deletion.txt", ChangeKind::Deleted),
            ("untracked by hand.txt", ChangeKind::Modified),
            ("untracked.txt", ChangeKind::Added),
        ]
    );
}

#[test]
fn renames_are_a_deletion_and_an_addition() {
    let fixture = Fixture::new();
    fixture.write("old/name.txt", "one\ntwo\nthree\n");
    fixture.commit();
    fixture.git(&["mv", "old/name.txt", "new.txt"]);
    fixture.write("new.txt", "one\ntwo\nthree\nfour\n");
    fixture.round_trip(&["old/name.txt", "new.txt"]);
}

#[test]
fn renames_of_only_the_case() {
    let fixture = Fixture::new();
    fixture.write("Folder/Name.txt", "one\n");
    fixture.write("Other.txt", "two\n");
    fixture.write("plain.txt", "three\n");
    fixture.commit();
    fixture.git(&["mv", "Folder/Name.txt", "Folder/name.txt"]);
    fixture.git(&["mv", "Other.txt", "other.txt"]);
    fixture.write("other.txt", "two\nand more\n");
    if ignores_case(&fixture) {
        // One of the names is enough, as both are the same file.
        fixture.round_trip(&["Folder/Name.txt", "other.txt"]);
        let changed = fixture.state();
        let shelf = fixture.shelve(&["Other.txt"]).unwrap().shelf;
        assert!(fixture.state().files.contains_key("Other.txt"));
        let outcome = smol::block_on(fixture.repository().unshelve(
            &shelf.id,
            Some(&strings(&["Other.txt"])),
            false,
        ))
        .unwrap();
        assert_eq!(outcome.applied, ["Other.txt", "other.txt"]);
        assert_eq!(fixture.state(), changed);
    } else {
        fixture.round_trip(&[
            "Folder/Name.txt",
            "Folder/name.txt",
            "Other.txt",
            "other.txt",
        ]);
    }
}

#[test]
fn a_renamed_folder_keeps_its_case() {
    let fixture = Fixture::new();
    fixture.write("Folder/deep/a.txt", "one\n");
    fixture.write("Folder/b.txt", "two\n");
    fixture.commit();
    fixture.git(&["mv", "Folder", "temporary"]);
    fixture.git(&["mv", "temporary", "folder"]);
    fixture.round_trip(&[
        "Folder/deep/a.txt",
        "folder/deep/a.txt",
        "Folder/b.txt",
        "folder/b.txt",
    ]);
}

#[test]
fn a_changed_file_is_not_replaced_by_a_rename_of_the_case() {
    let fixture = Fixture::new();
    if !ignores_case(&fixture) {
        return;
    }
    fixture.write("Name.txt", "one\n");
    fixture.commit();
    fixture.git(&["mv", "Name.txt", "name.txt"]);
    let shelf = fixture.shelve(&["Name.txt"]).unwrap().shelf;
    fixture.write("Name.txt", "changed\n");
    let before = fixture.state();
    let error = fixture.unshelve(&shelf).unwrap_err().to_string();
    assert!(error.contains("differs only in case"), "{error}");
    assert_eq!(fixture.state(), before);

    fixture.git(&["checkout", "-q", "."]);
    fixture.git(&["rm", "-q", "Name.txt"]);
    fixture.git(&["commit", "-q", "-m", "removed"]);
    fixture.write("NAME.txt", "another file\n");
    let error = fixture.unshelve(&shelf).unwrap_err().to_string();
    assert!(error.contains("are the same file on this disk"), "{error}");
    assert_eq!(fixture.read("NAME.txt"), "another file\n");
}

#[test]
fn the_executable_bit_and_permissions() {
    let fixture = Fixture::new();
    fixture.write("script.sh", "#!/bin/sh\n");
    fixture.write("was executable.sh", "#!/bin/sh\n");
    fixture.set_permissions("was executable.sh", 0o755);
    fixture.write("private.txt", "secret\n");
    fixture.commit();
    fixture.set_permissions("script.sh", 0o755);
    fixture.set_permissions("was executable.sh", 0o644);
    fixture.write("private.txt", "changed secret\n");
    fixture.set_permissions("private.txt", 0o600);
    fixture.write("new.sh", "#!/bin/sh\n");
    fixture.set_permissions("new.sh", 0o700);
    let all = ["script.sh", "was executable.sh", "private.txt", "new.sh"];
    let shelf = fixture.round_trip(&all);
    assert_eq!(shelf.files.len(), 4);
    fixture.shelve(&all).unwrap();
    assert_eq!(fixture.state().files["private.txt"].permissions, 0o600);
    assert_eq!(fixture.state().files["script.sh"].permissions, 0o644);
    assert_eq!(
        fixture.state().files["was executable.sh"].permissions,
        0o755
    );
}

#[test]
fn the_executable_bit_is_ignored_if_git_does() {
    let fixture = Fixture::new();
    fixture.write("script.sh", "one\n");
    fixture.commit();
    fixture.git(&["config", "core.fileMode", "false"]);
    fixture.write("script.sh", "two\n");
    fixture.set_permissions("script.sh", 0o755);
    let changed = fixture.state();
    let shelf = fixture.shelve(&["script.sh"]).unwrap().shelf;
    assert_eq!(fixture.status(), "");
    assert_eq!(shelf.files[0].shelved.as_ref().unwrap().mode, 0o100644);
    fixture.unshelve(&shelf).unwrap();
    assert_eq!(fixture.state(), changed);
}

#[test]
fn contents_that_are_easily_damaged() {
    let fixture = Fixture::new();
    let binary: Vec<u8> = (0..=255).cycle().take(100_000).collect();
    fixture.write("binary", &binary);
    fixture.write("crlf.txt", "one\r\ntwo\r\n");
    fixture.write("mixed.txt", "one\r\ntwo\nthree\r");
    fixture.write("no newline.txt", "one\ntwo");
    fixture.write("newline removed.txt", "one\n");
    fixture.write("empty", "");
    fixture.write("emptied", "content\n");
    fixture.write("whitespace.txt", "one\n");
    fixture.write("latin1.txt", b"caf\xe9\n");
    fixture.commit();
    let mut changed = binary;
    changed.reverse();
    fixture.write("binary", changed);
    fixture.write("crlf.txt", "one\r\nchanged\r\n");
    fixture.write("mixed.txt", "one\ntwo\r\nthree\r\r\n\r");
    fixture.write("no newline.txt", "one\ntwo changed");
    fixture.write("newline removed.txt", "one");
    fixture.write("empty", "no longer\n");
    fixture.write("emptied", "");
    fixture.write("whitespace.txt", "one  \t\n \n\n\n");
    fixture.write("latin1.txt", b"caf\xe9 cr\xe8me\n");
    fixture.write("new empty", "");
    fixture.write("new binary", b"\0\x01\r\n\0");
    let shelf = fixture.round_trip(&[
        "binary",
        "crlf.txt",
        "mixed.txt",
        "no newline.txt",
        "newline removed.txt",
        "empty",
        "emptied",
        "whitespace.txt",
        "latin1.txt",
        "new empty",
        "new binary",
    ]);
    assert_eq!(shelf.files.len(), 11);
}

#[test]
fn unusual_names() {
    let fixture = Fixture::new();
    let names = [
        "with space.txt",
        " leading and trailing ",
        "héllo wörld.txt",
        "日本語/ファイル.txt",
        "quote\".txt",
        "back\\slash.txt",
        "tab\there.txt",
        "new\nline.txt",
        "-option",
        ":(glob)*",
        "star*.txt",
        "a b/c d",
    ];
    for name in names {
        fixture.write(name, "one\n");
    }
    fixture.commit();
    for name in names {
        fixture.write(name, format!("changed {name}\n"));
    }
    fixture.write("né w.txt", "new\n");
    let mut all = names.to_vec();
    all.push("né w.txt");
    let shelf = fixture.round_trip(&all);
    let repository = fixture.repository();
    for name in all {
        let patch = repository
            .store
            .export(&shelf.id, Some(&strings(&[name])))
            .unwrap();
        assert_eq!(patch::sections(&patch).len(), 1, "{name:?}");
    }
}

#[test]
fn staged_and_unstaged_changes_of_one_file() {
    let fixture = Fixture::new();
    for name in [
        "both.txt",
        "staged.txt",
        "staged and undone.txt",
        "deleted.txt",
    ] {
        fixture.write(name, "one\ntwo\nthree\n");
    }
    fixture.commit();
    fixture.write("both.txt", "staged\ntwo\nthree\n");
    fixture.write("staged.txt", "staged\ntwo\nthree\n");
    fixture.write("staged and undone.txt", "staged\ntwo\nthree\n");
    fixture.write("deleted.txt", "staged before the deletion\n");
    fixture.write("new.txt", "staged\n");
    fixture.git(&["add", "-A"]);
    fixture.write("both.txt", "staged\ntwo\nunstaged\n");
    fixture.write("staged and undone.txt", "one\ntwo\nthree\n");
    fixture.remove("deleted.txt");
    fixture.write("new.txt", "staged\nunstaged\n");
    assert_eq!(
        fixture.status(),
        "MM both.txt\nMD deleted.txt\nAM new.txt\nMM \"staged and undone.txt\"\nM  staged.txt\n"
    );
    fixture.round_trip(&[
        "both.txt",
        "staged.txt",
        "staged and undone.txt",
        "deleted.txt",
        "new.txt",
    ]);
}

#[test]
fn links_and_changes_of_the_type() {
    let fixture = Fixture::new();
    fixture.write("target.txt", "target\n");
    fixture.write("file.txt", "file\n");
    std::os::unix::fs::symlink("target.txt", fixture.root().join("link")).unwrap();
    std::os::unix::fs::symlink("target.txt", fixture.root().join("link to file")).unwrap();
    fixture.commit();
    for name in ["file.txt", "link", "link to file"] {
        fixture.remove(name);
    }
    std::os::unix::fs::symlink("nowhere/é", fixture.root().join("file.txt")).unwrap();
    std::os::unix::fs::symlink("/absolute", fixture.root().join("link")).unwrap();
    std::os::unix::fs::symlink("target.txt", fixture.root().join("new link")).unwrap();
    fixture.write("link to file", "now a file\n");
    fixture.round_trip(&["file.txt", "link", "link to file", "new link"]);
    assert_eq!(fixture.read("target.txt"), "target\n");
}

#[test]
fn only_the_selected_files_are_touched() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n");
    fixture.write("b.txt", "one\n");
    fixture.commit();
    fixture.write("a.txt", "two\n");
    fixture.write("b.txt", "staged\n");
    fixture.git(&["add", "b.txt"]);
    fixture.write("b.txt", "two\n");
    fixture.write("c.txt", "new\n");
    let before = fixture.state();
    let shelf = fixture.shelve(&["a.txt"]).unwrap().shelf;
    assert_eq!(fixture.status(), "MM b.txt\n?? c.txt\n");
    assert_eq!(fixture.read("b.txt"), "two\n");
    fixture.unshelve(&shelf).unwrap();
    assert_eq!(fixture.state(), before);
}

#[test]
fn unusual_configuration_changes_nothing() {
    let configurations: &[&[(&str, &str)]] = &[
        &[
            ("diff.noprefix", "true"),
            ("diff.mnemonicPrefix", "true"),
            ("diff.external", "/usr/bin/false"),
            ("color.ui", "always"),
            ("color.diff", "always"),
            ("diff.renames", "copies"),
            ("diff.context", "0"),
            ("diff.interHunkContext", "20"),
            ("diff.algorithm", "histogram"),
            ("diff.wordRegex", "."),
            ("diff.colorMoved", "zebra"),
            ("diff.submodule", "log"),
            ("diff.ignoreSubmodules", "all"),
            ("diff.suppressBlankEmpty", "true"),
            ("diff.srcPrefix", "x/"),
            ("diff.dstPrefix", "y/"),
            ("diff.relative", "true"),
            ("diff.orderFile", "a.txt"),
            ("core.quotePath", "false"),
            ("core.pager", "/usr/bin/false"),
        ],
        &[
            ("apply.whitespace", "fix"),
            ("apply.ignoreWhitespace", "change"),
            ("core.whitespace", "trailing-space,cr-at-eol,tab-in-indent"),
            ("core.safecrlf", "true"),
            ("core.untrackedCache", "true"),
            ("core.splitIndex", "true"),
            ("index.version", "4"),
            ("status.showUntrackedFiles", "no"),
            ("status.relativePaths", "true"),
            ("merge.conflictStyle", "zdiff3"),
            ("core.abbrev", "4"),
            ("core.precomposeUnicode", "true"),
        ],
        &[("core.autocrlf", "true")],
        &[("core.autocrlf", "input")],
        &[("core.eol", "crlf"), ("core.autocrlf", "false")],
    ];
    for configuration in configurations {
        let fixture = Fixture::new();
        fixture.write(
            ".gitattributes",
            "*.auto text=auto\n*.crlf text eol=crlf\n*.bin -text\n",
        );
        fixture.write("a.txt", "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n");
        fixture.write("moved.txt", "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n");
        fixture.write("in crlf.txt", "one\r\ntwo\r\n");
        fixture.write("b.auto", "one\ntwo\n");
        fixture.write("c.crlf", "one\ntwo\n");
        fixture.write("d.bin", "one\r\ntwo\n");
        fixture.commit();
        for (key, value) in *configuration {
            fixture.git(&["config", key, value]);
        }
        // As another program would have checked them out.
        fixture.git(&["rm", "-r", "-q", "--cached", "."]);
        fixture.git(&["reset", "-q", "--hard"]);
        assert_eq!(fixture.status(), "", "{configuration:?}");

        fixture.write(
            "a.txt",
            "one  \ntwo\nthree\nfour \t\nfive\nsix\nseven\r\nnew\n\n",
        );
        fixture.write("moved.txt", "e\nf\ng\nh\ni\nj\na\nb\nc\nd\n");
        fixture.write("in crlf.txt", "one\r\ntwo changed\r\nthree\n");
        fixture.write("b.auto", "one\r\ntwo\nthree\r\n");
        fixture.write("c.crlf", "one\ntwo\r\nthree\n");
        fixture.write("d.bin", "\r\n\n\r");
        fixture.write("new.txt", "new\r\nmixed\n");
        fixture.write("né.auto", "new\r\n");
        fixture.round_trip(&[
            "a.txt",
            "moved.txt",
            "in crlf.txt",
            "b.auto",
            "c.crlf",
            "d.bin",
            "new.txt",
            "né.auto",
        ]);
    }
}

#[test]
fn a_foreign_environment_changes_nothing() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n");
    fixture.commit();
    fixture.write("a.txt", "two\n");
    let environment = [
        ("GIT_DIR", "/nowhere"),
        ("GIT_WORK_TREE", "/nowhere"),
        ("GIT_INDEX_FILE", "/nowhere"),
        ("GIT_EXTERNAL_DIFF", "/usr/bin/false"),
        ("GIT_DIFF_OPTS", "-u0"),
        ("GIT_OBJECT_DIRECTORY", "/nowhere"),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_string(), value.to_string()))
    .collect();
    let repository = fixture.repository_with(environment);
    let shelf = smol::block_on(repository.shelve("Name", &strings(&["a.txt"])))
        .unwrap()
        .shelf;
    assert_eq!(fixture.status(), "");
    smol::block_on(repository.unshelve(&shelf.id, None, false)).unwrap();
    assert_eq!(fixture.read("a.txt"), "two\n");
}

#[test]
fn filters_and_changed_attributes() {
    let fixture = Fixture::new();
    fixture.git(&["config", "filter.upper.clean", "tr a-z A-Z"]);
    fixture.git(&["config", "filter.upper.smudge", "tr A-Z a-z"]);
    fixture.git(&["config", "filter.upper.required", "true"]);
    fixture.write(".gitattributes", "*.up filter=upper\n");
    fixture.write("a.up", "mixed\n");
    fixture.write("b.txt", "one\ntwo\n");
    fixture.commit();
    fixture.write("a.up", "MiXeD case\n");
    fixture.round_trip(&["a.up"]);

    // The attributes that are shelved, too, must not be used for the files that are reverted.
    fixture.write(".gitattributes", "*.up filter=upper\n*.txt text eol=crlf\n");
    fixture.write("b.txt", "one\r\nchanged\r\n");
    fixture.round_trip(&[".gitattributes", "a.up", "b.txt"]);
}

#[test]
fn a_hook_is_not_run() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n");
    fixture.commit();
    fixture.write("a.txt", "two\n");
    let hook = fixture.root().join(".git/hooks/post-index-change");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, "#!/bin/sh\ntouch hook-ran\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let shelf = fixture.shelve(&["a.txt"]).unwrap().shelf;
    fixture.unshelve(&shelf).unwrap();
    assert!(!fixture.root().join("hook-ran").exists());
}

#[test]
fn a_repository_without_commits() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n");
    fixture.write("b.txt", "two\n");
    fixture.git(&["add", "a.txt"]);
    let before = fixture.state();
    let shelf = fixture.shelve(&["a.txt", "b.txt"]).unwrap().shelf;
    assert_eq!(fixture.status(), "");
    assert_eq!(fixture.state().files, BTreeMap::default());
    fixture.unshelve(&shelf).unwrap();
    assert_eq!(fixture.state(), before);
}

#[test]
fn an_announced_addition_is_like_an_untracked_file() {
    let fixture = Fixture::new();
    fixture.commit();
    fixture.write("a.txt", "one\n");
    fixture.write("empty.txt", "");
    fixture.git(&["add", "-N", "a.txt"]);
    fixture.git(&["add", "empty.txt"]);
    let shelf = fixture.shelve(&["a.txt", "empty.txt"]).unwrap().shelf;
    assert_eq!(fixture.status(), "");
    assert_eq!(fixture.git(&["ls-files"]), "");
    fixture.unshelve(&shelf).unwrap();
    assert_eq!(fixture.status(), "A  empty.txt\n?? a.txt\n");
    assert_eq!(fixture.read("a.txt"), "one\n");
}

#[test]
fn linked_worktrees_share_their_shelves() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n");
    fixture.commit();
    let linked = fixture
        .directory
        .path()
        .canonicalize()
        .unwrap()
        .join("linked");
    fixture.git(&["worktree", "add", "-q", linked.to_str().unwrap()]);
    fs::write(linked.join("a.txt"), "two\n").unwrap();
    let repository = ShelfRepository::new(
        Git::new("git".into(), linked.clone(), Default::default()),
        fixture.repository().store,
    );
    let shelf = smol::block_on(repository.shelve("Name", &strings(&["a.txt"])))
        .unwrap()
        .shelf;
    assert_eq!(fs::read_to_string(linked.join("a.txt")).unwrap(), "one\n");
    fixture.unshelve(&shelf).unwrap();
    assert_eq!(fixture.read("a.txt"), "two\n");
}

#[track_caller]
fn assert_refused(fixture: &Fixture, paths: &[&str], message: &str) {
    let before = fixture.state();
    let error = format!("{:#}", fixture.shelve(paths).unwrap_err());
    assert!(error.contains(message), "{error}");
    assert_eq!(fixture.state(), before);
    assert_eq!(fixture.shelves(), vec![]);
    fixture.assert_no_leftovers();
}

#[test]
fn what_cannot_be_shelved_is_refused() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n");
    fixture.write("folder/b.txt", "one\n");
    fixture.write("hidden.txt", "one\n");
    fixture.commit();

    let inner = fixture.directory.path().join("inner");
    fs::create_dir(&inner).unwrap();
    fixture.git_in(&inner, &["init", "-q"]);
    fixture.git_in(
        &inner,
        &[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ],
    );
    fixture.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "--quiet",
        "add",
        inner.to_str().unwrap(),
        "module",
    ]);
    fixture.git(&["commit", "-q", "-m", "submodule"]);

    assert_refused(&fixture, &["a.txt"], "No changes to shelve");
    fixture.write("a.txt", "two\n");
    assert_refused(&fixture, &["a.txt", "module"], "is a submodule");
    assert_refused(&fixture, &["a.txt", "../a.txt"], "is not a file of");
    assert_refused(&fixture, &["a.txt", ".git/config"], "is not a file of");
    fixture.git(&["clone", "-q", inner.to_str().unwrap(), "nested"]);
    assert_refused(&fixture, &["nested/"], "is a repository of its own");
    assert_refused(&fixture, &["nested"], "is a folder with a repository");

    fixture.write("hidden.txt", "two\n");
    fixture.git(&["update-index", "--assume-unchanged", "hidden.txt"]);
    assert_refused(&fixture, &["a.txt", "hidden.txt"], "is hidden from Git");
    fixture.git(&["update-index", "--no-assume-unchanged", "hidden.txt"]);
    fixture.git(&["update-index", "--skip-worktree", "hidden.txt"]);
    assert_refused(&fixture, &["a.txt", "hidden.txt"], "is hidden from Git");

    fixture.remove("folder/b.txt");
    fs::remove_dir(fixture.root().join("folder")).unwrap();
    let outside = fixture.directory.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("b.txt"), "outside\n").unwrap();
    std::os::unix::fs::symlink(&outside, fixture.root().join("folder")).unwrap();
    assert_refused(&fixture, &["folder/b.txt"], "symbolic link");
    fixture.remove("folder");
    fixture.write("folder", "now a file\n");
    assert_refused(&fixture, &["folder/b.txt"], "replaced by a file");
    fixture.remove("folder");
    fixture.remove("a.txt");
    fixture.write("a.txt/inside", "now a folder\n");
    assert_refused(&fixture, &["a.txt"], "is a folder");
    assert_refused(&fixture, &["a.txt/inside"], "update-index failed");
    assert_eq!(
        fs::read_to_string(outside.join("b.txt")).unwrap(),
        "outside\n"
    );
}

#[test]
fn an_unfinished_merge_is_refused() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n");
    fixture.write("b.txt", "one\n");
    fixture.commit();
    fixture.git(&["checkout", "-q", "-b", "other"]);
    fixture.write("a.txt", "other\n");
    fixture.commit();
    fixture.git(&["checkout", "-q", "main"]);
    fixture.write("a.txt", "main\n");
    fixture.commit();
    smol::block_on(
        util::command::new_command("git")
            .current_dir(fixture.root())
            .args(["merge", "-q", "other"])
            .output(),
    )
    .unwrap();
    fixture.write("b.txt", "two\n");
    assert_refused(&fixture, &["b.txt"], "Finish or abort the merge");
    fs::remove_file(fixture.root().join(".git/MERGE_HEAD")).unwrap();
    assert_refused(&fixture, &["a.txt", "b.txt"], "has conflicts");
}

#[test]
fn a_failure_before_the_revert_changes_nothing() {
    for failing in [
        Checkpoint::Captured,
        Checkpoint::Stored,
        Checkpoint::Verified,
        Checkpoint::Prepared,
    ] {
        let fixture = Fixture::new();
        fixture.write("a.txt", "one\n");
        fixture.commit();
        fixture.write("a.txt", "staged\n");
        fixture.git(&["add", "a.txt"]);
        fixture.write("a.txt", "two\n");
        fixture.write("b.txt", "new\n");
        let before = fixture.state();
        let repository = fixture.repository().on_checkpoint(move |checkpoint| {
            if checkpoint == failing {
                bail!("injected");
            }
            Ok(())
        });
        let error = smol::block_on(repository.shelve("Name", &strings(&["a.txt", "b.txt"])))
            .unwrap_err()
            .to_string();
        assert_eq!(error, "injected");
        assert_eq!(fixture.state(), before, "{failing:?}");
        assert_eq!(fixture.shelves(), vec![]);
        fixture.assert_no_leftovers();
    }
}

#[test]
fn a_shelf_that_was_not_written_correctly_reverts_nothing() {
    for damaged in ["content-0", "shelved-0.patch", "shelf.json"] {
        let fixture = Fixture::new();
        fixture.write("a.txt", "one\n");
        fixture.commit();
        fixture.write("a.txt", "two\n");
        let before = fixture.state();
        let store = fixture.repository().store;
        let repository = fixture.repository().on_checkpoint(move |checkpoint| {
            if checkpoint == Checkpoint::Stored {
                let shelf = &store.list()?.shelves[0];
                let path = store.root().join(&shelf.id).join(damaged);
                let mut bytes = fs::read(&path)?;
                let middle = bytes.len() / 2;
                bytes[middle] ^= 1;
                fs::write(path, bytes)?;
            }
            Ok(())
        });
        let result = smol::block_on(repository.shelve("Name", &strings(&["a.txt"])));
        assert!(result.is_err(), "{damaged}");
        assert_eq!(fixture.state(), before);
        assert_eq!(fixture.shelves(), vec![]);
    }
}

#[test]
fn a_locked_index_reverts_nothing() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n");
    fixture.commit();
    fixture.write("a.txt", "two\n");
    fixture.git(&["add", "a.txt"]);
    let before = fixture.state();
    fs::write(fixture.root().join(".git/index.lock"), "").unwrap();
    let error = format!("{:#}", fixture.shelve(&["a.txt"]).unwrap_err());
    assert!(error.contains("index.lock"), "{error}");
    fs::remove_file(fixture.root().join(".git/index.lock")).unwrap();
    assert_eq!(fixture.state(), before);
    assert_eq!(fixture.shelves(), vec![]);
}

#[test]
fn a_file_changed_in_the_meantime_is_not_reverted() {
    for changed_at in [
        Checkpoint::Stored,
        Checkpoint::Prepared,
        Checkpoint::IndexUpdated,
    ] {
        let fixture = Fixture::new();
        for name in ["a.txt", "b.txt", "staged.txt"] {
            fixture.write(name, "one\n");
        }
        fixture.commit();
        fixture.write("a.txt", "staged\n");
        fixture.git(&["add", "a.txt"]);
        fixture.write("a.txt", "two\n");
        fixture.write("b.txt", "two\n");
        fixture.write("new.txt", "new\n");
        let root = fixture.root();
        let repository = fixture.repository().on_checkpoint(move |checkpoint| {
            if checkpoint == changed_at {
                fs::write(root.join("a.txt"), "written by another program\n")?;
                fs::write(root.join("new.txt"), "also written\n")?;
            }
            Ok(())
        });
        let outcome =
            smol::block_on(repository.shelve("Name", &strings(&["a.txt", "b.txt", "new.txt"])))
                .unwrap();
        assert_eq!(outcome.reverted, ["b.txt"], "{changed_at:?}");
        let kept: Vec<_> = outcome.not_reverted.iter().map(|file| &file.path).collect();
        assert_eq!(kept, ["a.txt", "new.txt"]);
        assert_eq!(fixture.read("a.txt"), "written by another program\n");
        assert_eq!(fixture.read("new.txt"), "also written\n");
        assert_eq!(fixture.git(&["show", ":a.txt"]), "staged\n");
        assert_eq!(fixture.status(), "MM a.txt\n?? new.txt\n");
        let repository = fixture.repository();
        assert_eq!(fixture.shelves().len(), 1);
        assert_eq!(
            repository
                .store
                .file_content(&outcome.shelf.id, "a.txt", ShelfSide::Shelved)
                .unwrap()
                .unwrap(),
            b"two\n"
        );
        fixture.assert_no_leftovers();
    }
}

#[test]
fn a_file_staged_in_the_meantime_is_not_reverted() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n");
    fixture.commit();
    fixture.write("a.txt", "two\n");
    let root = fixture.root();
    let repository = fixture.repository().on_checkpoint(move |checkpoint| {
        if checkpoint == Checkpoint::Prepared {
            smol::block_on(
                util::command::new_command("git")
                    .current_dir(&root)
                    .args(["add", "a.txt"])
                    .output(),
            )?;
        }
        Ok(())
    });
    let outcome = smol::block_on(repository.shelve("Name", &strings(&["a.txt"]))).unwrap();
    assert_eq!(outcome.not_reverted.len(), 1);
    assert_eq!(fixture.status(), "M  a.txt\n");
    assert_eq!(fixture.read("a.txt"), "two\n");
}

#[test]
fn a_file_that_cannot_be_replaced_stays() {
    let fixture = Fixture::new();
    fixture.write("locked/a.txt", "one\n");
    fixture.write("b.txt", "one\n");
    fixture.commit();
    fixture.write("locked/a.txt", "two\n");
    fixture.write("b.txt", "two\n");
    fixture.set_permissions("locked", 0o555);
    let outcome = fixture.shelve(&["locked/a.txt", "b.txt"]).unwrap();
    fixture.set_permissions("locked", 0o755);
    assert_eq!(outcome.reverted, ["b.txt"]);
    assert_eq!(outcome.not_reverted[0].path, "locked/a.txt");
    assert_eq!(fixture.read("locked/a.txt"), "two\n");
    assert_eq!(fixture.shelves().len(), 1);
}

#[test]
fn a_later_commit_is_merged() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n2\n3\n4\n5\n6\nseven\n");
    fixture.commit();
    fixture.write("a.txt", "one\n2\n3\n4\n5\n6\nshelved\n");
    let shelf = fixture.shelve(&["a.txt"]).unwrap().shelf;
    fixture.write("a.txt", "committed\n2\n3\n4\n5\n6\nseven\n");
    fixture.set_permissions("a.txt", 0o755);
    fixture.commit();
    let outcome = fixture.unshelve(&shelf).unwrap();
    assert_eq!(outcome.applied, ["a.txt"]);
    assert_eq!(fixture.read("a.txt"), "committed\n2\n3\n4\n5\n6\nshelved\n");
    assert_eq!(fixture.status(), " M a.txt\n");
    assert_eq!(fixture.state().files["a.txt"].permissions, 0o755);
}

#[test]
fn a_conflict_is_left_for_the_merge_view() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n");
    fixture.write("b.txt", "one\n");
    fixture.commit();
    fixture.write("a.txt", "shelved\n");
    fixture.write("b.txt", "shelved\n");
    let shelf = fixture.shelve(&["a.txt", "b.txt"]).unwrap().shelf;
    fixture.write("a.txt", "committed\n");
    fixture.commit();
    let outcome = smol::block_on(fixture.repository().unshelve(&shelf.id, None, true)).unwrap();
    assert_eq!(outcome.conflicted, ["a.txt"]);
    assert_eq!(outcome.applied, ["b.txt"]);
    assert_eq!(fixture.status(), "UU a.txt\n M b.txt\n");
    assert_eq!(
        fixture.read("a.txt"),
        "<<<<<<< Local\ncommitted\n=======\nshelved\n>>>>>>> Shelved\n"
    );
    for (stage, content) in [(1, "one\n"), (2, "committed\n"), (3, "shelved\n")] {
        assert_eq!(fixture.git(&["show", &format!(":{stage}:a.txt")]), content);
    }
    let remaining = &fixture.shelves()[0];
    let paths: Vec<_> = remaining.files.iter().map(|file| &file.path).collect();
    assert_eq!(paths, ["a.txt"], "only what applied is removed");
    fixture.repository().store.verify(remaining).unwrap();
    let patch = fixture.repository().store.export(&shelf.id, None).unwrap();
    assert_eq!(patch::sections(&patch).len(), 1);

    let error = fixture.unshelve(remaining).unwrap_err().to_string();
    assert!(error.contains("has conflicts"), "{error}");
}

#[test]
fn conflicts_other_than_of_text() {
    let fixture = Fixture::new();
    fixture.write("binary", b"\0one");
    fixture.write("deleted later", "one\n");
    fixture.write("deleted on the shelf", "one\n");
    fixture.commit();
    fixture.write("binary", b"\0shelved");
    fixture.write("deleted later", "shelved\n");
    fixture.remove("deleted on the shelf");
    fixture.write("added", "shelved\n");
    let shelf = fixture
        .shelve(&["binary", "deleted later", "deleted on the shelf", "added"])
        .unwrap()
        .shelf;
    fixture.write("binary", b"\0committed");
    fixture.remove("deleted later");
    fixture.write("deleted on the shelf", "committed\n");
    fixture.write("added", "committed\n");
    fixture.commit();
    let outcome = fixture.unshelve(&shelf).unwrap();
    assert_eq!(outcome.conflicted.len(), 4);
    assert_eq!(
        fixture.status(),
        "AA added\nUU binary\nDU \"deleted later\"\nUD \"deleted on the shelf\"\n"
    );
    assert_eq!(fixture.read("binary"), "\0committed");
    assert_eq!(fixture.read("deleted later"), "shelved\n");
    assert_eq!(fixture.read("deleted on the shelf"), "committed\n");
    assert_eq!(fixture.git(&["show", ":3:binary"]), "\0shelved");
}

#[test]
fn uncommitted_changes_are_never_overwritten() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n2\n3\n4\n5\n6\nseven\n");
    fixture.write("b.txt", "one\n");
    fixture.write("c.txt", "one\n");
    fixture.commit();
    fixture.write("a.txt", "shelved\n2\n3\n4\n5\n6\nseven\n");
    fixture.write("b.txt", "shelved\n");
    fixture.remove("c.txt");
    fixture.write("new.txt", "shelved\n");
    let shelf = fixture
        .shelve(&["a.txt", "b.txt", "c.txt", "new.txt"])
        .unwrap()
        .shelf;

    fixture.write("a.txt", "one\n2\n3\n4\n5\n6\nlocal\n");
    fixture.write("b.txt", "local\n");
    fixture.write("c.txt", "local\n");
    fixture.write("new.txt", "local\n");
    let before = fixture.state();
    let error = fixture.unshelve(&shelf).unwrap_err().to_string();
    for name in ["b.txt", "c.txt", "new.txt"] {
        assert!(error.contains(name), "{error}");
    }
    assert!(!error.contains("a.txt"), "{error}");
    assert_eq!(fixture.state(), before);
    assert_eq!(fixture.shelves(), std::slice::from_ref(&shelf));

    let outcome = smol::block_on(fixture.repository().unshelve(
        &shelf.id,
        Some(&strings(&["a.txt"])),
        true,
    ))
    .unwrap();
    assert_eq!(outcome.applied, ["a.txt"]);
    assert_eq!(fixture.read("a.txt"), "shelved\n2\n3\n4\n5\n6\nlocal\n");
    assert_eq!(fixture.shelves()[0].files.len(), 3);
}

#[test]
fn a_failure_while_unshelving_keeps_the_shelf() {
    for failing in [
        Checkpoint::Verified,
        Checkpoint::Prepared,
        Checkpoint::IndexUpdated,
    ] {
        let fixture = Fixture::new();
        fixture.write("a.txt", "one\n");
        fixture.commit();
        fixture.write("a.txt", "staged\n");
        fixture.git(&["add", "a.txt"]);
        fixture.write("a.txt", "two\n");
        let shelf = fixture.shelve(&["a.txt"]).unwrap().shelf;
        let before = fixture.state();
        let repository = fixture.repository().on_checkpoint(move |checkpoint| {
            if checkpoint == failing {
                bail!("injected");
            }
            Ok(())
        });
        let result = smol::block_on(repository.unshelve(&shelf.id, None, true));
        match result {
            Ok(outcome) => {
                assert_eq!(failing, Checkpoint::IndexUpdated);
                assert_eq!(outcome.applied, Vec::<String>::new());
                assert_eq!(outcome.failed.len(), 1);
            }
            Err(error) => assert_eq!(error.to_string(), "injected"),
        }
        assert_eq!(fixture.state(), before, "{failing:?}");
        assert_eq!(fixture.shelves(), [shelf]);
        fixture.assert_no_leftovers();
    }
}

#[test]
fn staged_content_that_does_not_fit_stays_on_the_shelf() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n2\n3\n4\n5\n6\nseven\n");
    fixture.commit();
    fixture.write("a.txt", "only staged\n2\n3\n4\n5\n6\nseven\n");
    fixture.git(&["add", "a.txt"]);
    fixture.write("a.txt", "shelved\n2\n3\n4\n5\n6\nseven\n");
    let shelf = fixture.shelve(&["a.txt"]).unwrap().shelf;
    fixture.write("a.txt", "one\n2\n3\n4\n5\n6\ncommitted\n");
    fixture.commit();
    let outcome = smol::block_on(fixture.repository().unshelve(&shelf.id, None, true)).unwrap();
    assert_eq!(outcome.without_staged, ["a.txt"]);
    assert_eq!(fixture.status(), " M a.txt\n");
    assert_eq!(fixture.shelves().len(), 1);
}

#[test]
fn objects_that_git_removed_are_stored_again() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n");
    fixture.commit();
    fixture.write("a.txt", "staged\n");
    fixture.git(&["add", "a.txt"]);
    fixture.write("a.txt", "two\n");
    let before = fixture.state();
    let shelf = fixture.shelve(&["a.txt"]).unwrap().shelf;
    fixture.git(&["prune", "--expire=now"]);
    fixture.unshelve(&shelf).unwrap();
    assert_eq!(fixture.state(), before);
}

#[test]
fn applying_removes_the_shelf_only_if_asked_to() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n");
    fixture.commit();
    fixture.write("a.txt", "two\n");
    let shelf = fixture.shelve(&["a.txt"]).unwrap().shelf;
    fixture.unshelve(&shelf).unwrap();
    assert_eq!(fixture.shelves().len(), 1);
    let outcome = smol::block_on(fixture.repository().unshelve(&shelf.id, None, true)).unwrap();
    assert_eq!(outcome.applied, ["a.txt"], "it is already there");
    assert_eq!(outcome.removal_error, None);
    assert_eq!(fixture.shelves(), vec![]);
    fixture.assert_no_leftovers();
}

#[test]
fn shelves_are_private_and_can_be_renamed_and_deleted() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n");
    fixture.write("b.txt", "one\n");
    fixture.commit();
    fixture.write("a.txt", "two\n");
    fixture.write("b.txt", "two\n");
    let shelf = fixture.shelve(&["a.txt", "b.txt"]).unwrap().shelf;
    let repository = fixture.repository();
    let mut files = BTreeMap::default();
    collect_files(repository.store.root(), repository.store.root(), &mut files);
    assert!(files.values().all(|file| file.permissions == 0o600));
    for directory in [
        fixture.directory.path().join("shelf"),
        repository.store.root().into(),
        repository.store.root().join(&shelf.id),
    ] {
        let permissions = fs::metadata(directory).unwrap().permissions();
        assert_eq!(permissions.mode() & 0o777, 0o700);
    }

    repository
        .store
        .rename(&shelf.id, "Another “name”")
        .unwrap();
    assert_eq!(fixture.shelves()[0].name, "Another “name”");
    repository
        .store
        .delete(&shelf.id, Some(&strings(&["a.txt"])))
        .unwrap();
    let remaining = &fixture.shelves()[0];
    assert_eq!(remaining.files.len(), 1);
    repository.store.verify(remaining).unwrap();
    let content = repository.store.root().join(&shelf.id).join("content-1");
    assert!(content.exists());
    assert!(!content.with_file_name("content-0").exists());
    repository.store.delete(&shelf.id, None).unwrap();
    assert_eq!(fixture.shelves(), vec![]);
    assert!(repository.store.delete("../escape", None).is_err());
    assert!(repository.store.rename("missing", "x").is_err());
}

#[test]
fn a_damaged_shelf_is_reported_and_kept() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n");
    fixture.commit();
    fixture.write("a.txt", "two\n");
    let shelf = fixture.shelve(&["a.txt"]).unwrap().shelf;
    let directory = fixture.repository().store.root().join(&shelf.id);
    fs::write(directory.join("content-0"), "garbage of another length").unwrap();
    let before = fixture.state();
    let error = fixture.unshelve(&shelf).unwrap_err().to_string();
    assert!(error.contains("damaged"), "{error}");
    assert_eq!(fixture.state(), before);
    fs::write(directory.join("shelf.json"), "{").unwrap();
    let list = fixture.repository().store.list().unwrap();
    assert_eq!(list.shelves, vec![]);
    assert_eq!(list.unreadable, std::slice::from_ref(&directory));
    drop(fixture.repository().store.lock().unwrap());
    assert!(directory.exists());
}

#[test]
fn the_newest_shelf_is_first() {
    let fixture = Fixture::new();
    fixture.commit();
    for name in ["a.txt", "b.txt"] {
        fixture.write(name, "new\n");
        fixture.shelve(&[name]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let paths: Vec<_> = fixture
        .shelves()
        .into_iter()
        .map(|shelf| shelf.files[0].path.clone())
        .collect();
    assert_eq!(paths, ["b.txt", "a.txt"]);
}

#[test]
fn an_exported_patch_can_be_applied_and_imported() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n");
    fixture.write("binary", b"\0one");
    fixture.write("old name.txt", "1\n2\n3\n4\n5\n");
    fixture.commit();
    fixture.write("a.txt", "two\n");
    fixture.write("binary", b"\0two");
    fixture.write("né w.txt", "new\n");
    let changed = fixture.state();
    let all = ["a.txt", "binary", "né w.txt"];
    let shelf = fixture.shelve(&all).unwrap().shelf;
    let repository = fixture.repository();
    let patch = repository.store.export(&shelf.id, None).unwrap();

    let patch_file = fixture.directory.path().join("exported.patch");
    fs::write(&patch_file, &patch).unwrap();
    fixture.git(&["apply", patch_file.to_str().unwrap()]);
    assert_eq!(fixture.state(), changed);
    fixture.git(&["checkout", "-q", "."]);
    fixture.remove("né w.txt");

    // The patch is of an older version, which is still in the repository.
    fixture.write("a.txt", "zero\none\n");
    fixture.commit();
    let before = fixture.state();
    let imported = smol::block_on(repository.import("Imported", &patch)).unwrap();
    assert_eq!(fixture.state(), before);
    assert_eq!(imported.files.len(), 3);
    assert_eq!(repository.store.export(&imported.id, None).unwrap(), patch);
    let outcome = fixture.unshelve(&imported).unwrap();
    assert_eq!(outcome.conflicted, ["a.txt"]);
    assert_eq!(
        fixture.status(),
        "UU a.txt\n M binary\n?? \"n\\303\\251 w.txt\"\n"
    );
    fixture.git(&["reset", "-q", "--hard"]);
    fixture.remove("né w.txt");

    let renamed = b"diff --git a/old name.txt b/moved.txt\nsimilarity index 80%\nrename from old name.txt\nrename to moved.txt\n--- a/old name.txt\n+++ b/moved.txt\n@@ -1,3 +1,3 @@\n 1\n-2\n+two\n 3\n";
    let imported = smol::block_on(repository.import("Renamed", renamed)).unwrap();
    fixture.unshelve(&imported).unwrap();
    assert_eq!(fixture.read("moved.txt"), "1\ntwo\n3\n4\n5\n");
    assert!(!fixture.root().join("old name.txt").exists());
}

#[test]
fn a_patch_that_is_unsafe_or_does_not_fit_is_refused() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n");
    fixture.commit();
    let before = fixture.state();
    let new_file = |path: &str| {
        format!(
            "diff --git a/{path} b/{path}\nnew file mode 100644\nindex 0000000..5626abf\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1 @@\n+one\n"
        )
    };
    for patch in [
        String::new(),
        "no patch\n".into(),
        new_file("../escape.txt"),
        new_file(".git/hooks/post-commit"),
        new_file("/absolute.txt"),
        "--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-other\n+two\n".into(),
        "diff --git a/module b/module\nnew file mode 160000\nindex 0000000..1111111111111111111111111111111111111111\n--- /dev/null\n+++ b/module\n@@ -0,0 +1 @@\n+Subproject commit 1111111111111111111111111111111111111111\n".into(),
    ] {
        assert!(
            smol::block_on(fixture.repository().import("Name", patch.as_bytes())).is_err(),
            "{patch}"
        );
        assert_eq!(fixture.state(), before);
        assert_eq!(fixture.shelves(), vec![]);
    }
    let shelf = smol::block_on(fixture.repository().import(
        "Name",
        b"--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-one\n+two\n",
    ))
    .unwrap();
    fixture.unshelve(&shelf).unwrap();
    assert_eq!(fixture.read("a.txt"), "two\n");
}

#[test]
fn steps_run_in_the_order_that_keeps_the_changes_safe() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "one\n");
    fixture.commit();
    fixture.write("a.txt", "two\n");
    let steps = Arc::new(Mutex::new(Vec::new()));
    let path = fixture.root().join("a.txt");
    let repository = fixture.repository().on_checkpoint({
        let steps = steps.clone();
        move |checkpoint| {
            steps.lock().unwrap().push(checkpoint);
            assert_eq!(fs::read_to_string(&path)?, "two\n", "{checkpoint:?}");
            Ok(())
        }
    });
    smol::block_on(repository.shelve("Name", &strings(&["a.txt"]))).unwrap();
    assert_eq!(
        *steps.lock().unwrap(),
        [
            Checkpoint::Captured,
            Checkpoint::Stored,
            Checkpoint::Verified,
            Checkpoint::Prepared,
            Checkpoint::IndexUpdated
        ]
    );
}

struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        // xorshift, so that a failure can be repeated without another dependency.
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }

    fn content(&mut self) -> Vec<u8> {
        const PIECES: &[&[u8]] = &[
            b"line\n",
            b"line\r\n",
            b"\n",
            b"  \t\n",
            b"\r",
            b"caf\xe9\n",
            "日本\n".as_bytes(),
            b"no newline",
            b"diff --git a/x b/x\n",
            b"-- \n",
            b"\\ No newline at end of file\n",
            b"\0\x01\x02",
        ];
        (0..self.below(12))
            .flat_map(|_| PIECES[self.below(PIECES.len())].to_vec())
            .collect()
    }
}

#[test]
fn random_changes_survive() {
    const NAMES: &[&str] = &[
        "a.txt",
        "b c.txt",
        "é.txt",
        "folder/a.txt",
        "folder/deep/b",
        "other/x.bin",
        "z",
        "folder/é/y",
    ];
    for seed in 1..=12u64 {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let fixture = Fixture::new();
        for name in NAMES {
            if random.below(3) > 0 {
                fixture.write(name, random.content());
            }
        }
        fixture.commit();
        let line_endings = ["false", "input", "true"][random.below(3)];
        fixture.git(&["config", "core.autocrlf", line_endings]);
        fixture.git(&["rm", "-r", "-q", "--cached", "--ignore-unmatch", "."]);
        fixture.git(&["add", "-A"]);
        fixture.git(&["commit", "-q", "--allow-empty", "-m", "normalized"]);
        fixture.git(&["rm", "-r", "-q", "--ignore-unmatch", "."]);
        fixture.git(&["reset", "-q", "--hard"]);
        assert_eq!(fixture.status(), "");

        for _ in 0..random.below(16) + 1 {
            let name = NAMES[random.below(NAMES.len())];
            let exists = fixture.root().join(name).exists();
            match random.below(6) {
                0 if exists => fixture.remove(name),
                1 if exists => {
                    fixture.set_permissions(name, [0o644, 0o755, 0o600][random.below(3)])
                }
                2 => {
                    fixture.git(&["add", "-A"]);
                }
                _ => fixture.write(name, random.content()),
            }
        }
        let output = fixture.git(&["status", "--porcelain=v1", "-uall", "--no-renames", "-z"]);
        let paths: Vec<_> = output
            .split_terminator('\0')
            .map(|record| &record[3..])
            .collect();
        if !paths.is_empty() {
            println!("seed {seed}: {paths:?}");
            fixture.round_trip(&paths);
        }
    }
}
