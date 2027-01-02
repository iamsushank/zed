use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, atomic::AtomicBool},
};

use crate::{
    HistoryManager, Open, OpenMode, PathList, RecentWorkspace, SerializedWorkspaceLocation,
    Workspace, WorkspaceSettings,
    item::{Item, ItemEvent},
    persistence::WorkspaceDb,
};
use fs::Fs;
use fuzzy::{StringMatchCandidate, match_strings_sync};
use git::Clone as GitClone;
use gpui::{
    Action, AnyElement, App, Bounds, Context, Corners, Entity, EventEmitter, FocusHandle,
    Focusable, Global, Hsla, InteractiveElement, KeyDownEvent, ParentElement, Point, Render,
    RenderImage, StatefulInteractiveElement, Styled, Task, TaskExt, WeakEntity, Window,
    linear_color_stop, linear_gradient, point, size,
};
use menu::{Confirm, SelectNext, SelectPrevious};
use release_channel::{AppVersion, ReleaseChannel};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use settings::{BaseKeymap, DefaultOpenBehavior, FontSize, Settings, update_settings_file};
use smallvec::smallvec;
use theme::{SystemAppearance, ThemeRegistry};
use theme_settings::ThemeSettings;
use ui::{
    ContextMenu, Divider, DividerColor, DropdownMenu, DropdownStyle, HighlightedLabel, KeyBinding,
    PopoverMenu, Tooltip, prelude::*,
};
use ui_input::{ERASED_EDITOR_FACTORY, ErasedEditorEvent, InputField};
use util::{ResultExt, paths::PathExt};
use zed_actions::OpenSettings;

#[derive(PartialEq, Clone, Debug, Deserialize, Serialize, JsonSchema, Action)]
#[action(namespace = welcome)]
#[serde(transparent)]
pub struct OpenRecentProject {
    pub index: usize,
}

pub use zed_actions::ShowWelcome;

const UI_FONT_SIZES: [f32; 9] = [10., 11., 12., 13., 14., 15., 16., 17., 18.];
const SIDEBAR_WIDTH: f32 = 220.;
const MAX_FUZZY_RESULTS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WelcomeSection {
    Projects,
    Customize,
}

#[derive(Clone, Debug)]
struct FilteredProject {
    workspace_index: usize,
    name: SharedString,
    display_path: SharedString,
    name_positions: Vec<usize>,
    path_positions: Vec<usize>,
}

pub fn project_initials(name: &str) -> String {
    let text = name.trim();
    let leading_word: Vec<char> = text
        .chars()
        .skip_while(|character| !character.is_alphabetic())
        .take_while(|character| character.is_alphanumeric())
        .collect();

    if let Some((first, rest)) = leading_word.split_first()
        && let Some(second) = rest.iter().find(|character| character.is_uppercase())
    {
        return format!("{first}{second}").to_uppercase();
    }

    for separator in [' ', ',', '-', '_', '.'] {
        let words: Vec<&str> = text
            .split(separator)
            .filter(|word| !word.is_empty())
            .collect();
        if words.len() >= 2
            && let (Some(first), Some(last)) = (
                words.first().and_then(|word| word.chars().next()),
                words.last().and_then(|word| word.chars().next()),
            )
        {
            return format!("{first}{last}").to_uppercase();
        }
    }

    leading_word
        .first()
        .map(|character| character.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}

/// The start and end of the nine project gradients of the design.
const PROJECT_COLORS: [(u32, u32); 9] = [
    (0xe08855, 0xe9806f),
    (0xb08b14, 0xbb7f19),
    (0xa1a359, 0x87aa59),
    (0x3b92b8, 0x6183ec),
    (0x3574f0, 0x7a64f0),
    (0xc84d8f, 0xa956cf),
    (0x955ae0, 0xa84de0),
    (0x24a394, 0x2f9ec4),
    (0x5fad65, 0x3aa68b),
];

/// The two colors of a project's badge, chosen by the Java hash of its name.
pub fn project_colors(name: &str) -> (Hsla, Hsla) {
    let hash = name.encode_utf16().fold(0i32, |hash, unit| {
        hash.wrapping_mul(31).wrapping_add(i32::from(unit))
    });
    let slot = hash.unsigned_abs() as usize % PROJECT_COLORS.len();
    let (start, end) = PROJECT_COLORS.get(slot).copied().unwrap_or_default();
    (gpui::rgb(start).into(), gpui::rgb(end).into())
}

pub fn project_color(name: &str) -> Hsla {
    project_colors(name).0
}

const GLOW_STRENGTH: f32 = 0.22;
const GLOW_RADIUS_X: f32 = 600.;
const GLOW_RADIUS_Y: f32 = 300.;
/// Points of the window that one pixel of the glow picture covers.
const GLOW_SCALE: f32 = 4.;

fn glow_alpha(horizontal: f32, vertical: f32) -> f32 {
    let distance =
        ((horizontal / GLOW_RADIUS_X).powi(2) + (vertical / GLOW_RADIUS_Y).powi(2)).sqrt();
    GLOW_STRENGTH * (1. - distance).max(0.)
}

/// Where the glow of a window is centered and in which color. The title bar writes it while
/// laying out the project badge, the workspace and its islands read it while painting.
#[derive(Clone, Default)]
pub struct ProjectGlow(Rc<Cell<Option<(Pixels, Hsla)>>>);

/// One picture for each color of a project that was shown.
#[derive(Default)]
struct GlowPictures(Vec<(Hsla, Arc<RenderImage>)>);

impl Global for GlowPictures {}

impl ProjectGlow {
    pub fn set(&self, glow: Option<(Pixels, Hsla)>) {
        self.0.set(glow);
    }

    /// The color of the window frame at a point, seen from the top left corner of the window.
    pub fn frame_color(&self, frame: Hsla, position: Point<Pixels>) -> Hsla {
        match self.0.get() {
            Some((center, color)) => frame.blend(color.opacity(glow_alpha(
                f32::from(position.x - center),
                f32::from(position.y),
            ))),
            None => frame,
        }
    }

    /// Paints the glow on the window frame, inside the rounded corners of the frame.
    pub fn paint(
        &self,
        frame: Bounds<Pixels>,
        corners: Corners<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some((center, color)) = self.0.get() else {
            return;
        };
        let Some(picture) = glow_picture(color, cx) else {
            return;
        };
        let picture_bounds = Bounds::new(
            point(center - px(GLOW_RADIUS_X), px(0.)),
            size(px(2. * GLOW_RADIUS_X), px(GLOW_RADIUS_Y)),
        );
        window
            .paint_image(frame, picture_bounds, corners, picture, 0, false)
            .log_err();
    }
}

fn glow_picture(color: Hsla, cx: &mut App) -> Option<Arc<RenderImage>> {
    let pictures = cx.default_global::<GlowPictures>();
    if let Some((_, picture)) = pictures.0.iter().find(|(known, _)| *known == color) {
        return Some(picture.clone());
    }
    let width = (2. * GLOW_RADIUS_X / GLOW_SCALE) as u32;
    let height = (GLOW_RADIUS_Y / GLOW_SCALE) as u32;
    let color_bytes = gpui::Rgba::from(color);
    let channel = |value: f32| (value * 255.).round() as u8;
    let buffer = image::RgbaImage::from_fn(width, height, |column, row| {
        let horizontal = (column as f32 + 0.5) * GLOW_SCALE - GLOW_RADIUS_X;
        let vertical = (row as f32 + 0.5) * GLOW_SCALE;
        // The renderer expects the blue channel first.
        image::Rgba([
            channel(color_bytes.b),
            channel(color_bytes.g),
            channel(color_bytes.r),
            channel(glow_alpha(horizontal, vertical)),
        ])
    });
    let picture = Arc::new(RenderImage::new(smallvec![image::Frame::new(buffer)]));
    pictures.0.push((color, picture.clone()));
    Some(picture)
}

pub fn render_project_badge(name: &str, size: gpui::Pixels) -> impl IntoElement {
    let (start, end) = project_colors(name);
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(size)
        .rounded(size * 0.22)
        .bg(linear_gradient(
            135.,
            linear_color_stop(start, 0.0),
            linear_color_stop(end, 1.0),
        ))
        .text_color(gpui::white())
        .text_size(size * 0.44)
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(project_initials(name))
}

fn remote_kind_label(options: &remote::RemoteConnectionOptions) -> &'static str {
    match options.connection_type() {
        "ssh" => "SSH",
        "wsl" => "WSL",
        "docker" => "Docker",
        "podman" => "Podman",
        _ => "Remote",
    }
}

fn show_in_file_manager_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Show in Finder"
    } else if cfg!(target_os = "windows") {
        "Show in Explorer"
    } else {
        "Show in File Manager"
    }
}

fn version_label(cx: &App) -> SharedString {
    let version = AppVersion::global(cx);
    let base = format!("{}.{}.{}", version.major, version.minor, version.patch);
    match ReleaseChannel::try_global(cx) {
        Some(ReleaseChannel::Dev) => format!("{base} Dev").into(),
        Some(ReleaseChannel::Nightly) => format!("{base} Nightly").into(),
        Some(ReleaseChannel::Preview) => format!("{base} Preview").into(),
        _ => base.into(),
    }
}

pub struct WelcomePage {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    fallback_to_recent_projects: bool,
    active_section: WelcomeSection,
    recent_workspaces: Option<Vec<RecentWorkspace>>,
    filtered_projects: Vec<FilteredProject>,
    selected_index: usize,
    hovered_index: Option<usize>,
    query: String,
    search_input: Option<Entity<InputField>>,
}

impl WelcomePage {
    pub fn new(
        workspace: WeakEntity<Workspace>,
        fallback_to_recent_projects: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        cx.on_focus(&focus_handle, window, |_, _, cx| cx.notify())
            .detach();

        let search_input = ERASED_EDITOR_FACTORY.get().map(|_| {
            let input = cx.new(|cx| {
                InputField::new(window, cx, "Search projects").start_icon(IconName::MagnifyingGlass)
            });
            let editor = input.read(cx).editor().clone();
            let this = cx.weak_entity();
            editor
                .subscribe(
                    Box::new(move |event, _window, cx| {
                        if event == ErasedEditorEvent::BufferEdited {
                            this.update(cx, |this, cx| {
                                if let Some(search_input) = &this.search_input {
                                    this.query = search_input.read(cx).text(cx);
                                    this.rebuild_filtered_projects();
                                    cx.notify();
                                }
                            })
                            .ok();
                        }
                    }),
                    window,
                    cx,
                )
                .detach();
            input
        });

        if fallback_to_recent_projects {
            let fs = workspace
                .upgrade()
                .map(|ws| ws.read(cx).app_state().fs.clone());
            let db = WorkspaceDb::global(cx);
            cx.spawn_in(window, async move |this: WeakEntity<Self>, cx| {
                let Some(fs) = fs else { return };
                let workspaces = db
                    .recent_project_workspaces(fs.as_ref())
                    .await
                    .log_err()
                    .unwrap_or_default();

                this.update(cx, |this, cx| {
                    this.set_recent_workspaces(workspaces);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }

        WelcomePage {
            workspace,
            focus_handle,
            fallback_to_recent_projects,
            active_section: WelcomeSection::Projects,
            recent_workspaces: None,
            filtered_projects: Vec::new(),
            selected_index: 0,
            hovered_index: None,
            query: String::new(),
            search_input,
        }
    }

    pub fn set_recent_workspaces(&mut self, workspaces: Vec<RecentWorkspace>) {
        self.recent_workspaces = Some(workspaces);
        self.rebuild_filtered_projects();
    }

    pub fn set_query(&mut self, query: impl Into<String>, cx: &mut Context<Self>) {
        self.query = query.into();
        self.rebuild_filtered_projects();
        cx.notify();
    }

    fn rebuild_filtered_projects(&mut self) {
        let Some(workspaces) = self.recent_workspaces.as_ref() else {
            self.filtered_projects.clear();
            self.selected_index = 0;
            return;
        };

        let query = self.query.trim();
        let entry_texts: Vec<(String, String)> = workspaces
            .iter()
            .map(|workspace| {
                (
                    project_name(&workspace.identity_paths),
                    format_project_path(&workspace.identity_paths),
                )
            })
            .collect();

        if query.is_empty() {
            self.filtered_projects = entry_texts
                .into_iter()
                .enumerate()
                .map(|(workspace_index, (name, display_path))| FilteredProject {
                    workspace_index,
                    name: name.into(),
                    display_path: display_path.into(),
                    name_positions: Vec::new(),
                    path_positions: Vec::new(),
                })
                .collect();
        } else {
            let candidates: Vec<StringMatchCandidate> = entry_texts
                .iter()
                .enumerate()
                .map(|(index, (name, display_path))| {
                    StringMatchCandidate::new(index, &format!("{name}\n{display_path}"))
                })
                .collect();

            let cancel_flag = AtomicBool::new(false);
            let matches = match_strings_sync(
                &candidates,
                query,
                true,
                true,
                MAX_FUZZY_RESULTS,
                &cancel_flag,
            );

            self.filtered_projects = matches
                .into_iter()
                .filter_map(|string_match| {
                    let (name, display_path) = entry_texts.get(string_match.candidate_id)?;
                    let separator_offset = name.len();
                    let mut name_positions = Vec::new();
                    let mut path_positions = Vec::new();
                    for position in string_match.positions {
                        if position < separator_offset {
                            name_positions.push(position);
                        } else if position > separator_offset {
                            path_positions.push(position - separator_offset - 1);
                        }
                    }
                    Some(FilteredProject {
                        workspace_index: string_match.candidate_id,
                        name: name.clone().into(),
                        display_path: display_path.clone().into(),
                        name_positions,
                        path_positions,
                    })
                })
                .collect();
        }

        if self.filtered_projects.is_empty() {
            self.selected_index = 0;
        } else {
            self.selected_index = self
                .selected_index
                .min(self.filtered_projects.len().saturating_sub(1));
        }
    }

    fn select_next(&mut self, _: &SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_section == WelcomeSection::Projects && !self.filtered_projects.is_empty() {
            self.selected_index = (self.selected_index + 1) % self.filtered_projects.len();
            cx.notify();
        } else {
            window.focus_next(cx);
            cx.notify();
        }
    }

    fn select_previous(&mut self, _: &SelectPrevious, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_section == WelcomeSection::Projects && !self.filtered_projects.is_empty() {
            let count = self.filtered_projects.len();
            self.selected_index = (self.selected_index + count - 1) % count;
            cx.notify();
        } else {
            window.focus_prev(cx);
            cx.notify();
        }
    }

    fn confirm_selection(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_section != WelcomeSection::Projects {
            return;
        }
        if let Some(entry) = self.filtered_projects.get(self.selected_index) {
            self.open_workspace_at(entry.workspace_index, None, window, cx);
        }
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_section != WelcomeSection::Projects {
            return;
        }

        let keystroke = &event.keystroke;
        match keystroke.key.as_str() {
            "down" => {
                if !self.filtered_projects.is_empty() {
                    self.selected_index = (self.selected_index + 1) % self.filtered_projects.len();
                    cx.stop_propagation();
                    cx.notify();
                }
            }
            "up" => {
                if !self.filtered_projects.is_empty() {
                    let count = self.filtered_projects.len();
                    self.selected_index = (self.selected_index + count - 1) % count;
                    cx.stop_propagation();
                    cx.notify();
                }
            }
            "enter" => {
                if let Some(entry) = self.filtered_projects.get(self.selected_index) {
                    let index = entry.workspace_index;
                    cx.stop_propagation();
                    self.open_workspace_at(index, None, window, cx);
                }
            }
            "backspace"
                if self.search_input.is_none()
                    && !keystroke.modifiers.control
                    && !keystroke.modifiers.platform =>
            {
                self.query.pop();
                self.rebuild_filtered_projects();
                cx.stop_propagation();
                cx.notify();
            }
            "escape" if self.search_input.is_none() && !self.query.is_empty() => {
                self.query.clear();
                self.rebuild_filtered_projects();
                cx.stop_propagation();
                cx.notify();
            }
            _ => {
                if self.search_input.is_none()
                    && !keystroke.modifiers.control
                    && !keystroke.modifiers.platform
                    && !keystroke.modifiers.alt
                    && let Some(key_char) = keystroke.key_char.as_ref()
                    && key_char.chars().all(|character| !character.is_control())
                {
                    self.query.push_str(key_char);
                    self.rebuild_filtered_projects();
                    cx.stop_propagation();
                    cx.notify();
                }
            }
        }
    }

    fn open_recent_project(
        &mut self,
        action: &OpenRecentProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.filtered_projects.get(action.index) {
            self.open_workspace_at(entry.workspace_index, None, window, cx);
        }
    }

    fn open_workspace_at(
        &mut self,
        workspace_index: usize,
        explicit_mode: Option<OpenMode>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(recent_workspaces) = self.recent_workspaces.as_ref() else {
            return;
        };
        let Some(recent_workspace) = recent_workspaces.get(workspace_index) else {
            return;
        };
        let is_local = matches!(
            recent_workspace.location,
            SerializedWorkspaceLocation::Local
        );

        if is_local {
            let paths = recent_workspace.paths.paths().to_vec();
            let open_mode = explicit_mode.unwrap_or_else(|| {
                match WorkspaceSettings::get_global(cx).default_open_behavior {
                    DefaultOpenBehavior::ExistingWindow => OpenMode::Activate,
                    DefaultOpenBehavior::NewWindow => OpenMode::NewWindow,
                }
            });
            self.workspace
                .update(cx, |workspace, cx| {
                    workspace
                        .open_workspace_for_paths(open_mode, paths, window, cx)
                        .detach_and_log_err(cx);
                })
                .log_err();
        } else {
            use zed_actions::OpenRecent;
            let create_new_window = explicit_mode.map(|mode| matches!(mode, OpenMode::NewWindow));
            window.dispatch_action(OpenRecent { create_new_window }.boxed_clone(), cx);
        }
    }

    pub fn remove_recent_project(
        &mut self,
        workspace_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(recent_workspace) = self
            .recent_workspaces
            .as_ref()
            .and_then(|workspaces| workspaces.get(workspace_index))
            .cloned()
        else {
            return;
        };

        let Some(fs) = self
            .workspace
            .upgrade()
            .map(|ws| ws.read(cx).app_state().fs.clone())
        else {
            return;
        };
        let db = WorkspaceDb::global(cx);
        cx.spawn_in(window, async move |this: WeakEntity<Self>, cx| {
            let deleted_workspace_ids = db
                .delete_recent_workspace_group(&recent_workspace, fs.as_ref())
                .await
                .log_err()
                .unwrap_or_default();
            let workspaces = db
                .recent_project_workspaces(fs.as_ref())
                .await
                .log_err()
                .unwrap_or_default();

            this.update(cx, |this, cx| {
                this.set_recent_workspaces(workspaces);
                if let Some(history_manager) = HistoryManager::global(cx) {
                    history_manager.update(cx, |history_manager, cx| {
                        for workspace_id in &deleted_workspace_ids {
                            history_manager.delete_history(*workspace_id, cx);
                        }
                    });
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (element_selected, element_hover, panel_background, border_variant) = {
            let colors = cx.theme().colors();
            (
                colors.element_selected,
                colors.element_hover,
                colors.panel_background,
                colors.border_variant,
            )
        };
        let version = version_label(cx);

        let nav_item = |id: &'static str,
                        label: &'static str,
                        section: WelcomeSection,
                        cx: &mut Context<Self>| {
            let selected = self.active_section == section;
            div()
                .id(id)
                .w_full()
                .h(px(32.))
                .px_3()
                .flex()
                .items_center()
                .rounded_md()
                .cursor_pointer()
                .when(selected, |this| this.bg(element_selected))
                .when(!selected, |this| {
                    this.hover(|style| style.bg(element_hover))
                })
                .child(
                    Label::new(label)
                        .size(LabelSize::Small)
                        .weight(if selected {
                            gpui::FontWeight::MEDIUM
                        } else {
                            gpui::FontWeight::NORMAL
                        })
                        .color(if selected {
                            Color::Default
                        } else {
                            Color::Muted
                        }),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.active_section = section;
                    cx.notify();
                }))
        };

        v_flex()
            .flex_none()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .px_3()
            .pt_6()
            .pb_3()
            .bg(panel_background)
            .border_r_1()
            .border_color(border_variant)
            .child(
                h_flex()
                    .gap_2p5()
                    .px_1p5()
                    .pb_5()
                    .items_center()
                    .child(render_project_badge("One IDE", px(36.)))
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(
                                Label::new("One IDE")
                                    .size(LabelSize::Default)
                                    .weight(gpui::FontWeight::SEMIBOLD),
                            )
                            .child(
                                Label::new(version)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .gap_0p5()
                    .child(nav_item(
                        "welcome-nav-projects",
                        "Projects",
                        WelcomeSection::Projects,
                        cx,
                    ))
                    .child(nav_item(
                        "welcome-nav-customize",
                        "Customize",
                        WelcomeSection::Customize,
                        cx,
                    )),
            )
            .child(div().flex_1())
            .child(
                h_flex().px_1().child(
                    IconButton::new("welcome-sidebar-settings", IconName::Settings)
                        .icon_size(IconSize::Small)
                        .tooltip(|_, cx| Tooltip::for_action("Settings", &OpenSettings, cx))
                        .on_click(|_, window, cx| {
                            window.dispatch_action(OpenSettings.boxed_clone(), cx);
                        }),
                ),
            )
    }

    fn render_search_field(&self, cx: &App) -> AnyElement {
        if let Some(search_input) = &self.search_input {
            return div()
                .flex_1()
                .min_w_0()
                .child(search_input.clone())
                .into_any_element();
        }

        let colors = cx.theme().colors();
        let display_text = if self.query.is_empty() {
            Label::new("Search projects")
                .size(LabelSize::Small)
                .color(Color::Placeholder)
        } else {
            Label::new(self.query.clone())
                .size(LabelSize::Small)
                .color(Color::Default)
        };

        h_flex()
            .id("welcome-search-fallback")
            .flex_1()
            .min_w_0()
            .h(px(30.))
            .px_2()
            .gap_1p5()
            .rounded_md()
            .bg(colors.editor_background)
            .border_1()
            .border_color(colors.border_variant)
            .child(
                Icon::new(IconName::MagnifyingGlass)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(display_text)
            .into_any_element()
    }

    fn render_projects_header(&self, cx: &App) -> impl IntoElement + use<> {
        let colors = cx.theme().colors();
        let focus_new = self.focus_handle.clone();
        let focus_open = self.focus_handle.clone();
        let focus_clone = self.focus_handle.clone();

        h_flex()
            .w_full()
            .px_4()
            .py_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(colors.border_variant)
            .child(self.render_search_field(cx))
            .child(
                h_flex()
                    .flex_none()
                    .gap_1p5()
                    .child(
                        Button::new("welcome-new-project", "New Project")
                            .style(ButtonStyle::Outlined)
                            .start_icon(Icon::new(IconName::Plus).size(IconSize::Small))
                            .on_click(move |_, window, cx| {
                                focus_new.dispatch_action(
                                    &Open {
                                        create_new_window: Some(true),
                                    },
                                    window,
                                    cx,
                                );
                            }),
                    )
                    .child(
                        Button::new("welcome-open-project", "Open")
                            .style(ButtonStyle::Outlined)
                            .start_icon(Icon::new(IconName::FolderOpen).size(IconSize::Small))
                            .on_click(move |_, window, cx| {
                                focus_open.dispatch_action(&Open::DEFAULT, window, cx);
                            }),
                    )
                    .child(
                        Button::new("welcome-clone-repo", "Get from VCS")
                            .style(ButtonStyle::Outlined)
                            .start_icon(Icon::new(IconName::GitBranch).size(IconSize::Small))
                            .on_click(move |_, window, cx| {
                                focus_clone.dispatch_action(&GitClone, window, cx);
                            }),
                    ),
            )
    }

    fn render_project_row(
        &self,
        display_index: usize,
        entry: &FilteredProject,
        workspace: &RecentWorkspace,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colors = cx.theme().colors();
        let selected = display_index == self.selected_index;
        let hovered = self.hovered_index == Some(display_index);
        let workspace_index = entry.workspace_index;
        let is_local = matches!(workspace.location, SerializedWorkspaceLocation::Local);
        let reveal_path = workspace.paths.paths().first().cloned();
        let remote_tag = match &workspace.location {
            SerializedWorkspaceLocation::Local => None,
            SerializedWorkspaceLocation::Remote(options) => {
                Some((remote_kind_label(options), options.display_name()))
            }
        };
        let welcome = cx.weak_entity();

        h_flex()
            .id(("welcome-project-row", workspace_index))
            .w_full()
            .px_2p5()
            .py_2()
            .gap_3()
            .items_center()
            .rounded_md()
            .cursor_pointer()
            .when(selected, |this| this.bg(colors.element_selected))
            .when(!selected, |this| {
                this.hover(|style| style.bg(colors.element_hover))
            })
            .on_hover(cx.listener(move |this, is_hovered, _, cx| {
                if *is_hovered {
                    this.hovered_index = Some(display_index);
                } else if this.hovered_index == Some(display_index) {
                    this.hovered_index = None;
                }
                cx.notify();
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.selected_index = display_index;
                this.open_workspace_at(workspace_index, None, window, cx);
            }))
            .child(render_project_badge(&entry.name, px(32.)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .min_w_0()
                            .items_center()
                            .child(
                                div()
                                    .min_w_0()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(HighlightedLabel::new(
                                        entry.name.clone(),
                                        entry.name_positions.clone(),
                                    )),
                            )
                            .when_some(remote_tag, |this, (kind, host)| {
                                this.child(
                                    h_flex()
                                        .flex_none()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(colors.element_background)
                                        .border_1()
                                        .border_color(colors.border_variant)
                                        .child(
                                            Label::new(format!("{kind}: {host}"))
                                                .size(LabelSize::XSmall)
                                                .color(Color::Muted),
                                        ),
                                )
                            }),
                    )
                    .child(
                        div().min_w_0().text_size(rems_from_px(12_f32)).child(
                            HighlightedLabel::new(
                                entry.display_path.clone(),
                                entry.path_positions.clone(),
                            )
                            .color(Color::Muted),
                        ),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .when(!(hovered || selected), |this| this.invisible())
                    .child(
                        PopoverMenu::new(("welcome-project-menu", workspace_index))
                            .anchor(gpui::Anchor::TopRight)
                            .trigger(
                                IconButton::new(
                                    ("welcome-project-more", workspace_index),
                                    IconName::Ellipsis,
                                )
                                .icon_size(IconSize::Small)
                                .tooltip(Tooltip::text("Project Actions")),
                            )
                            .menu(move |window, cx| {
                                let welcome_open = welcome.clone();
                                let welcome_new = welcome.clone();
                                let welcome_remove = welcome.clone();
                                let reveal_path = reveal_path.clone();
                                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                                    menu.entry("Open", None, move |window, cx| {
                                        welcome_open
                                            .update(cx, |this, cx| {
                                                this.open_workspace_at(
                                                    workspace_index,
                                                    Some(OpenMode::Activate),
                                                    window,
                                                    cx,
                                                );
                                            })
                                            .log_err();
                                    })
                                    .entry("Open in New Window", None, move |window, cx| {
                                        welcome_new
                                            .update(cx, |this, cx| {
                                                this.open_workspace_at(
                                                    workspace_index,
                                                    Some(OpenMode::NewWindow),
                                                    window,
                                                    cx,
                                                );
                                            })
                                            .log_err();
                                    })
                                    .when(is_local, |menu| {
                                        let reveal_path = reveal_path.clone();
                                        menu.entry(
                                            show_in_file_manager_label(),
                                            None,
                                            move |_, cx| {
                                                if let Some(path) = &reveal_path {
                                                    cx.reveal_path(path);
                                                }
                                            },
                                        )
                                    })
                                    .separator()
                                    .entry(
                                        "Remove from Recent Projects",
                                        None,
                                        move |window, cx| {
                                            welcome_remove
                                                .update(cx, |this, cx| {
                                                    this.remove_recent_project(
                                                        workspace_index,
                                                        window,
                                                        cx,
                                                    );
                                                })
                                                .log_err();
                                        },
                                    )
                                }))
                            }),
                    ),
            )
    }

    fn render_landing_action(
        &self,
        id: &'static str,
        icon: IconName,
        label: &'static str,
        action: Box<dyn Action>,
        cx: &App,
    ) -> impl IntoElement {
        let colors = cx.theme().colors();
        let focus = self.focus_handle.clone();

        v_flex()
            .id(id)
            .w(px(108.))
            .gap_2()
            .items_center()
            .cursor_pointer()
            .child(
                div()
                    .size(px(48.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_lg()
                    .bg(colors.element_background)
                    .border_1()
                    .border_color(colors.border_variant)
                    .hover(|style| style.bg(colors.element_hover))
                    .child(Icon::new(icon).size(IconSize::Medium).color(Color::Default)),
            )
            .child(Label::new(label).size(LabelSize::Small))
            .on_click(move |_, window, cx| focus.dispatch_action(&*action, window, cx))
    }

    fn render_empty_landing(&self, cx: &App) -> impl IntoElement {
        let open_binding = KeyBinding::for_action_in(&Open::DEFAULT, &self.focus_handle, cx);

        v_flex()
            .flex_1()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .px_6()
            .child(Headline::new("Welcome to One IDE").size(HeadlineSize::Large))
            .child(
                Label::new(
                    "Create a project, open a folder from disk, or get one from version control.",
                )
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
            .child(
                h_flex()
                    .mt_4()
                    .gap_6()
                    .justify_center()
                    .child(self.render_landing_action(
                        "welcome-landing-new",
                        IconName::Plus,
                        "New Project",
                        Box::new(Open {
                            create_new_window: Some(true),
                        }),
                        cx,
                    ))
                    .child(self.render_landing_action(
                        "welcome-landing-open",
                        IconName::FolderOpen,
                        "Open",
                        Box::new(Open::DEFAULT),
                        cx,
                    ))
                    .child(self.render_landing_action(
                        "welcome-landing-clone",
                        IconName::GitBranch,
                        "Get from VCS",
                        Box::new(GitClone),
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .mt_2()
                    .gap_1p5()
                    .items_center()
                    .child(
                        Label::new("Open a folder")
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(open_binding.size(rems_from_px(11_f32))),
            )
    }

    fn render_projects_page(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(recent_workspaces) = self.recent_workspaces.clone() else {
            if !self.fallback_to_recent_projects {
                return self.render_empty_landing(cx).into_any_element();
            }
            return v_flex().flex_1().size_full().into_any_element();
        };

        if recent_workspaces.is_empty() {
            return self.render_empty_landing(cx).into_any_element();
        }

        let header = self.render_projects_header(cx);
        let filtered_projects = self.filtered_projects.clone();
        let mut rows = Vec::with_capacity(filtered_projects.len());
        for (display_index, entry) in filtered_projects.iter().enumerate() {
            if let Some(workspace) = recent_workspaces.get(entry.workspace_index) {
                rows.push(self.render_project_row(display_index, entry, workspace, cx));
            }
        }

        v_flex()
            .flex_1()
            .min_w_0()
            .size_full()
            .child(header)
            .child(
                v_flex()
                    .id("welcome-project-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_3()
                    .gap_0p5()
                    .when(rows.is_empty(), |this| {
                        this.child(
                            div().px_2().py_3().child(
                                Label::new("No matching projects")
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            ),
                        )
                    })
                    .children(rows),
            )
            .into_any_element()
    }

    fn render_customize_field(label: &'static str, control: impl IntoElement) -> impl IntoElement {
        h_flex()
            .w_full()
            .gap_4()
            .items_center()
            .child(
                div()
                    .flex_none()
                    .w(px(120.))
                    .child(Label::new(label).size(LabelSize::Small)),
            )
            .child(control)
    }

    fn render_customize_page(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let fs: Arc<dyn Fs> = <dyn Fs>::global(cx);

        let current_theme = cx.theme().name.clone();
        let theme_menu = {
            let fs = fs.clone();
            let current_theme = current_theme.clone();
            ContextMenu::build(window, cx, move |mut menu, _, cx| {
                let mut themes = ThemeRegistry::global(cx).list();
                themes.sort_by(|left, right| left.name.cmp(&right.name));
                for theme_meta in themes {
                    let is_selected = theme_meta.name == current_theme;
                    let theme_name = theme_meta.name.clone();
                    let appearance = theme_meta.appearance;
                    let fs = fs.clone();
                    menu = menu.toggleable_entry(
                        theme_meta.name,
                        is_selected,
                        IconPosition::End,
                        None,
                        move |_, cx| {
                            let theme_name = theme_name.clone();
                            let system_appearance = *SystemAppearance::global(cx);
                            update_settings_file(fs.clone(), cx, move |settings, _| {
                                theme_settings::set_theme(
                                    settings,
                                    theme_name,
                                    appearance,
                                    system_appearance,
                                );
                            });
                        },
                    );
                }
                menu
            })
        };

        let current_font_size = f32::from(ThemeSettings::get_global(cx).ui_font_size_settings());
        let font_size_label = format!("{} px", current_font_size.round() as i32);
        let font_size_menu = {
            let fs = fs.clone();
            ContextMenu::build(window, cx, move |mut menu, _, _| {
                for size in UI_FONT_SIZES {
                    let is_selected = (current_font_size - size).abs() < 0.5;
                    let fs = fs.clone();
                    menu = menu.toggleable_entry(
                        format!("{} px", size as i32),
                        is_selected,
                        IconPosition::End,
                        None,
                        move |_, cx| {
                            update_settings_file(fs.clone(), cx, move |settings, _| {
                                settings.theme.ui_font_size = Some(FontSize(size));
                            });
                        },
                    );
                }
                menu
            })
        };

        let current_keymap = BaseKeymap::get_global(cx);
        let keymap_label = BaseKeymap::OPTIONS
            .iter()
            .find_map(|(name, value)| (*value == *current_keymap).then_some(*name))
            .unwrap_or("None");
        let keymap_menu = {
            let fs = fs.clone();
            let current_keymap = *current_keymap;
            ContextMenu::build(window, cx, move |mut menu, _, _| {
                for (name, keymap) in BaseKeymap::OPTIONS {
                    let is_selected = keymap == current_keymap;
                    let fs = fs.clone();
                    menu = menu.toggleable_entry(
                        name,
                        is_selected,
                        IconPosition::End,
                        None,
                        move |_, cx| {
                            update_settings_file(fs.clone(), cx, move |settings, _| {
                                settings.base_keymap = Some(keymap.into());
                            });
                        },
                    );
                }
                menu
            })
        };

        let colors = cx.theme().colors();

        v_flex()
            .id("welcome-customize-page")
            .flex_1()
            .min_w_0()
            .size_full()
            .overflow_y_scroll()
            .p_7()
            .gap_6()
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        Label::new("Appearance")
                            .size(LabelSize::Default)
                            .weight(gpui::FontWeight::SEMIBOLD),
                    )
                    .child(Self::render_customize_field(
                        "Color theme",
                        DropdownMenu::new("welcome-theme-dropdown", current_theme, theme_menu)
                            .style(DropdownStyle::Outlined)
                            .aria_label("Color theme"),
                    ))
                    .child(Self::render_customize_field(
                        "UI font size",
                        DropdownMenu::new(
                            "welcome-font-size-dropdown",
                            font_size_label,
                            font_size_menu,
                        )
                        .style(DropdownStyle::Outlined)
                        .aria_label("UI font size"),
                    )),
            )
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        Label::new("Keymap")
                            .size(LabelSize::Default)
                            .weight(gpui::FontWeight::SEMIBOLD),
                    )
                    .child(Self::render_customize_field(
                        "Keymap",
                        DropdownMenu::new("welcome-keymap-dropdown", keymap_label, keymap_menu)
                            .style(DropdownStyle::Outlined)
                            .aria_label("Keymap"),
                    )),
            )
            .child(Divider::horizontal().color(DividerColor::BorderVariant))
            .child(
                div()
                    .id("welcome-all-settings")
                    .cursor_pointer()
                    .text_color(colors.text_accent)
                    .hover(|style| style.underline())
                    .child(
                        Label::new("All settings…")
                            .size(LabelSize::Small)
                            .color(Color::Accent),
                    )
                    .on_click(|_, window, cx| {
                        window.dispatch_action(OpenSettings.boxed_clone(), cx);
                    }),
            )
    }
}

impl Render for WelcomePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.active_section {
            WelcomeSection::Projects => self.render_projects_page(cx).into_any_element(),
            WelcomeSection::Customize => self.render_customize_page(window, cx).into_any_element(),
        };

        h_flex()
            .key_context("Welcome")
            .track_focus(&self.focus_handle(cx))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::confirm_selection))
            .on_action(cx.listener(Self::open_recent_project))
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .child(self.render_sidebar(cx))
            .child(v_flex().flex_1().min_w_0().h_full().child(content))
    }
}

impl EventEmitter<ItemEvent> for WelcomePage {}

impl Focusable for WelcomePage {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for WelcomePage {
    type Event = ItemEvent;

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        "Welcome".into()
    }

    fn telemetry_event_text(&self) -> Option<&'static str> {
        Some("New Welcome Page Opened")
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(crate::item::ItemEvent)) {
        f(*event)
    }
}

impl crate::SerializableItem for WelcomePage {
    fn serialized_item_kind() -> &'static str {
        "WelcomePage"
    }

    fn cleanup(
        workspace_id: crate::WorkspaceId,
        alive_items: Vec<crate::ItemId>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<gpui::Result<()>> {
        crate::delete_unloaded_items(
            alive_items,
            workspace_id,
            "welcome_pages",
            &persistence::WelcomePagesDb::global(cx),
            cx,
        )
    }

    fn deserialize(
        _project: Entity<project::Project>,
        workspace: WeakEntity<Workspace>,
        workspace_id: crate::WorkspaceId,
        item_id: crate::ItemId,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<gpui::Result<Entity<Self>>> {
        if persistence::WelcomePagesDb::global(cx)
            .get_welcome_page(item_id, workspace_id)
            .ok()
            .is_some_and(|is_open| is_open)
        {
            Task::ready(Ok(
                cx.new(|cx| WelcomePage::new(workspace, false, window, cx))
            ))
        } else {
            Task::ready(Err(anyhow::anyhow!("No welcome page to deserialize")))
        }
    }

    fn serialize(
        &mut self,
        workspace: &mut Workspace,
        item_id: crate::ItemId,
        _closing: bool,
        cx: &mut Context<Self>,
    ) -> Option<Task<gpui::Result<()>>> {
        let workspace_id = workspace.database_id()?;
        let db = persistence::WelcomePagesDb::global(cx);
        Some(cx.background_spawn(
            async move { db.save_welcome_page(item_id, workspace_id, true).await },
        ))
    }

    fn should_serialize(&self, event: &Self::Event) -> bool {
        event == &ItemEvent::UpdateTab
    }
}

mod persistence {
    use crate::WorkspaceDb;
    use db::{
        query,
        sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
        sqlez_macros::sql,
    };

    pub struct WelcomePagesDb(ThreadSafeConnection);

    impl Domain for WelcomePagesDb {
        const NAME: &str = stringify!(WelcomePagesDb);

        const MIGRATIONS: &[&str] = (&[sql!(
                    CREATE TABLE welcome_pages (
                        workspace_id INTEGER,
                        item_id INTEGER UNIQUE,
                        is_open INTEGER DEFAULT FALSE,

                        PRIMARY KEY(workspace_id, item_id),
                        FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
                        ON DELETE CASCADE
                    ) STRICT;
        )]);
    }

    db::static_connection!(WelcomePagesDb, [WorkspaceDb]);

    impl WelcomePagesDb {
        query! {
            pub async fn save_welcome_page(
                item_id: crate::ItemId,
                workspace_id: crate::WorkspaceId,
                is_open: bool
            ) -> Result<()> {
                INSERT OR REPLACE INTO welcome_pages(item_id, workspace_id, is_open)
                VALUES (?, ?, ?)
            }
        }

        query! {
            pub fn get_welcome_page(
                item_id: crate::ItemId,
                workspace_id: crate::WorkspaceId
            ) -> Result<bool> {
                SELECT is_open
                FROM welcome_pages
                WHERE item_id = ? AND workspace_id = ?
            }
        }
    }
}

fn project_name(paths: &PathList) -> String {
    let joined = paths
        .paths()
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .collect::<Vec<_>>()
        .join(", ");
    if joined.is_empty() {
        "Untitled".to_string()
    } else {
        joined
    }
}

fn format_project_path(paths: &PathList) -> String {
    paths
        .ordered_paths()
        .map(|path| path.compact().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use gpui::TestAppContext;
    use serde_json::json;
    use util::path;

    fn local_workspace(id: i64, paths: &[&str]) -> RecentWorkspace {
        let path_list = PathList::new(paths);
        RecentWorkspace {
            workspace_id: crate::WorkspaceId::from_i64(id),
            location: SerializedWorkspaceLocation::Local,
            paths: path_list.clone(),
            identity_paths: path_list,
            path_style: Some(util::paths::PathStyle::local()),
            timestamp: Utc::now(),
        }
    }

    #[test]
    fn test_project_name_empty() {
        let paths = PathList::new::<&str>(&[]);
        assert_eq!(project_name(&paths), "Untitled");
    }

    #[test]
    fn test_project_name_single() {
        let paths = PathList::new(&["/home/user/my-project"]);
        assert_eq!(project_name(&paths), "my-project");
    }

    #[test]
    fn test_project_name_multiple() {
        let paths = PathList::new(&["/home/user/zed", "/home/user/api"]);
        assert_eq!(project_name(&paths), "api, zed");
    }

    #[test]
    fn test_project_name_root_path_filtered() {
        let paths = PathList::new(&["/"]);
        assert_eq!(project_name(&paths), "Untitled");
    }

    #[test]
    fn test_project_colors_follow_the_hash_of_the_name() {
        // "shapes" takes the third pair of the design, an olive one.
        assert_eq!(project_color("shapes"), gpui::rgb(0xa1a359).into());
    }

    #[test]
    fn test_project_glow_fades_to_the_frame_color() {
        let frame: Hsla = gpui::rgb(0x26282c).into();
        let glow = ProjectGlow::default();
        glow.set(Some((px(100.), gpui::rgb(0xa1a359).into())));
        assert_eq!(glow.frame_color(frame, point(px(100.), px(300.))), frame);
        assert_ne!(glow.frame_color(frame, point(px(100.), px(0.))), frame);
    }

    #[test]
    fn test_project_initials_follow_camel_case_and_separators() {
        assert_eq!(project_initials("MyProject"), "MP");
        assert_eq!(project_initials("idea"), "I");
        assert_eq!(project_initials("open-idea"), "OI");
        assert_eq!(project_initials("one ide tools"), "OT");
        assert_eq!(project_initials(""), "?");
    }

    #[gpui::test]
    async fn test_welcome_page_filter_and_navigation(cx: &mut TestAppContext) {
        crate::tests::init_test(cx);
        let (welcome, cx) = cx.add_window_view(|window, cx| {
            let mut page = WelcomePage::new(WeakEntity::new_invalid(), false, window, cx);
            page.set_recent_workspaces(vec![
                local_workspace(1, &[path!("/work/alpha-service")]),
                local_workspace(2, &[path!("/work/beta-client")]),
                local_workspace(3, &[path!("/labs/gamma-tool")]),
            ]);
            page
        });

        welcome.read_with(cx, |page, _| {
            assert_eq!(page.filtered_projects.len(), 3);
            assert_eq!(page.selected_index, 0);
        });

        welcome.update(cx, |page, cx| {
            page.set_query("beta", cx);
        });
        welcome.read_with(cx, |page, _| {
            assert_eq!(page.filtered_projects.len(), 1);
            assert_eq!(page.filtered_projects[0].name.as_ref(), "beta-client");
        });

        welcome.update(cx, |page, cx| {
            page.set_query("labs", cx);
        });
        welcome.read_with(cx, |page, _| {
            assert_eq!(page.filtered_projects.len(), 1);
            assert_eq!(page.filtered_projects[0].name.as_ref(), "gamma-tool");
        });

        welcome.update(cx, |page, cx| {
            page.set_query("", cx);
        });
        cx.update(|window, cx| {
            welcome.update(cx, |page, cx| {
                page.select_next(&SelectNext, window, cx);
                assert_eq!(page.selected_index, 1);
                page.select_previous(&SelectPrevious, window, cx);
                assert_eq!(page.selected_index, 0);
                page.select_previous(&SelectPrevious, window, cx);
                assert_eq!(page.selected_index, 2);
            });
        });
    }

    fn serialized_local_workspace(id: i64, paths: &[&str]) -> crate::SerializedWorkspace {
        crate::SerializedWorkspace {
            id: crate::WorkspaceId(id),
            paths: PathList::new(paths),
            identity_paths: None,
            location: SerializedWorkspaceLocation::Local,
            center_group: crate::SerializedPaneGroup::Pane(crate::SerializedPane::default()),
            window_bounds: Default::default(),
            display: Default::default(),
            docks: Default::default(),
            bookmarks: Default::default(),
            breakpoints: Default::default(),
            centered_layout: false,
            session_id: None,
            window_id: Some(id as u64),
            user_toolchains: Default::default(),
            recent_navigation_history: Default::default(),
            path_style: util::paths::PathStyle::local(),
        }
    }

    #[gpui::test]
    async fn test_welcome_page_remove_recent_project(cx: &mut TestAppContext) {
        crate::tests::init_test(cx);
        let fs = fs::FakeFs::new(cx.executor());
        fs.insert_tree(path!("/work/keep-me"), json!({ "README.md": "" }))
            .await;
        fs.insert_tree(path!("/work/drop-me"), json!({ "README.md": "" }))
            .await;

        let db = cx.update(|cx| WorkspaceDb::global(cx));
        let keep_id = db.next_id().await.unwrap();
        let drop_id = db.next_id().await.unwrap();
        db.save_workspace(serialized_local_workspace(
            keep_id.0,
            &[path!("/work/keep-me")],
        ))
        .await;
        db.save_workspace(serialized_local_workspace(
            drop_id.0,
            &[path!("/work/drop-me")],
        ))
        .await;

        let project = project::Project::test(fs, [path!("/work/keep-me").as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));

        let welcome = cx.update(|window, cx| {
            cx.new(|cx| WelcomePage::new(workspace.downgrade(), true, window, cx))
        });
        cx.run_until_parked();

        let drop_index = welcome.read_with(cx, |page, _| {
            assert_eq!(page.filtered_projects.len(), 2);
            page.filtered_projects
                .iter()
                .position(|entry| entry.name.as_ref() == "drop-me")
                .map(|idx| page.filtered_projects[idx].workspace_index)
                .unwrap()
        });

        cx.update(|window, cx| {
            welcome.update(cx, |page, cx| {
                page.remove_recent_project(drop_index, window, cx);
            });
        });
        cx.run_until_parked();

        welcome.read_with(cx, |page, _| {
            assert_eq!(page.filtered_projects.len(), 1);
            assert_eq!(page.filtered_projects[0].name.as_ref(), "keep-me");
        });
    }
}
