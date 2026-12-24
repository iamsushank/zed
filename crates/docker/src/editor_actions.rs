//! Running Dockerfiles and Compose files from the editor: the gutter and the command palette.

use crate::client::ComposeOperation;
use crate::container_files::{
    COMPOSE_SCAN_LIMIT, ContainerFileKind, FileTarget, container_file_kind, file_targets,
    image_tag, is_dockerfile, is_yaml_file,
};
use crate::docker_tree::open_connection_dialog;
use crate::operations::Operations;
use crate::store::DockerStore;
use crate::{
    AddConnection, BuildImage, ComposeDown, ComposeLogs, ComposeStop, ComposeUp, PullImage,
    RunDockerfile, preferred_connection, unsupported_reason,
};
use editor::{Addon, Editor, EditorEvent, GutterRunButton};
use gpui::{Entity, Subscription, Task, WeakEntity};
use language::Point;
use project::trusted_worktrees::TrustedWorktrees;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use ui::{ContextMenu, ContextMenuEntry, prelude::*};
use util::ResultExt as _;
use workspace::{
    Workspace,
    notifications::{NotificationId, simple_message_notification::MessageNotification},
};

const EDIT_DEBOUNCE: Duration = Duration::from_millis(250);
/// Nobody writes a Dockerfile or a Compose file this long by hand.
const MAX_FILE_LENGTH: usize = 1024 * 1024;

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &AddConnection, window, cx| {
        let handle = workspace.weak_handle();
        window.defer(cx, move |window, cx| {
            open_connection_dialog(&handle, window, cx)
        });
    });
    workspace.register_action(|workspace, _: &PullImage, window, cx| {
        if let Some(operations) = operations(workspace, cx) {
            window.defer(cx, move |window, cx| operations.pull_dialog(window, cx));
        }
    });
    workspace.register_action(|workspace, _: &ComposeUp, window, cx| {
        run_compose(workspace, ComposeOperation::Up, window, cx);
    });
    workspace.register_action(|workspace, _: &ComposeStop, window, cx| {
        run_compose(workspace, ComposeOperation::Stop, window, cx);
    });
    workspace.register_action(|workspace, _: &ComposeDown, window, cx| {
        run_compose(workspace, ComposeOperation::Down, window, cx);
    });
    workspace.register_action(|workspace, _: &ComposeLogs, window, cx| {
        run_compose(workspace, ComposeOperation::Logs, window, cx);
    });
    workspace.register_action(|workspace, _: &BuildImage, window, cx| {
        if let Some((file, operations)) =
            file_and_operations(workspace, ContainerFileKind::Dockerfile, cx)
        {
            let tag = image_tag(&file);
            operations.build(file, tag, None, window, cx);
        }
    });
    workspace.register_action(|workspace, _: &RunDockerfile, window, cx| {
        if let Some((file, operations)) =
            file_and_operations(workspace, ContainerFileKind::Dockerfile, cx)
        {
            let tag = image_tag(&file);
            operations.build_and_run(file, tag, window, cx);
        }
    });
}

struct DockerNotification;

fn notify(workspace: &mut Workspace, message: &'static str, cx: &mut Context<Workspace>) {
    workspace.show_notification(NotificationId::unique::<DockerNotification>(), cx, |cx| {
        cx.new(|cx| MessageNotification::new(message, cx))
    });
}

/// Operations on the preferred connection, or a notification why there are none.
fn operations(workspace: &mut Workspace, cx: &mut Context<Workspace>) -> Option<Operations> {
    let project = workspace.project().clone();
    if let Some(reason) = unsupported_reason(project.read(cx), cx) {
        notify(workspace, reason, cx);
        return None;
    }
    let connection = preferred_connection(cx).name;
    Some(Operations {
        store: cx.new(|cx| DockerStore::new(project, cx)),
        workspace: workspace.weak_handle(),
        connection,
    })
}

fn file_and_operations(
    workspace: &mut Workspace,
    kind: ContainerFileKind,
    cx: &mut Context<Workspace>,
) -> Option<(PathBuf, Operations)> {
    let file = workspace
        .active_item_as::<Editor>(cx)
        .and_then(|editor| container_file(editor.read(cx), cx))
        .filter(|(_, file_kind)| *file_kind == kind);
    let Some((file, _)) = file else {
        let message = match kind {
            ContainerFileKind::Dockerfile => "Open a Dockerfile in the editor first.",
            ContainerFileKind::Compose => "Open a Compose file in the editor first.",
        };
        notify(workspace, message, cx);
        return None;
    };
    Some((file, operations(workspace, cx)?))
}

fn run_compose(
    workspace: &mut Workspace,
    operation: ComposeOperation,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some((file, operations)) = file_and_operations(workspace, ContainerFileKind::Compose, cx)
    {
        operations.compose_file(file, None, operation, window, cx);
    }
}

fn local_path(editor: &Editor, cx: &App) -> Option<PathBuf> {
    let buffer = editor.buffer().read(cx).as_singleton()?;
    let file = buffer.read(cx).file()?.as_local()?;
    let path = file.abs_path(cx);
    (is_dockerfile(&path) || is_yaml_file(&path)).then_some(path)
}

fn container_file(editor: &Editor, cx: &App) -> Option<(PathBuf, ContainerFileKind)> {
    let path = local_path(editor, cx)?;
    let snapshot = editor.buffer().read(cx).as_singleton()?.read(cx).snapshot();
    let end = snapshot.clip_offset(COMPOSE_SCAN_LIMIT.min(snapshot.len()), language::Bias::Left);
    let prefix: String = snapshot.text_for_range(0..end).collect();
    let kind = container_file_kind(&path, &prefix)?;
    Some((path, kind))
}

/// Keeps the run buttons of an editor current.
struct ContainerFileAddon {
    update: Option<Task<()>>,
    /// Whether the run buttons of the editor are from here; other files have those of others.
    has_buttons: bool,
    _trust_subscription: Option<Subscription>,
}

impl Addon for ContainerFileAddon {
    fn to_any(&self) -> &dyn std::any::Any {
        self
    }

    fn to_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

pub(crate) fn observe_editor(
    editor: &mut Editor,
    window: Option<&mut Window>,
    cx: &mut Context<Editor>,
) {
    if window.is_none()
        || !editor.mode().is_full()
        || editor.project().is_none()
        || editor.buffer().read(cx).as_singleton().is_none()
    {
        return;
    }
    let trust_subscription = TrustedWorktrees::try_get_global(cx).map(|trusted_worktrees| {
        cx.subscribe(&trusted_worktrees, |editor, _, _, cx| {
            schedule_update(editor, Duration::ZERO, cx);
        })
    });
    editor.register_addon(ContainerFileAddon {
        update: None,
        has_buttons: false,
        _trust_subscription: trust_subscription,
    });
    cx.subscribe(&cx.entity(), |editor, _, event: &EditorEvent, cx| {
        match event {
            EditorEvent::BufferEdited => schedule_update(editor, EDIT_DEBOUNCE, cx),
            // The file may have a new name.
            EditorEvent::Saved | EditorEvent::TitleChanged => {
                schedule_update(editor, Duration::ZERO, cx)
            }
            _ => {}
        }
    })
    .detach();
    schedule_update(editor, Duration::ZERO, cx);
}

fn is_supported(editor: &Editor, cx: &App) -> bool {
    editor
        .project()
        .is_some_and(|project| unsupported_reason(project.read(cx), cx).is_none())
}

fn schedule_update(editor: &mut Editor, delay: Duration, cx: &mut Context<Editor>) {
    if local_path(editor, cx).is_none() || !is_supported(editor, cx) {
        if let Some(addon) = editor.addon_mut::<ContainerFileAddon>() {
            addon.update = None;
        }
        set_buttons(editor, Vec::new(), cx);
        return;
    }
    let update = cx.spawn(async move |editor, cx| {
        if !delay.is_zero() {
            cx.background_executor().timer(delay).await;
        }
        let input = editor
            .read_with(cx, |editor, cx| {
                let snapshot = editor.buffer().read(cx).snapshot(cx);
                let is_short = snapshot.len().0 <= MAX_FILE_LENGTH;
                is_short.then_some((local_path(editor, cx)?, snapshot))
            })
            .ok()
            .flatten();
        let Some((path, snapshot)) = input else {
            return;
        };
        let targets = cx
            .background_spawn(async move {
                file_targets(&path, &snapshot.text())
                    .into_iter()
                    .map(|(line, target)| (snapshot.anchor_before(Point::new(line, 0)), target))
                    .collect::<Vec<_>>()
            })
            .await;
        editor
            .update(cx, |editor, cx| {
                let weak_editor = cx.weak_entity();
                let buttons = targets
                    .into_iter()
                    .map(|(position, target)| GutterRunButton {
                        position,
                        status: None,
                        tooltip: tooltip(&target).into(),
                        on_click: {
                            let editor = weak_editor.clone();
                            Rc::new(move |window, cx| {
                                editor
                                    .update(cx, |editor, cx| {
                                        deploy_menu(editor, &target, window, cx)
                                    })
                                    .log_err();
                            })
                        },
                    })
                    .collect();
                set_buttons(editor, buttons, cx);
            })
            .ok();
    });
    if let Some(addon) = editor.addon_mut::<ContainerFileAddon>() {
        addon.update = Some(update);
    }
}

fn set_buttons(editor: &mut Editor, buttons: Vec<GutterRunButton>, cx: &mut Context<Editor>) {
    let has_buttons = !buttons.is_empty();
    let Some(addon) = editor.addon_mut::<ContainerFileAddon>() else {
        return;
    };
    let had_buttons = std::mem::replace(&mut addon.has_buttons, has_buttons);
    if has_buttons || had_buttons {
        editor.set_gutter_run_buttons(buttons, cx);
    }
}

fn tooltip(target: &FileTarget) -> String {
    match target {
        FileTarget::Build {
            stage: Some(stage),
            last: false,
        } => format!("Build Stage “{stage}”"),
        FileTarget::Build { .. } => "Build or Run Dockerfile".to_owned(),
        FileTarget::ComposeAll => "Run All Services".to_owned(),
        FileTarget::ComposeService(service) => format!("Run Service “{service}”"),
    }
}

fn deploy_menu(
    editor: &mut Editor,
    target: &FileTarget,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let Some(path) = local_path(editor, cx) else {
        return;
    };
    let Some(workspace) = editor.workspace() else {
        return;
    };
    let menu = target_menu(target.clone(), path, workspace.downgrade(), window, cx);
    editor.deploy_mouse_context_menu(window.mouse_position(), menu, window, cx);
}

fn target_menu(
    target: FileTarget,
    path: PathBuf,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    let entry = move |label: String, run: Rc<dyn Fn(&Operations, &Path, &mut Window, &mut App)>| {
        let workspace = workspace.clone();
        let path = path.clone();
        ContextMenuEntry::new(label).handler(move |window, cx| {
            let operations = workspace
                .update(cx, |workspace, cx| operations(workspace, cx))
                .ok()
                .flatten();
            if let Some(operations) = operations {
                run(&operations, &path, window, cx);
            }
        })
    };
    ContextMenu::build(window, cx, move |menu, _, _| match target {
        FileTarget::Build { stage, last } => {
            let menu = if last {
                menu.item(entry(
                    "Build Image and Run…".to_owned(),
                    Rc::new(|operations, path, window, cx| {
                        operations.build_and_run(path.to_path_buf(), image_tag(path), window, cx)
                    }),
                ))
                .item(entry(
                    "Build Image".to_owned(),
                    Rc::new(|operations, path, window, cx| {
                        operations.build(path.to_path_buf(), image_tag(path), None, window, cx)
                    }),
                ))
            } else {
                menu
            };
            match stage {
                Some(stage) => menu.item(entry(
                    format!("Build Stage “{stage}”"),
                    Rc::new(move |operations, path, window, cx| {
                        operations.build(
                            path.to_path_buf(),
                            image_tag(path),
                            Some(stage.clone()),
                            window,
                            cx,
                        )
                    }),
                )),
                None => menu,
            }
        }
        FileTarget::ComposeAll | FileTarget::ComposeService(_) => {
            let service = match target {
                FileTarget::ComposeService(service) => Some(service),
                _ => None,
            };
            let compose = |label: &str, operation: ComposeOperation| {
                let service = service.clone();
                entry(
                    label.to_owned(),
                    Rc::new(move |operations, path, window, cx| {
                        operations.compose_file(
                            path.to_path_buf(),
                            service.clone(),
                            operation,
                            window,
                            cx,
                        )
                    }),
                )
            };
            let menu = menu
                .item(compose("Up", ComposeOperation::Up))
                .item(compose("Stop", ComposeOperation::Stop))
                .item(compose("Restart", ComposeOperation::Restart))
                .item(compose("Show Logs", ComposeOperation::Logs));
            // Older versions of Compose take the whole project down for one service.
            if service.is_none() {
                menu.separator()
                    .item(compose("Down…", ComposeOperation::Down))
            } else {
                menu
            }
        }
    })
}
