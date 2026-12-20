use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Context as _;
use collections::{HashMap, HashSet};
use editor::Editor;
use gpui::{
    App, Context, Entity, IntoElement, ParentElement, Render, SharedString, Styled, Subscription,
    Task, TaskExt, UniformListScrollHandle, WeakEntity, Window, div, px, uniform_list,
};
use project::Project;
use serde::Deserialize;
use ui::{ListItem, ListItemSpacing, prelude::*};
use util::{ResultExt, command::new_command};
use workspace::{OpenOptions, OpenVisible, Workspace};

const REFRESH_DEBOUNCE: Duration = Duration::from_millis(500);
const LIST_HEIGHT: f32 = 240.;
const WATCHED_FILE_NAMES: [&str; 4] = ["go.mod", "go.sum", "Cargo.lock", "Cargo.toml"];

#[derive(Clone, Debug, PartialEq)]
pub struct Library {
    pub label: SharedString,
    pub path: PathBuf,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LibrarySection {
    pub title: SharedString,
    pub libraries: Vec<Library>,
    pub grouped: bool,
}

#[derive(Clone, Debug)]
struct DirectoryEntry {
    name: String,
    path: PathBuf,
    is_directory: bool,
}

enum Row {
    Section {
        key: PathBuf,
        title: SharedString,
        expanded: bool,
    },
    Entry {
        path: PathBuf,
        name: SharedString,
        depth: usize,
        is_directory: bool,
        expanded: bool,
    },
}

pub struct ExternalLibraries {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    sections: Vec<LibrarySection>,
    expanded: HashSet<PathBuf>,
    directory_cache: HashMap<PathBuf, Vec<DirectoryEntry>>,
    loading: HashSet<PathBuf>,
    root_expanded: bool,
    resolve_task: Task<()>,
    refresh_task: Task<()>,
    scroll_handle: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl ExternalLibraries {
    pub fn new(
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.subscribe(&project, |this, _, event, cx| match event {
            project::Event::WorktreeAdded(_) | project::Event::WorktreeRemoved(_) => {
                this.schedule_refresh(cx);
            }
            project::Event::WorktreeUpdatedEntries(_, changes) => {
                let touches_manifest = changes.iter().any(|(path, _, _)| {
                    path.file_name()
                        .is_some_and(|name| WATCHED_FILE_NAMES.contains(&name))
                });
                if touches_manifest {
                    this.schedule_refresh(cx);
                }
            }
            _ => {}
        });

        let mut this = Self {
            project,
            workspace,
            sections: Vec::new(),
            expanded: HashSet::default(),
            directory_cache: HashMap::default(),
            loading: HashSet::default(),
            root_expanded: true,
            resolve_task: Task::ready(()),
            refresh_task: Task::ready(()),
            scroll_handle: UniformListScrollHandle::new(),
            _subscriptions: vec![subscription],
        };
        this.refresh(cx);
        this
    }

    fn project_root(&self, cx: &App) -> Option<PathBuf> {
        self.project
            .read(cx)
            .visible_worktrees(cx)
            .find(|worktree| worktree.read(cx).is_local())
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
    }

    fn schedule_refresh(&mut self, cx: &mut Context<Self>) {
        self.refresh_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REFRESH_DEBOUNCE).await;
            this.update(cx, |this, cx| this.refresh(cx)).log_err();
        });
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.project_root(cx) else {
            if !self.sections.is_empty() {
                self.sections.clear();
                cx.notify();
            }
            return;
        };

        self.resolve_task = cx.spawn(async move |this, cx| {
            let sections = cx
                .background_spawn(async move { resolve_libraries(&root).await })
                .await;
            this.update(cx, |this, cx| {
                if this.sections != sections {
                    this.sections = sections;
                    this.directory_cache.clear();
                    cx.notify();
                }
            })
            .log_err();
        });
    }

    fn visible_rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for section in &self.sections {
            let mut depth = 0;
            if section.grouped {
                let key = PathBuf::from(format!("section:{}", section.title));
                let expanded = self.expanded.contains(&key);
                rows.push(Row::Section {
                    key,
                    title: section.title.clone(),
                    expanded,
                });
                if !expanded {
                    continue;
                }
                depth = 1;
            }
            for library in &section.libraries {
                self.push_entry(&mut rows, &library.path, &library.label, depth, true);
            }
        }
        rows
    }

    fn push_entry(
        &self,
        rows: &mut Vec<Row>,
        path: &Path,
        name: &SharedString,
        depth: usize,
        is_directory: bool,
    ) {
        let expanded = is_directory && self.expanded.contains(path);
        rows.push(Row::Entry {
            path: path.to_path_buf(),
            name: name.clone(),
            depth,
            is_directory,
            expanded,
        });
        if !expanded {
            return;
        }
        if let Some(children) = self.directory_cache.get(path) {
            for child in children {
                self.push_entry(
                    rows,
                    &child.path,
                    &SharedString::from(child.name.clone()),
                    depth + 1,
                    child.is_directory,
                );
            }
        }
    }

    fn toggle_expanded(&mut self, key: PathBuf, load_directory: bool, cx: &mut Context<Self>) {
        if !self.expanded.remove(&key) {
            self.expanded.insert(key.clone());
            if load_directory
                && !self.directory_cache.contains_key(&key)
                && self.loading.insert(key.clone())
            {
                self.load_directory(key, cx);
            }
        }
        cx.notify();
    }

    fn load_directory(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let directory = path.clone();
            let entries = cx
                .background_spawn(async move { read_directory(&directory) })
                .await
                .log_err()
                .unwrap_or_default();
            this.update(cx, |this, cx| {
                this.loading.remove(&path);
                this.directory_cache.insert(path, entries);
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    fn open_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let open_task = workspace.update(cx, |workspace, cx| {
            workspace.open_abs_path(
                path,
                OpenOptions {
                    visible: Some(OpenVisible::None),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        cx.spawn_in(window, async move |_, cx| {
            let item = open_task.await?;
            cx.update(|_, cx| {
                if let Some(editor) = item.downcast::<Editor>() {
                    editor.update(cx, |editor, _| editor.set_read_only(true));
                }
            })?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn render_row(&self, index: usize, row: &Row, cx: &mut Context<Self>) -> ListItem {
        match row {
            Row::Section {
                key,
                title,
                expanded,
            } => {
                let key = key.clone();
                ListItem::new(("external-library-section", index))
                    .inset(true)
                    .spacing(ListItemSpacing::Dense)
                    .toggle(Some(*expanded))
                    .start_slot(Icon::new(IconName::Folder).color(Color::Muted))
                    .child(Label::new(title.clone()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_expanded(key.clone(), false, cx);
                    }))
            }
            Row::Entry {
                path,
                name,
                depth,
                is_directory,
                expanded,
            } => {
                let path = path.clone();
                let is_directory = *is_directory;
                let icon = match (is_directory, expanded) {
                    (true, true) => IconName::FolderOpen,
                    (true, false) => IconName::Folder,
                    (false, _) => IconName::File,
                };
                ListItem::new(("external-library-entry", index))
                    .inset(true)
                    .spacing(ListItemSpacing::Dense)
                    .indent_level(*depth)
                    .indent_step_size(px(12.))
                    .toggle(is_directory.then_some(*expanded))
                    .start_slot(Icon::new(icon).color(Color::Muted))
                    .child(Label::new(name.clone()).truncate())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if is_directory {
                            this.toggle_expanded(path.clone(), true, cx);
                        } else {
                            this.open_file(path.clone(), window, cx);
                        }
                    }))
            }
        }
    }
}

impl Render for ExternalLibraries {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.sections.is_empty() {
            return div().into_any_element();
        }

        let row_count = self.visible_rows().len();
        let root_expanded = self.root_expanded;

        v_flex()
            .flex_none()
            .w_full()
            .border_t_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                ListItem::new("external-libraries-header")
                    .inset(true)
                    .toggle(Some(root_expanded))
                    .start_slot(Icon::new(IconName::FolderOpen).color(Color::Muted))
                    .child(Label::new("External Libraries"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.root_expanded = !this.root_expanded;
                        cx.notify();
                    })),
            )
            .when(root_expanded, |this| {
                this.child(
                    div().h(px(LIST_HEIGHT)).child(
                        uniform_list(
                            "external-libraries-list",
                            row_count,
                            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                                let rows = this.visible_rows();
                                range
                                    .filter_map(|index| {
                                        rows.get(index).map(|row| this.render_row(index, row, cx))
                                    })
                                    .collect()
                            }),
                        )
                        .track_scroll(&self.scroll_handle)
                        .size_full(),
                    ),
                )
            })
            .into_any_element()
    }
}

fn read_directory(path: &Path) -> anyhow::Result<Vec<DirectoryEntry>> {
    let mut entries = Vec::new();
    for entry in
        std::fs::read_dir(path).with_context(|| format!("reading directory {}", path.display()))?
    {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let entry_path = entry.path();
        let is_directory = std::fs::metadata(&entry_path)
            .map(|metadata| metadata.is_dir())
            .unwrap_or_default();
        entries.push(DirectoryEntry {
            name,
            path: entry_path,
            is_directory,
        });
    }
    entries.sort_by(|left, right| {
        right
            .is_directory
            .cmp(&left.is_directory)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    Ok(entries)
}

async fn resolve_libraries(root: &Path) -> Vec<LibrarySection> {
    let mut sections = Vec::new();
    if root.join("go.mod").is_file() {
        match resolve_go(root).await {
            Ok(go_sections) => sections.extend(go_sections),
            Err(error) => log::warn!("failed to resolve Go libraries: {error:#}"),
        }
    }
    if root.join("Cargo.toml").is_file() {
        match resolve_cargo(root).await {
            Ok(Some(section)) => sections.push(section),
            Ok(None) => {}
            Err(error) => log::warn!("failed to resolve Cargo dependencies: {error:#}"),
        }
    }
    sections
}

fn extended_path() -> std::ffi::OsString {
    let mut paths: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    for extra in ["/usr/local/go/bin", "/opt/homebrew/bin", "/usr/local/bin"] {
        paths.push(PathBuf::from(extra));
    }
    if let Some(home) = std::env::var_os("HOME") {
        paths.push(PathBuf::from(home).join(".cargo/bin"));
    }
    std::env::join_paths(paths).unwrap_or_default()
}

async fn run_command(
    program: &str,
    arguments: &[&str],
    directory: &Path,
) -> anyhow::Result<String> {
    let mut command = new_command(program);
    command
        .args(arguments)
        .current_dir(directory)
        .env("PATH", extended_path());
    let output = command
        .output()
        .await
        .with_context(|| format!("failed to run {program}"))?;
    anyhow::ensure!(
        output.status.success(),
        "{program} {} failed: {}",
        arguments.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct GoModule {
    path: String,
    version: Option<String>,
    dir: Option<String>,
    main: Option<bool>,
    replace: Option<Box<GoModule>>,
}

fn parse_go_version(output: &str) -> Option<String> {
    output
        .split_whitespace()
        .nth(2)
        .map(|version| version.trim_start_matches("go").to_string())
}

fn parse_go_modules(output: &str) -> anyhow::Result<Vec<Library>> {
    let mut libraries = Vec::new();
    for module in serde_json::Deserializer::from_str(output).into_iter::<GoModule>() {
        let module = module?;
        if module.main.unwrap_or_default() {
            continue;
        }
        let directory = module
            .replace
            .as_ref()
            .and_then(|replacement| replacement.dir.clone())
            .or(module.dir.clone())
            .filter(|directory| !directory.is_empty());
        let Some(directory) = directory else {
            continue;
        };
        let label = match &module.version {
            Some(version) => format!("{}@{version}", module.path),
            None => module.path.clone(),
        };
        libraries.push(Library {
            label: label.into(),
            path: PathBuf::from(directory),
        });
    }
    libraries.sort_by(|left, right| left.label.cmp(&right.label));
    Ok(libraries)
}

async fn resolve_go(root: &Path) -> anyhow::Result<Vec<LibrarySection>> {
    let mut sections = Vec::new();

    let goroot = run_command("go", &["env", "GOROOT"], root).await?;
    let goroot = goroot.trim();
    if !goroot.is_empty() {
        let version_output = run_command("go", &["version"], root).await?;
        let version = parse_go_version(&version_output).unwrap_or_default();
        sections.push(LibrarySection {
            title: "Go SDK".into(),
            libraries: vec![Library {
                label: format!("< Go SDK {version} >").into(),
                path: PathBuf::from(goroot),
            }],
            grouped: false,
        });
    }

    let modules_output = run_command("go", &["list", "-m", "-json", "all"], root).await?;
    let libraries = parse_go_modules(&modules_output)?;
    if !libraries.is_empty() {
        sections.push(LibrarySection {
            title: "Go Modules".into(),
            libraries,
            grouped: true,
        });
    }
    Ok(sections)
}

#[derive(Deserialize)]
struct CargoMetadata {
    packages: Vec<CargoPackage>,
}

#[derive(Deserialize)]
struct CargoPackage {
    name: String,
    version: String,
    manifest_path: PathBuf,
    source: Option<String>,
}

fn parse_cargo_dependencies(output: &str) -> anyhow::Result<Vec<Library>> {
    let metadata: CargoMetadata = serde_json::from_str(output)?;
    let mut libraries: Vec<Library> = metadata
        .packages
        .into_iter()
        .filter(|package| package.source.is_some())
        .filter_map(|package| {
            let directory = package.manifest_path.parent()?.to_path_buf();
            Some(Library {
                label: format!("{}@{}", package.name, package.version).into(),
                path: directory,
            })
        })
        .collect();
    libraries.sort_by(|left, right| left.label.cmp(&right.label));
    Ok(libraries)
}

async fn resolve_cargo(root: &Path) -> anyhow::Result<Option<LibrarySection>> {
    let output = match run_command(
        "cargo",
        &["metadata", "--format-version", "1", "--offline"],
        root,
    )
    .await
    {
        Ok(output) => output,
        Err(_) => run_command("cargo", &["metadata", "--format-version", "1"], root).await?,
    };
    let libraries = parse_cargo_dependencies(&output)?;
    if libraries.is_empty() {
        return Ok(None);
    }
    Ok(Some(LibrarySection {
        title: "Cargo dependencies".into(),
        libraries,
        grouped: true,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_go_version_output() {
        assert_eq!(
            parse_go_version("go version go1.22.3 darwin/arm64\n").as_deref(),
            Some("1.22.3")
        );
    }

    #[test]
    fn parses_go_module_stream_skipping_main_and_undownloaded_modules() {
        let output = r#"
{"Path":"example.com/app","Main":true,"Dir":"/work/app"}
{"Path":"github.com/a/b","Version":"v1.2.3","Dir":"/cache/github.com/a/b@v1.2.3"}
{"Path":"github.com/c/d","Version":"v0.1.0"}
{"Path":"github.com/e/f","Version":"v1.0.0","Dir":"/cache/e","Replace":{"Path":"../f","Dir":"/work/f"}}
"#;
        let libraries = parse_go_modules(output).expect("valid module stream");
        assert_eq!(
            libraries,
            vec![
                Library {
                    label: "github.com/a/b@v1.2.3".into(),
                    path: PathBuf::from("/cache/github.com/a/b@v1.2.3"),
                },
                Library {
                    label: "github.com/e/f@v1.0.0".into(),
                    path: PathBuf::from("/work/f"),
                },
            ]
        );
    }

    #[test]
    fn parses_cargo_registry_packages_only() {
        let output = r#"{"packages":[
            {"name":"local","version":"0.1.0","manifest_path":"/work/Cargo.toml","source":null},
            {"name":"serde","version":"1.0.0","manifest_path":"/registry/serde-1.0.0/Cargo.toml","source":"registry+https://github.com/rust-lang/crates.io-index"}
        ]}"#;
        let libraries = parse_cargo_dependencies(output).expect("valid metadata");
        assert_eq!(
            libraries,
            vec![Library {
                label: "serde@1.0.0".into(),
                path: PathBuf::from("/registry/serde-1.0.0"),
            }]
        );
    }
}
