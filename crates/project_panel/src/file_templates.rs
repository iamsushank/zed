//! File templates in the project panel: the New menu, the name dialog and the creation itself.
//! Everything goes through the project, so that it works in remote projects too.

use std::{path::Path, sync::Arc};

use anyhow::{Context as _, Result, bail};
use collections::HashSet;
use editor::{Editor, EditorEvent, MultiBufferOffset};
use file_icons::FileIcons;
use gpui::{
    App, AsyncWindowContext, ClickEvent, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, Render, Subscription, WeakEntity, Window, prelude::*,
};
use live_templates::{
    FileTemplate, FileTemplateStore, FileTemplateVariables, PackageStyle, PlannedFile,
    TemplateFragment,
};
use project::{Project, ProjectPath, Worktree, WorktreeId};
use ui::{ContextMenu, ContextMenuEntry, ListItem, ListItemSpacing, prelude::*};
use util::{ResultExt as _, rel_path::RelPath};
use workspace::{
    ModalView, OpenOptions, OpenVisible, Workspace, notifications::NotifyTaskExt as _,
};
use worktree::CreatedEntry;

use crate::{NewDirectory, NewFile, NewFromTemplate, ProjectPanel, undo::Change};

/// What the file template store keys a project's own templates by.
pub(crate) fn template_root(worktree: &Worktree) -> String {
    worktree.abs_path().to_string_lossy().into_owned()
}

/// The entries of the New menu. Building them must not touch the disk, so the kind of project is
/// told from the root entries the worktree already lists.
pub(crate) struct NewMenu {
    focus_handle: FocusHandle,
    templates: Vec<NewMenuTemplate>,
}

struct NewMenuTemplate {
    id: String,
    name: SharedString,
    icon: Option<SharedString>,
}

impl NewMenu {
    pub(crate) fn new(worktree: &Worktree, focus_handle: FocusHandle, cx: &App) -> Self {
        let root_entries = worktree
            .child_entries(RelPath::empty())
            .filter_map(|entry| {
                let name = entry.path.file_name()?;
                Some(if entry.is_dir() {
                    format!("{name}/")
                } else {
                    name.to_string()
                })
            })
            .collect::<HashSet<_>>();
        let project_type = live_templates::detect_project_type(&root_entries);
        let root = template_root(worktree);
        let templates = FileTemplateStore::try_global(cx)
            .map(|store| store.read(cx).templates(Some(&root)))
            .unwrap_or_default()
            .into_iter()
            .filter(|template| live_templates::offered_in_new_menu(template, project_type))
            .map(|template| {
                let sample = template.sample_file_name(template.kinds.first());
                NewMenuTemplate {
                    icon: FileIcons::get_icon(Path::new(&sample), cx),
                    name: template.name.into(),
                    id: template.id,
                }
            })
            .collect();
        Self {
            focus_handle,
            templates,
        }
    }

    pub(crate) fn populate(&self, menu: ContextMenu) -> ContextMenu {
        let mut menu = menu
            .context(self.focus_handle.clone())
            .action("File", Box::new(NewFile))
            .action("Directory", Box::new(NewDirectory));
        if !self.templates.is_empty() {
            menu = menu.separator();
        }
        for template in &self.templates {
            let focus_handle = self.focus_handle.clone();
            let action = NewFromTemplate {
                template: template.id.clone(),
            };
            let mut entry =
                ContextMenuEntry::new(template.name.clone()).handler(move |window, cx| {
                    window.focus(&focus_handle, cx);
                    window.dispatch_action(Box::new(action.clone()), cx);
                });
            if let Some(icon) = &template.icon {
                entry = entry.custom_icon_path(icon.clone());
            }
            menu = menu.item(entry);
        }
        menu.separator().action(
            "Edit File Templates…",
            Box::new(zed_actions::OpenSettingsPage {
                page: "File and Code Templates".into(),
                target: None,
            }),
        )
    }
}

/// Where the files of a new-file dialog go, and what it needs to fill them.
pub(crate) struct NewFileTarget {
    pub worktree_id: WorktreeId,
    pub directory: Arc<RelPath>,
    pub project: Entity<Project>,
    pub panel: WeakEntity<ProjectPanel>,
    pub workspace: WeakEntity<Workspace>,
}

pub(crate) struct NewFileDialog {
    template: FileTemplate,
    target: Arc<NewFileTarget>,
    includes: Arc<Vec<TemplateFragment>>,
    code_templates: Arc<Vec<TemplateFragment>>,
    name_editor: Entity<Editor>,
    selected_kind: usize,
    error: Option<SharedString>,
    is_creating: bool,
    _name_edited: Subscription,
}

impl NewFileDialog {
    pub(crate) fn new(
        template: FileTemplate,
        target: NewFileTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let root = target
            .project
            .read(cx)
            .worktree_for_id(target.worktree_id, cx)
            .map(|worktree| template_root(worktree.read(cx)));
        let (includes, code_templates) = FileTemplateStore::try_global(cx)
            .map(|store| {
                let store = store.read(cx);
                (
                    store.includes(root.as_deref()),
                    store.code_templates(root.as_deref()),
                )
            })
            .unwrap_or_default();
        let name_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            let placeholder = match template.extension.as_str() {
                "" => "File name with extension".to_string(),
                extension => format!("Name (.{extension})"),
            };
            editor.set_placeholder_text(&placeholder, window, cx);
            if !template.default_name.is_empty() {
                editor.set_text(template.default_name.clone(), window, cx);
                editor.select_all(&editor::actions::SelectAll, window, cx);
            }
            editor
        });
        let name_edited = cx.subscribe(&name_editor, |this: &mut Self, _, event, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.error = None;
                cx.notify();
            }
        });
        Self {
            template,
            target: Arc::new(target),
            includes: Arc::new(includes),
            code_templates: Arc::new(code_templates),
            name_editor,
            selected_kind: 0,
            error: None,
            is_creating: false,
            _name_edited: name_edited,
        }
    }

    fn plan(&self, cx: &App) -> Option<PlannedFile> {
        live_templates::plan_file(
            &self.template,
            self.template.kinds.get(self.selected_kind),
            &self.name_editor.read(cx).text(cx),
        )
    }

    fn move_selection(&mut self, is_forward: bool, cx: &mut Context<Self>) {
        let count = self.template.kinds.len();
        // A single kind has no list, so the key stays with the name field.
        if count < 2 {
            return;
        }
        let step = if is_forward { 1 } else { count - 1 };
        self.selected_kind = (self.selected_kind + step) % count;
        self.error = None;
        cx.stop_propagation();
        cx.notify();
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(window, cx);
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_creating {
            return;
        }
        let Some(plan) = self.plan(cx) else {
            let is_empty = self.name_editor.read(cx).text(cx).trim().is_empty();
            self.error = Some(if is_empty {
                "Enter a name".into()
            } else {
                "Invalid name".into()
            });
            cx.notify();
            return;
        };
        self.is_creating = true;
        self.error = None;
        self.name_editor
            .update(cx, |editor, _| editor.set_read_only(true));
        cx.notify();

        let request = NewFileRequest {
            template: self.template.clone(),
            kind_index: self.selected_kind,
            plan,
            target: self.target.clone(),
            includes: self.includes.clone(),
            code_templates: self.code_templates.clone(),
        };
        cx.spawn_in(window, async move |this, cx| {
            match create_file(&request, &this, cx).await {
                Ok(Some(created)) => {
                    this.update(cx, |_, cx| cx.emit(DismissEvent)).log_err();
                    let workspace = request.target.workspace.clone();
                    cx.update(|window, cx| {
                        window
                            .spawn(cx, async move |cx| {
                                show_created_file(request.target.clone(), created, cx).await
                            })
                            .detach_and_notify_err(workspace, window, cx);
                    })
                    .log_err();
                }
                Ok(None) => {}
                Err(error) => {
                    this.update(cx, |this, cx| {
                        this.is_creating = false;
                        this.error = Some(format!("{error:#}").into());
                        this.name_editor
                            .update(cx, |editor, _| editor.set_read_only(false));
                        cx.notify();
                    })
                    .log_err();
                }
            }
        })
        .detach();
    }

    fn hint(&self, cx: &App) -> String {
        let plan = self.plan(cx);
        let mut segments = self
            .target
            .directory
            .components()
            .map(str::to_string)
            .collect::<Vec<_>>();
        let Some(plan) = plan else {
            return if segments.is_empty() {
                "/".to_string()
            } else {
                segments.join("/")
            };
        };
        segments.extend(plan.directories);
        // Only the JVM package follows from the path alone. The others need files read, which
        // waits until the file is created.
        let package = (self.template.package_style == Some(PackageStyle::Jvm))
            .then(|| {
                let directory = segments.iter().map(String::as_str).collect::<Vec<_>>();
                live_templates::infer_jvm_package(&directory)
            })
            .filter(|package| !package.is_empty());
        segments.push(plan.file_name);
        let path = segments.join("/");
        match package {
            Some(package) => format!("{path} · package {package}"),
            None => path,
        }
    }
}

struct NewFileRequest {
    template: FileTemplate,
    kind_index: usize,
    plan: PlannedFile,
    target: Arc<NewFileTarget>,
    includes: Arc<Vec<TemplateFragment>>,
    code_templates: Arc<Vec<TemplateFragment>>,
}

struct CreatedFile {
    project_path: ProjectPath,
    entry: CreatedEntry,
    /// What undoing the creation reverts, outermost directory first.
    changes: Vec<Change>,
    caret: usize,
}

/// Returns `None` when the dialog was closed before anything was written.
async fn create_file(
    request: &NewFileRequest,
    dialog: &WeakEntity<NewFileDialog>,
    cx: &mut AsyncWindowContext,
) -> Result<Option<CreatedFile>> {
    let NewFileTarget {
        worktree_id,
        directory,
        project,
        ..
    } = request.target.as_ref();
    let worktree_id = *worktree_id;
    let file_name = &request.plan.file_name;

    let mut target_directory = directory.clone();
    for part in &request.plan.directories {
        target_directory = target_directory
            .join(RelPath::from_unix_str(part)?)
            .into_arc();
    }
    let path = target_directory
        .join(RelPath::from_unix_str(file_name)?)
        .into_arc();

    let worktree = project
        .read_with(cx, |project, cx| project.worktree_for_id(worktree_id, cx))
        .context("The folder is no longer part of the project")?;
    let (is_listed, abs_path, root_name) = worktree.read_with(cx, |worktree, _| {
        (
            worktree.entry_for_path(&path).is_some(),
            worktree.absolutize(&path),
            worktree.root_name_str().to_string(),
        )
    });
    // The worktree does not list every file, such as those in ignored directories not yet read.
    let on_disk = project
        .read_with(cx, |project, cx| {
            project.resolve_abs_path(&abs_path.to_string_lossy(), cx)
        })
        .await;
    if is_listed || on_disk.is_some() {
        bail!("A file or folder named '{file_name}' already exists");
    }

    let kind = request.template.kinds.get(request.kind_index);
    let mut body = kind.map(|kind| kind.body.clone()).unwrap_or_default();
    let segments = target_directory.components().collect::<Vec<_>>();
    let package = match request.template.package_style {
        None => String::new(),
        Some(PackageStyle::Jvm) => live_templates::infer_jvm_package(&segments),
        Some(PackageStyle::Go) => {
            let sibling_package =
                sibling_go_package(project, &worktree, &target_directory, cx).await;
            live_templates::infer_go_package(&root_name, &segments, sibling_package.as_deref())
        }
        Some(PackageStyle::Php) => php_namespace(project, &worktree, &target_directory, cx).await,
        Some(PackageStyle::Csharp) => {
            let (namespace, is_file_scoped) =
                csharp_namespace(project, &worktree, &target_directory, cx).await;
            if !namespace.is_empty() && !is_file_scoped {
                body = live_templates::block_scoped_namespace(&body);
            }
            namespace
        }
    };

    let user = util::paths::home_dir()
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let rendered = live_templates::render_file_template(
        &body,
        &FileTemplateVariables {
            name: &request.plan.name,
            file_name,
            package: &package,
            project_name: &root_name,
            user: &user,
            now: chrono::Local::now().fixed_offset(),
        },
        &|name| live_templates::find_fragment(&request.includes, &request.code_templates, name),
    );

    if dialog.upgrade().is_none() {
        return Ok(None);
    }
    let project_path = ProjectPath {
        worktree_id,
        path: path.clone(),
    };
    let missing_directories = worktree.read_with(cx, |worktree, _| {
        crate::undo::missing_parent_dirs(worktree, worktree_id, &path)
    });
    let entry = worktree
        .update(cx, |worktree, cx| {
            worktree.create_entry(path, false, Some(rendered.text.into_bytes()), cx)
        })
        .await?;
    let changes = missing_directories
        .into_iter()
        .rev()
        .map(Change::DirCreated)
        .chain([Change::Created(project_path.clone())])
        .collect();
    Ok(Some(CreatedFile {
        project_path,
        entry,
        changes,
        caret: rendered.caret,
    }))
}

/// Selects the new file in the panel, records it for undo and opens it with the caret in place.
async fn show_created_file(
    target: Arc<NewFileTarget>,
    created: CreatedFile,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let CreatedFile {
        project_path,
        entry,
        changes,
        caret,
    } = created;
    let open = match entry {
        CreatedEntry::Included(entry) => {
            target.panel.update_in(cx, |panel, window, cx| {
                panel.show_created_entry(project_path.worktree_id, entry.id, changes, window, cx);
            })?;
            target.workspace.update_in(cx, |workspace, window, cx| {
                workspace.open_path(project_path, None, true, window, cx)
            })?
        }
        CreatedEntry::Excluded { abs_path } => {
            target.workspace.update_in(cx, |workspace, window, cx| {
                workspace.open_abs_path(
                    abs_path,
                    OpenOptions {
                        visible: Some(OpenVisible::All),
                        ..OpenOptions::default()
                    },
                    window,
                    cx,
                )
            })?
        }
    };
    let item = open.await?;
    cx.update(|window, cx| {
        // Not every file opens in an editor, notebooks for one.
        let Some(editor) = item.act_as::<Editor>(cx) else {
            return;
        };
        editor.update(cx, |editor, cx| {
            let length = editor.buffer().read(cx).snapshot(cx).len();
            let caret = MultiBufferOffset(caret).min(length);
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([caret..caret]);
            });
        });
    })
}

/// The text of a project file, if there is one that can be read.
async fn project_file_text(
    project: &Entity<Project>,
    project_path: ProjectPath,
    cx: &mut AsyncWindowContext,
) -> Option<String> {
    let buffer = project
        .update(cx, |project, cx| project.open_buffer(project_path, cx))
        .await
        .log_err()?;
    Some(buffer.read_with(cx, |buffer, _| buffer.text()))
}

/// The package declared by a Go file of the directory, preferring one that is not a test.
async fn sibling_go_package(
    project: &Entity<Project>,
    worktree: &Entity<Worktree>,
    directory: &RelPath,
    cx: &mut AsyncWindowContext,
) -> Option<String> {
    let project_path = worktree.read_with(cx, |worktree, _| {
        let go_files = worktree
            .child_entries(directory)
            .filter(|entry| {
                entry.is_file()
                    && entry
                        .path
                        .file_name()
                        .is_some_and(|name| name.ends_with(".go"))
            })
            .collect::<Vec<_>>();
        let is_test = |entry: &&project::Entry| {
            entry
                .path
                .file_name()
                .is_some_and(|name| name.ends_with("_test.go"))
        };
        go_files
            .iter()
            .find(|entry| !is_test(entry))
            .or_else(|| go_files.first())
            .map(|entry| ProjectPath {
                worktree_id: worktree.id(),
                path: entry.path.clone(),
            })
    })?;
    let source = project_file_text(project, project_path, cx).await?;
    live_templates::go_package_of(&source)
}

/// The nearest directory, from `directory` up to the root, with a file that `matches`, together
/// with that file.
fn nearest_file<'a>(
    worktree: &Worktree,
    directory: &'a RelPath,
    matches: impl Fn(&str) -> bool,
) -> Option<(&'a RelPath, Arc<RelPath>)> {
    directory.ancestors().find_map(|ancestor| {
        let entry = worktree
            .child_entries(ancestor)
            .find(|entry| entry.is_file() && entry.path.file_name().is_some_and(&matches))?;
        Some((ancestor, entry.path.clone()))
    })
}

/// The path of `directory` below `ancestor`.
fn segments_below<'a>(directory: &'a RelPath, ancestor: &RelPath) -> Vec<&'a str> {
    directory
        .components()
        .skip(ancestor.components().count())
        .collect()
}

async fn php_namespace(
    project: &Entity<Project>,
    worktree: &Entity<Worktree>,
    directory: &RelPath,
    cx: &mut AsyncWindowContext,
) -> String {
    let composer = worktree.read_with(cx, |worktree, _| {
        let (folder, path) = nearest_file(worktree, directory, |name| name == "composer.json")?;
        let project_path = ProjectPath {
            worktree_id: worktree.id(),
            path,
        };
        Some((folder, project_path))
    });
    let Some((folder, project_path)) = composer else {
        return String::new();
    };
    let Some(text) = project_file_text(project, project_path, cx).await else {
        return String::new();
    };
    live_templates::infer_php_namespace(
        &segments_below(directory, folder),
        &live_templates::composer_psr4(&text),
    )
}

/// The namespace of the directory and whether it may be file-scoped.
async fn csharp_namespace(
    project: &Entity<Project>,
    worktree: &Entity<Worktree>,
    directory: &RelPath,
    cx: &mut AsyncWindowContext,
) -> (String, bool) {
    let project_file = worktree.read_with(cx, |worktree, _| {
        let (folder, path) = nearest_file(worktree, directory, |name| {
            name.to_ascii_lowercase().ends_with(".csproj")
        })?;
        let project_path = ProjectPath {
            worktree_id: worktree.id(),
            path,
        };
        Some((folder, project_path))
    });
    let Some((folder, project_path)) = project_file else {
        return (String::new(), true);
    };
    let file_name = project_path
        .path
        .file_name()
        .unwrap_or_default()
        .to_string();
    let text = project_file_text(project, project_path, cx)
        .await
        .unwrap_or_default();
    let root_namespace = live_templates::csproj_root_namespace(&text, &file_name);
    (
        live_templates::infer_csharp_namespace(&segments_below(directory, folder), &root_namespace),
        live_templates::csproj_file_scoped(&text),
    )
}

impl EventEmitter<DismissEvent> for NewFileDialog {}

impl ModalView for NewFileDialog {}

impl Focusable for NewFileDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name_editor.focus_handle(cx)
    }
}

impl Render for NewFileDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let border_color = if self.error.is_some() {
            cx.theme().status().error
        } else {
            colors.border_focused
        };
        let hint = match &self.error {
            Some(error) => Label::new(error.clone())
                .size(LabelSize::XSmall)
                .color(Color::Error),
            None => Label::new(self.hint(cx))
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        };
        let kinds = (self.template.kinds.len() > 1).then(|| {
            v_flex().children(self.template.kinds.iter().enumerate().map(|(index, kind)| {
                ListItem::new(("new-file-kind", index))
                    .inset(true)
                    .spacing(ListItemSpacing::Sparse)
                    .toggle_state(index == self.selected_kind)
                    .child(Label::new(kind.label.clone()).size(LabelSize::Small))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.selected_kind = index;
                        this.error = None;
                        window.focus(&this.name_editor.focus_handle(cx), cx);
                        if event.click_count() > 1 {
                            this.submit(window, cx);
                        }
                        cx.notify();
                    }))
            }))
        });

        v_flex()
            .key_context("NewFileDialog")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .capture_action(cx.listener(|this, _: &zed_actions::editor::MoveUp, _, cx| {
                this.move_selection(false, cx)
            }))
            .capture_action(
                cx.listener(|this, _: &zed_actions::editor::MoveDown, _, cx| {
                    this.move_selection(true, cx)
                }),
            )
            .capture_action(
                cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.move_selection(false, cx)),
            )
            .capture_action(
                cx.listener(|this, _: &menu::SelectNext, _, cx| this.move_selection(true, cx)),
            )
            .elevation_2(cx)
            .w(rems(24.))
            .p_2()
            .gap_1p5()
            .child(
                Label::new(format!("New {}", self.template.name))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                div()
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(border_color)
                    .bg(colors.editor_background)
                    .child(self.name_editor.clone()),
            )
            .children(kinds)
            .child(hint)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NewElement, project_panel_tests::select_path};
    use fs::{FakeFs, Fs as _};
    use gpui::{TestAppContext, VisualTestContext};
    use serde_json::json;
    use std::path::Path;
    use workspace::{AppState, MultiWorkspace};

    async fn set_up(
        tree: serde_json::Value,
        cx: &mut TestAppContext,
    ) -> (
        Arc<FakeFs>,
        Entity<Workspace>,
        Entity<ProjectPanel>,
        &mut VisualTestContext,
    ) {
        let fs = FakeFs::new(cx.executor());
        cx.update(|cx| {
            let app_state = AppState::test(cx);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            crate::init(cx);
            workspace::init(app_state, cx);
            live_templates::init(fs.clone(), cx);
        });
        fs.insert_tree("/root", tree).await;
        let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
        let window =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            let panel = ProjectPanel::new(workspace, window, cx);
            workspace.add_panel(panel.clone(), window, cx);
            workspace.focus_panel::<ProjectPanel>(window, cx);
            panel
        });
        cx.run_until_parked();
        (fs, workspace, panel, cx)
    }

    fn dialog(
        workspace: &Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) -> Option<Entity<NewFileDialog>> {
        workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<NewFileDialog>(cx)
        })
    }

    fn start(template: &str, cx: &mut VisualTestContext) {
        cx.dispatch_action(NewFromTemplate {
            template: template.to_string(),
        });
        cx.run_until_parked();
    }

    fn enter(name: &str, cx: &mut VisualTestContext) {
        cx.simulate_input(name);
        cx.dispatch_action(menu::Confirm);
        cx.run_until_parked();
    }

    fn active_text_and_caret(
        workspace: &Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) -> (String, usize) {
        workspace.update_in(cx, |workspace, _, cx| {
            let editor = workspace.active_item_as::<Editor>(cx).unwrap();
            editor.update(cx, |editor, cx| {
                let selection = editor
                    .selections
                    .newest::<MultiBufferOffset>(&editor.display_snapshot(cx));
                (editor.text(cx), selection.head().0)
            })
        })
    }

    #[gpui::test]
    async fn test_creating_a_file_from_the_menu_action(cx: &mut TestAppContext) {
        let (fs, workspace, panel, cx) = set_up(json!({ "src": {} }), cx).await;
        select_path(&panel, "root/src", cx);
        start("java", cx);
        assert!(dialog(&workspace, cx).is_some());
        enter("com.acme.Foo", cx);

        assert!(dialog(&workspace, cx).is_none());
        let expected = "package com.acme;\n\npublic class Foo {\n    \n}\n";
        let path = Path::new("/root/src/com/acme/Foo.java");
        assert_eq!(fs.load(path).await.unwrap(), expected);
        let (text, caret) = active_text_and_caret(&workspace, cx);
        assert_eq!(text, expected);
        assert_eq!(
            &text[..caret],
            "package com.acme;\n\npublic class Foo {\n    "
        );
        workspace.read_with(cx, |workspace, cx| {
            let project = workspace.project().read(cx);
            let selection = panel.read(cx).selection.unwrap();
            let worktree = project.worktree_for_entry(selection.entry_id, cx).unwrap();
            let entry = worktree.read(cx).entry_for_id(selection.entry_id).unwrap();
            assert_eq!(entry.path.as_unix_str(), "src/com/acme/Foo.java");
        });

        // Undoing removes the file and the directories made for it.
        panel.update_in(cx, |panel, window, cx| {
            window.focus(&panel.focus_handle, cx);
        });
        cx.dispatch_action(crate::Undo);
        cx.run_until_parked();
        if cx.has_pending_prompt() {
            cx.simulate_prompt_answer("Trash");
            cx.run_until_parked();
        }
        assert!(!fs.is_file(path).await);
        assert!(!fs.is_dir(Path::new("/root/src/com")).await);
        assert!(fs.is_dir(Path::new("/root/src")).await);
    }

    #[gpui::test]
    async fn test_the_new_popup_creates_from_the_chosen_template(cx: &mut TestAppContext) {
        let (fs, workspace, panel, cx) = set_up(json!({ "src": {} }), cx).await;
        select_path(&panel, "root/src", cx);
        cx.dispatch_action(NewElement);
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| assert!(panel.context_menu.is_some()));

        // File, Directory, then the templates.
        cx.dispatch_action(menu::SelectFirst);
        cx.dispatch_action(menu::SelectNext);
        cx.dispatch_action(menu::SelectNext);
        cx.dispatch_action(menu::Confirm);
        cx.run_until_parked();
        assert!(dialog(&workspace, cx).is_some());

        enter("Shape", cx);
        // The first kind of a Rust file is an empty module.
        assert_eq!(
            fs.load(Path::new("/root/src/shape.rs")).await.unwrap(),
            "\n"
        );
    }

    #[gpui::test]
    async fn test_the_new_menu_follows_the_kind_of_project(cx: &mut TestAppContext) {
        let (_fs, _workspace, panel, cx) = set_up(json!({ "Cargo.toml": "" }), cx).await;
        let templates = panel.update(cx, |panel, cx| {
            let worktree = panel.project.read(cx).visible_worktrees(cx).next().unwrap();
            NewMenu::new(worktree.read(cx), panel.focus_handle.clone(), cx)
                .templates
                .iter()
                .map(|template| template.id.clone())
                .collect::<Vec<_>>()
        });
        let offers = |id: &str| templates.iter().any(|template| template == id);
        assert!(offers("rust") && offers("typescript"), "{templates:?}");
        assert!(!offers("java") && !offers("file"), "{templates:?}");
    }

    #[gpui::test]
    async fn test_arrows_switch_the_kind_and_existing_files_are_kept(cx: &mut TestAppContext) {
        let (fs, workspace, panel, cx) = set_up(json!({ "src": { "shape.rs": "kept" } }), cx).await;
        select_path(&panel, "root/src/shape.rs", cx);
        start("rust", cx);
        enter("Shape", cx);

        let open_dialog = dialog(&workspace, cx).unwrap();
        open_dialog.read_with(cx, |dialog, _| {
            assert_eq!(
                dialog.error.as_deref(),
                Some("A file or folder named 'shape.rs' already exists")
            );
        });
        assert_eq!(
            fs.load(Path::new("/root/src/shape.rs")).await.unwrap(),
            "kept"
        );

        cx.dispatch_action(zed_actions::editor::MoveDown);
        open_dialog.read_with(cx, |dialog, _| {
            assert_eq!(dialog.selected_kind, 1);
            assert_eq!(dialog.error, None);
        });
        cx.dispatch_action(zed_actions::editor::MoveUp);
        cx.dispatch_action(zed_actions::editor::MoveUp);
        open_dialog.read_with(cx, |dialog, _| assert_eq!(dialog.selected_kind, 2));
        cx.dispatch_action(zed_actions::editor::MoveDown);
        cx.dispatch_action(zed_actions::editor::MoveDown);

        cx.dispatch_action(editor::actions::SelectAll);
        enter("../outside", cx);
        open_dialog.read_with(cx, |dialog, _| {
            assert_eq!(dialog.error.as_deref(), Some("Invalid name"));
        });

        cx.dispatch_action(editor::actions::SelectAll);
        enter("Circle", cx);
        assert!(dialog(&workspace, cx).is_none());
        assert_eq!(
            fs.load(Path::new("/root/src/circle.rs")).await.unwrap(),
            "pub struct circle {\n    \n}\n"
        );

        panel.update_in(cx, |panel, window, cx| {
            window.focus(&panel.focus_handle, cx);
        });
        start("rust", cx);
        assert!(dialog(&workspace, cx).is_some());
        cx.dispatch_action(menu::Cancel);
        cx.run_until_parked();
        assert!(dialog(&workspace, cx).is_none());
    }

    #[gpui::test]
    async fn test_packages_are_read_from_the_project(cx: &mut TestAppContext) {
        let (fs, _workspace, panel, cx) = set_up(
            json!({
                "composer.json": r#"{"autoload": {"psr-4": {"App\\": "web/"}}}"#,
                "web": {},
                "go": { "a_test.go": "package other_test\n", "b.go": "package store\n" },
                "shop": {
                    "Shop.csproj": "<TargetFramework>net48</TargetFramework>",
                    "Models": {},
                },
            }),
            cx,
        )
        .await;

        for (directory, template, name, file, expected) in [
            (
                "root/go",
                "go",
                "Cache",
                "/root/go/cache.go",
                "package store\n\n\n",
            ),
            (
                "root/web",
                "php-class",
                "http/user",
                "/root/web/http/User.php",
                "<?php\n\nnamespace App\\http;\n\nclass User\n{\n    \n}\n",
            ),
            (
                "root/shop/Models",
                "csharp",
                "Order",
                "/root/shop/Models/Order.cs",
                "namespace Shop.Models\n{\n    public class Order\n    {\n        \n    }\n}\n",
            ),
        ] {
            panel.update_in(cx, |panel, window, cx| {
                window.focus(&panel.focus_handle, cx);
            });
            select_path(&panel, directory, cx);
            start(template, cx);
            enter(name, cx);
            assert_eq!(fs.load(Path::new(file)).await.unwrap(), expected, "{file}");
        }
    }
}
