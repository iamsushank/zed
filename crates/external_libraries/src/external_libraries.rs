use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Context as _;
use collections::{HashMap, HashSet};
use editor::Editor;
use file_icons::FileIcons;
use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, ParentElement, Pixels,
    SharedString, Styled, Subscription, Task, TaskExt, WeakEntity, Window, div, transparent_black,
};
use project::Project;
use serde::Deserialize;
use settings_content::FolderIndicator;
use ui::{ListItem, ListItemSpacing, prelude::*};
use util::{ResultExt, command::new_command};
use workspace::{OpenOptions, OpenVisible, Workspace};

const REFRESH_DEBOUNCE: Duration = Duration::from_millis(500);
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
    Root {
        expanded: bool,
    },
    Section {
        key: PathBuf,
        title: SharedString,
        expanded: bool,
        depth: usize,
    },
    Entry {
        path: PathBuf,
        name: SharedString,
        depth: usize,
        is_directory: bool,
        expanded: bool,
        is_library: bool,
    },
    Placeholder {
        title: SharedString,
        icon_key: &'static str,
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
    has_project_root: bool,
    resolve_task: Task<()>,
    refresh_task: Task<()>,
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
            root_expanded: false,
            has_project_root: false,
            resolve_task: Task::ready(()),
            refresh_task: Task::ready(()),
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
            if !self.sections.is_empty() || self.has_project_root {
                self.sections.clear();
                self.has_project_root = false;
                cx.notify();
            }
            return;
        };
        if !self.has_project_root {
            self.has_project_root = true;
            cx.notify();
        }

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
        if !self.has_project_root || self.sections.is_empty() {
            return rows;
        }
        rows.push(Row::Root {
            expanded: self.root_expanded,
        });
        if self.root_expanded {
            for section in &self.sections {
                let mut depth = 1;
                if section.grouped {
                    let key = PathBuf::from(format!("section:{}", section.title));
                    let expanded = self.expanded.contains(&key);
                    rows.push(Row::Section {
                        key,
                        title: section.title.clone(),
                        expanded,
                        depth,
                    });
                    if !expanded {
                        continue;
                    }
                    depth = 2;
                }
                for library in &section.libraries {
                    self.push_entry(&mut rows, &library.path, &library.label, depth, true, true);
                }
            }
        }
        rows.push(Row::Placeholder {
            title: "Scratches".into(),
            icon_key: "scratches",
        });
        rows.push(Row::Placeholder {
            title: "Database Consoles".into(),
            icon_key: "console",
        });
        rows
    }

    fn push_entry(
        &self,
        rows: &mut Vec<Row>,
        path: &Path,
        name: &SharedString,
        depth: usize,
        is_directory: bool,
        is_library: bool,
    ) {
        let expanded = is_directory && self.expanded.contains(path);
        rows.push(Row::Entry {
            path: path.to_path_buf(),
            name: name.clone(),
            depth,
            is_directory,
            expanded,
            is_library,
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
                    false,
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

    pub fn row_count(&self) -> usize {
        self.visible_rows().len()
    }

    pub fn row_depths(&self, range: std::ops::Range<usize>) -> Vec<usize> {
        self.visible_rows()
            .iter()
            .skip(range.start)
            .take(range.len())
            .map(|row| match row {
                Row::Root { .. } => 0,
                Row::Section { depth, .. } | Row::Entry { depth, .. } => *depth,
                Row::Placeholder { .. } => 0,
            })
            .collect()
    }

    pub fn render_rows(
        &mut self,
        range: std::ops::Range<usize>,
        style: RowStyle,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let rows = self.visible_rows();
        range
            .filter_map(|index| {
                rows.get(index)
                    .map(|row| self.render_row(index, row, style, cx))
            })
            .collect()
    }

    fn render_row(
        &self,
        index: usize,
        row: &Row,
        style: RowStyle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (depth, label, is_directory, expanded, path) = match row {
            Row::Root { expanded } => (
                0,
                SharedString::from("External Libraries"),
                true,
                *expanded,
                PathBuf::from("External Libraries"),
            ),
            Row::Section {
                key,
                title,
                expanded,
                depth,
            } => (*depth, title.clone(), true, *expanded, key.clone()),
            Row::Entry {
                path,
                name,
                depth,
                is_directory,
                expanded,
                ..
            } => (*depth, name.clone(), *is_directory, *expanded, path.clone()),
            Row::Placeholder { title, .. } => {
                (0, title.clone(), true, false, PathBuf::from(title.as_ref()))
            }
        };

        let typed_icon_key = match row {
            Row::Root { .. } | Row::Section { .. } => Some("library"),
            Row::Entry {
                is_library: true,
                name,
                ..
            } => Some(if name.starts_with("< Go SDK") {
                "go"
            } else {
                "library"
            }),
            Row::Placeholder { icon_key, .. } => Some(*icon_key),
            Row::Entry { .. } => None,
        };
        let typed_icon =
            typed_icon_key.and_then(|key| FileIcons::get(cx).get_icon_for_type(key, cx));

        let mut indicators = if is_directory {
            FileIcons::get_folder_indicators(style.folder_indicator, expanded, &path, cx)
        } else {
            file_icons::FolderIndicators {
                chevron: None,
                icon: FileIcons::get_icon(&path, cx),
            }
        };
        if let Some(typed_icon) = typed_icon {
            if style.folder_indicator.shows_icon() {
                indicators.icon = Some(typed_icon);
            }
        }
        let reserves_chevron_slot = !is_directory
            && style.folder_indicator.shows_chevron()
            && style.folder_indicator.shows_icon();
        let icon_size = rems(16. / 15.);
        let row_icon = |path: SharedString, color: Color| {
            Icon::from_path(path)
                .size(IconSize::Custom(icon_size))
                .color(color)
        };
        let leading = match (indicators.chevron, indicators.icon) {
            (Some(chevron), Some(icon)) => Some(
                h_flex()
                    .gap(rems(4. / 15.))
                    .child(row_icon(chevron, Color::Placeholder))
                    .child(row_icon(icon, Color::Muted))
                    .into_any_element(),
            ),
            (Some(chevron), None) => Some(row_icon(chevron, Color::Placeholder).into_any_element()),
            (None, Some(icon)) if reserves_chevron_slot => Some(
                h_flex()
                    .gap(rems(4. / 15.))
                    .child(h_flex().size(icon_size).invisible().flex_none())
                    .child(row_icon(icon, Color::Muted))
                    .into_any_element(),
            ),
            (None, Some(icon)) => Some(row_icon(icon, Color::Muted).into_any_element()),
            (None, None) => None,
        };

        let click_row = match row {
            Row::Root { .. } => None,
            Row::Section { key, .. } => Some((key.clone(), false, true)),
            Row::Entry { path, .. } => Some((path.clone(), true, is_directory)),
            Row::Placeholder { .. } => Some((PathBuf::new(), false, true)),
        };

        div()
            .id(("external-library-row", index))
            .cursor_pointer()
            .rounded(px(4.))
            .border_1()
            .border_r_2()
            .border_color(transparent_black())
            .child(
                div().mx(-DynamicSpacing::Base06.rems(cx)).child(
                    ListItem::new(("external-library-item", index))
                        .indent_level(depth)
                        .indent_step_size(style.indent_size)
                        .spacing(style.spacing)
                        .selectable(false)
                        .when_some(leading, |this, leading| this.child(leading))
                        .child(
                            h_flex()
                                .h(rems(22. / 15.))
                                .child(Label::new(label).single_line()),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| match &click_row {
                            None => {
                                this.root_expanded = !this.root_expanded;
                                cx.notify();
                            }
                            Some((path, _, false)) => {
                                this.open_file(path.clone(), window, cx);
                            }
                            Some((path, load_directory, true)) => {
                                this.toggle_expanded(path.clone(), *load_directory, cx);
                            }
                        })),
                ),
            )
            .into_any_element()
    }
}

#[derive(Clone, Copy)]
pub struct RowStyle {
    pub indent_size: Pixels,
    pub spacing: ListItemSpacing,
    pub folder_indicator: FolderIndicator,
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
