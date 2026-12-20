use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use collections::{HashMap, HashSet};
use futures::future::join_all;
use gpui::{Entity, Focusable as _, MouseButton, SharedString, Subscription, Task, WeakEntity};
use language::{Buffer, BufferId, OutlineItem};
use multi_buffer::{Anchor, MultiBufferRow, MultiBufferSnapshot, RowInfo, ToPoint as _};
use project::Location;
use settings::{OpenResultsIn, Settings as _};
use text::{Point, ToOffset as _, ToPoint as _};
use ui::{Context, Window, div, prelude::*};

use crate::{
    DisplayRow, Editor, EditorSettings, EditorSnapshot, GitBlame, SelectionEffects, ToDisplayPoint as _,
    actions::{FindAllReferences, GoToImplementation},
    display_map::{BlockPlacement, BlockProperties, BlockStyle, CustomBlockId, RenderBlock},
    editor_settings::CodeVision,
};

const REFRESH_DEBOUNCE: Duration = Duration::from_millis(350);
const CONCURRENT_REQUESTS: usize = 8;
const RETRY_DELAY: Duration = Duration::from_secs(3);
const MAX_RETRY_ATTEMPTS: u32 = 8;
const LINE_SEPARATOR_WIDTH: &str = "   ";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DeclarationKind {
    Type,
    Method,
    Function,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DeclarationRole {
    InterfaceLike,
    Concrete,
}

#[derive(Clone, Debug)]
pub(super) struct Declaration {
    pub(super) name_anchor: text::Anchor,
    line_anchor: text::Anchor,
    pub(super) kind: DeclarationKind,
    pub(super) role: DeclarationRole,
    pub(super) usages: Option<usize>,
    pub(super) implementations: Option<usize>,
    computed_version: Option<clock::Global>,
}

impl Declaration {
    fn queries_implementations(&self) -> bool {
        matches!(self.kind, DeclarationKind::Type | DeclarationKind::Method)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MarkerDirection {
    Implemented,
    Implementing,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ImplementationMarker {
    pub(super) direction: MarkerDirection,
    pub(super) name: Anchor,
    pub(super) count: usize,
}

#[derive(Clone, Debug, PartialEq)]
struct VisionLine {
    indent_columns: u32,
    name: Anchor,
    usages: Option<usize>,
    implementations: Option<usize>,
    author: Option<SharedString>,
}

struct VisionBlock {
    block_id: CustomBlockId,
    anchor: Anchor,
    line: VisionLine,
}

pub(super) struct CodeVisionState {
    pub(super) declarations: HashMap<BufferId, Vec<Declaration>>,
    blocks: HashMap<BufferId, Vec<VisionBlock>>,
    refresh_task: Task<()>,
    blame: Option<Entity<GitBlame>>,
    _blame_subscription: Option<Subscription>,
    pub(super) settings: Option<CodeVision>,
    retry_attempts: u32,
}

impl Default for CodeVisionState {
    fn default() -> Self {
        Self {
            declarations: HashMap::default(),
            blocks: HashMap::default(),
            refresh_task: Task::ready(()),
            blame: None,
            _blame_subscription: None,
            settings: None,
            retry_attempts: 0,
        }
    }
}

struct RequestOutcome {
    name_anchor: text::Anchor,
    usages: Option<Result<Option<Vec<Location>>, ()>>,
    implementations: Option<Result<Option<Vec<project::LocationLink>>, ()>>,
}

impl Editor {
    fn code_vision_applicable(&self, settings: &CodeVision, cx: &Context<Self>) -> bool {
        settings.enabled
            && (settings.usages || settings.implementations || settings.author)
            && self.lsp_data_enabled()
            && self.project.is_some()
            && self.buffer.read(cx).is_singleton()
    }

    pub(super) fn refresh_code_vision(&mut self, cx: &mut Context<Self>) {
        let mut settings = EditorSettings::get_global(cx).code_vision;
        let mut waiting_for_server = false;
        if let Some(project) = self.project.as_ref() {
            let project = project.read(cx);
            let lsp_store = project.lsp_store().read(cx);
            let supports_references = lsp_store
                .lsp_server_capabilities
                .values()
                .any(|capabilities| capabilities.references_provider.is_some());
            let supports_implementations = lsp_store
                .lsp_server_capabilities
                .values()
                .any(|capabilities| capabilities.implementation_provider.is_some());
            waiting_for_server = (settings.usages || settings.implementations)
                && !supports_references
                && project.language_server_statuses(cx).next().is_some();
            settings.usages &= supports_references;
            settings.implementations &= supports_implementations;
        }
        log::debug!("code vision refresh: {settings:?}, waiting_for_server={waiting_for_server}");
        if !self.code_vision_applicable(&settings, cx) {
            self.clear_code_vision(cx);
            return;
        }
        if waiting_for_server && self.code_vision.retry_attempts < MAX_RETRY_ATTEMPTS {
            self.code_vision.retry_attempts += 1;
            self.code_vision.refresh_task = cx.spawn(async move |editor, cx| {
                cx.background_executor().timer(RETRY_DELAY).await;
                editor
                    .update(cx, |editor, cx| editor.refresh_code_vision(cx))
                    .ok();
            });
            return;
        }
        let settings_changed = self.code_vision.settings != Some(settings);
        self.code_vision.settings = Some(settings);
        if settings.author {
            self.ensure_code_vision_blame(cx);
        } else {
            self.code_vision.blame = None;
            self.code_vision._blame_subscription = None;
        }
        if settings_changed {
            for declarations in self.code_vision.declarations.values_mut() {
                for declaration in declarations {
                    declaration.computed_version = None;
                }
            }
            self.rebuild_code_vision_blocks(cx);
        }

        self.code_vision.refresh_task = cx.spawn(async move |editor, cx| {
            cx.background_executor().timer(REFRESH_DEBOUNCE).await;
            run_refresh(editor, settings, cx).await;
        });
    }

    fn ensure_code_vision_blame(&mut self, cx: &mut Context<Self>) {
        if self.code_vision.blame.is_some() {
            return;
        }
        let Some(project) = self.project.clone() else {
            return;
        };
        let multi_buffer = self.buffer.clone();
        let blame = cx.new(|cx| GitBlame::new(multi_buffer, project, false, true, cx));
        self.code_vision._blame_subscription = Some(cx.observe(&blame, |editor, _, cx| {
            editor.rebuild_code_vision_blocks(cx);
        }));
        self.code_vision.blame = Some(blame);
    }

    pub(super) fn clear_code_vision(&mut self, cx: &mut Context<Self>) {
        self.code_vision.refresh_task = Task::ready(());
        self.code_vision.settings = None;
        self.code_vision.blame = None;
        self.code_vision._blame_subscription = None;
        self.code_vision.declarations.clear();
        let all_blocks = std::mem::take(&mut self.code_vision.blocks)
            .into_values()
            .flatten()
            .map(|block| block.block_id)
            .collect::<HashSet<_>>();
        if !all_blocks.is_empty() {
            self.remove_blocks(all_blocks, None, cx);
            cx.notify();
        }
    }

    pub(super) fn remove_invalid_code_vision(
        &mut self,
        buffer_ids: &[BufferId],
        buffers_removed: bool,
        snapshot: &MultiBufferSnapshot,
        cx: &mut Context<Self>,
    ) {
        let mut blocks_to_remove = HashSet::default();
        for buffer_id in buffer_ids {
            if buffers_removed || snapshot.buffer_for_id(*buffer_id).is_none() {
                self.code_vision.declarations.remove(buffer_id);
                if let Some(blocks) = self.code_vision.blocks.remove(buffer_id) {
                    blocks_to_remove.extend(blocks.into_iter().map(|block| block.block_id));
                }
            }
        }
        if !blocks_to_remove.is_empty() {
            self.remove_blocks(blocks_to_remove, None, cx);
        }
    }

    fn code_vision_targets(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(Entity<Buffer>, Task<Vec<OutlineItem<text::Anchor>>>)> {
        let buffer = self.buffer.read(cx).as_singleton()?;
        if !self.is_lsp_relevant(buffer.read(cx).file(), cx) {
            return None;
        }
        let buffer_id = buffer.read(cx).remote_id();
        let items = self.buffer_outline_items(buffer_id, cx);
        Some((buffer, items))
    }

    fn plan_code_vision(
        &mut self,
        buffer: &Entity<Buffer>,
        items: Vec<OutlineItem<text::Anchor>>,
        settings: &CodeVision,
        cx: &mut Context<Self>,
    ) -> Vec<text::Anchor> {
        let snapshot = buffer.read(cx).snapshot();
        let buffer_id = snapshot.remote_id();
        let version = snapshot.version().clone();

        let visible_rows = self
            .visible_buffer_ranges(cx)
            .into_iter()
            .find(|(visible_snapshot, _, _)| visible_snapshot.remote_id() == buffer_id)
            .map(|(_, range, _)| {
                snapshot.offset_to_point(range.start.0).row
                    ..snapshot.offset_to_point(range.end.0).row + 1
            });

        let mut previous: HashMap<usize, Declaration> = self
            .code_vision
            .declarations
            .remove(&buffer_id)
            .unwrap_or_default()
            .into_iter()
            .map(|declaration| (declaration.name_anchor.to_offset(&snapshot), declaration))
            .collect();

        let mut role_by_depth: Vec<Option<DeclarationRole>> = Vec::new();
        let mut declarations = Vec::new();
        let mut to_compute = Vec::new();
        for item in &items {
            role_by_depth.truncate(item.depth);
            let parent_role = item
                .depth
                .checked_sub(1)
                .and_then(|depth| role_by_depth.get(depth).copied().flatten());
            let name_start = item.selection_range.start.to_point(&snapshot);
            let name_end = item.selection_range.end.to_point(&snapshot);
            let classification = if name_start.row == name_end.row {
                let line_start = Point::new(name_start.row, 0);
                let line_end = Point::new(name_start.row, snapshot.line_len(name_start.row));
                let line: String = snapshot.text_for_range(line_start..line_end).collect();
                let before = line.get(..name_start.column as usize).unwrap_or_default();
                let after = line.get(name_end.column as usize..).unwrap_or_default();
                classify_declaration(before, after, item.depth, parent_role)
            } else {
                None
            };
            role_by_depth.resize(item.depth + 1, None);
            role_by_depth[item.depth] = classification.map(|(_, role)| role);

            let Some((kind, role)) = classification else {
                continue;
            };
            let item_row = item.range.start.to_point(&snapshot).row;
            let line_row = item
                .annotation_range
                .as_ref()
                .map(|range| range.start.to_point(&snapshot).row)
                .unwrap_or(item_row)
                .min(name_start.row);
            let line_anchor = snapshot.anchor_before(Point::new(line_row, 0));
            let name_offset = item.selection_range.start.to_offset(&snapshot);
            let declaration = match previous.remove(&name_offset) {
                Some(mut existing) => {
                    existing.name_anchor = item.selection_range.start;
                    existing.line_anchor = line_anchor;
                    existing.kind = kind;
                    existing.role = role;
                    existing
                }
                None => Declaration {
                    name_anchor: item.selection_range.start,
                    line_anchor,
                    kind,
                    role,
                    usages: None,
                    implementations: None,
                    computed_version: None,
                },
            };
            let is_visible = visible_rows
                .as_ref()
                .is_some_and(|rows| rows.contains(&name_start.row));
            let needs_request = settings.usages
                || (settings.implementations && declaration.queries_implementations());
            if is_visible && needs_request && declaration.computed_version.as_ref() != Some(&version)
            {
                to_compute.push(declaration.name_anchor);
            }
            declarations.push(declaration);
        }
        self.code_vision.declarations.insert(buffer_id, declarations);
        to_compute
    }

    fn start_code_vision_requests(
        &mut self,
        buffer: &Entity<Buffer>,
        names: &[text::Anchor],
        settings: &CodeVision,
        cx: &mut Context<Self>,
    ) -> Vec<Task<RequestOutcome>> {
        let Some(project) = self.project.clone() else {
            return Vec::new();
        };
        let buffer_id = buffer.read(cx).remote_id();
        let Some(declarations) = self.code_vision.declarations.get(&buffer_id) else {
            return Vec::new();
        };
        let mut tasks = Vec::new();
        for name in names {
            let Some(declaration) = declarations
                .iter()
                .find(|declaration| declaration.name_anchor == *name)
            else {
                continue;
            };
            let usages_task = settings.usages.then(|| {
                project.update(cx, |project, cx| project.references(buffer, *name, cx))
            });
            let implementations_task = (settings.implementations
                && declaration.queries_implementations())
            .then(|| {
                project.update(cx, |project, cx| project.implementations(buffer, *name, cx))
            });
            let name_anchor = *name;
            tasks.push(cx.background_spawn(async move {
                let usages = match usages_task {
                    Some(task) => Some(task.await.map_err(|error| {
                        log::debug!("code vision references request failed: {error:#}");
                    })),
                    None => None,
                };
                let implementations = match implementations_task {
                    Some(task) => Some(task.await.map_err(|error| {
                        log::debug!("code vision implementation request failed: {error:#}");
                    })),
                    None => None,
                };
                RequestOutcome {
                    name_anchor,
                    usages,
                    implementations,
                }
            }));
        }
        tasks
    }

    fn apply_code_vision_outcomes(
        &mut self,
        buffer: &Entity<Buffer>,
        version: &clock::Global,
        outcomes: Vec<RequestOutcome>,
        cx: &mut Context<Self>,
    ) -> bool {
        let snapshot = buffer.read(cx).snapshot();
        let buffer_id = snapshot.remote_id();
        let mut any_failed = false;
        let Some(declarations) = self.code_vision.declarations.get_mut(&buffer_id) else {
            return false;
        };
        for outcome in outcomes {
            if matches!(outcome.usages, Some(Ok(None)) | Some(Err(())))
                || matches!(outcome.implementations, Some(Err(())))
            {
                any_failed = true;
                continue;
            }
            let Some(declaration) = declarations
                .iter_mut()
                .find(|declaration| declaration.name_anchor == outcome.name_anchor)
            else {
                continue;
            };
            let name_offset = declaration.name_anchor.to_offset(&snapshot);
            let is_declaration_itself = |location_buffer: &Entity<Buffer>,
                                         range: &std::ops::Range<text::Anchor>|
             -> bool {
                location_buffer.read(cx).remote_id() == buffer_id
                    && range.start.to_offset(&snapshot) <= name_offset
                    && name_offset <= range.end.to_offset(&snapshot)
            };
            match outcome.usages {
                Some(Ok(Some(locations))) => {
                    declaration.usages = Some(
                        locations
                            .iter()
                            .filter(|location| !is_declaration_itself(&location.buffer, &location.range))
                            .count(),
                    );
                }
                Some(Ok(None)) => declaration.usages = None,
                Some(Err(())) | None => {}
            }
            match outcome.implementations {
                Some(Ok(Some(links))) => {
                    declaration.implementations = Some(
                        links
                            .iter()
                            .filter(|link| {
                                !is_declaration_itself(&link.target.buffer, &link.target.range)
                            })
                            .count(),
                    );
                }
                Some(Ok(None)) => declaration.implementations = None,
                Some(Err(())) | None => {}
            }
            declaration.computed_version = Some(version.clone());
        }
        self.rebuild_code_vision_blocks(cx);
        any_failed
    }

    fn code_vision_authors(
        &mut self,
        lookups: &[(BufferId, u32)],
        cx: &mut Context<Self>,
    ) -> Vec<Option<SharedString>> {
        let Some(blame) = self.code_vision.blame.clone() else {
            return vec![None; lookups.len()];
        };
        let rows = lookups
            .iter()
            .map(|(buffer_id, row)| RowInfo {
                buffer_id: Some(*buffer_id),
                buffer_row: Some(*row),
                ..Default::default()
            })
            .collect::<Vec<_>>();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or_default();
        blame.update(cx, |blame, cx| {
            blame
                .blame_for_rows(&rows, cx)
                .map(|entry| {
                    let (_, entry) = entry?;
                    if entry.sha.is_zero() {
                        return None;
                    }
                    let author = entry.author.as_deref()?;
                    let when = entry
                        .author_time
                        .map(|time| relative_time(now, time))
                        .unwrap_or_default();
                    Some(SharedString::from(format!("{author} {when}").trim().to_string()))
                })
                .collect()
        })
    }

    pub(super) fn implementation_markers(
        &self,
        range: std::ops::Range<DisplayRow>,
        snapshot: &EditorSnapshot,
    ) -> HashMap<DisplayRow, ImplementationMarker> {
        let mut markers = HashMap::default();
        let Some(settings) = self.code_vision.settings else {
            return markers;
        };
        if !settings.implementations {
            return markers;
        }
        let buffer_snapshot = snapshot.buffer_snapshot();
        for declarations in self.code_vision.declarations.values() {
            for declaration in declarations {
                let Some(count) = declaration.implementations.filter(|count| *count > 0) else {
                    continue;
                };
                let Some(name) = buffer_snapshot.anchor_in_excerpt(declaration.name_anchor) else {
                    continue;
                };
                let row = name.to_point(buffer_snapshot).to_display_point(snapshot).row();
                if !range.contains(&row) {
                    continue;
                }
                let direction = match declaration.role {
                    DeclarationRole::InterfaceLike => MarkerDirection::Implemented,
                    DeclarationRole::Concrete => MarkerDirection::Implementing,
                };
                markers.entry(row).or_insert(ImplementationMarker {
                    direction,
                    name,
                    count,
                });
            }
        }
        markers
    }

    pub(super) fn render_implementation_marker(
        &self,
        row: DisplayRow,
        marker: ImplementationMarker,
        cx: &mut Context<Self>,
    ) -> IconButton {
        let (icon, tooltip) = match marker.direction {
            MarkerDirection::Implemented => (
                IconName::ImplementationDown,
                count_label(
                    marker.count,
                    "implementation",
                    "implementations",
                    "no implementations",
                ),
            ),
            MarkerDirection::Implementing => (
                IconName::ImplementationUp,
                SharedString::from("Go to the interface this implements"),
            ),
        };
        let editor = cx.weak_entity();
        IconButton::new(("implementation marker", row.0 as usize), icon)
            .icon_size(IconSize::XSmall)
            .size(ui::ButtonSize::None)
            .icon_color(Color::Success)
            .style(ButtonStyle::Transparent)
            .on_click(move |_, window, cx| {
                show_for_declaration(
                    &editor,
                    marker.name,
                    DeclarationAction::Implementations,
                    window,
                    cx,
                );
            })
            .tooltip(ui::Tooltip::text(tooltip))
    }

    pub(super) fn rebuild_code_vision_blocks(&mut self, cx: &mut Context<Self>) {
        let Some(settings) = self.code_vision.settings else {
            return;
        };
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let tab_size = self.buffer.read(cx).language_settings(cx).tab_size.get();

        let mut lookups = Vec::new();
        let mut candidates = Vec::new();
        for (buffer_id, declarations) in &self.code_vision.declarations {
            let Some(buffer) = self.buffer.read(cx).buffer(*buffer_id) else {
                continue;
            };
            let buffer_snapshot = buffer.read(cx).snapshot();
            for declaration in declarations {
                let show_implementations = settings.implementations
                    && declaration.role == DeclarationRole::InterfaceLike
                    && declaration.implementations.is_some_and(|count| count > 0);
                let usages = settings.usages.then_some(declaration.usages).flatten();
                if usages.is_none() && !show_implementations && !settings.author {
                    continue;
                }
                let name_row = declaration.name_anchor.to_point(&buffer_snapshot).row;
                let line_row = declaration.line_anchor.to_point(&buffer_snapshot).row;
                let (Some(position), Some(name)) = (
                    snapshot.anchor_in_excerpt(declaration.line_anchor),
                    snapshot.anchor_in_excerpt(declaration.name_anchor),
                ) else {
                    continue;
                };
                let indent = buffer_snapshot.indent_size_for_line(line_row);
                let indent_columns = match indent.kind {
                    language::IndentKind::Space => indent.len,
                    language::IndentKind::Tab => indent.len * tab_size,
                };
                lookups.push((*buffer_id, name_row));
                candidates.push((
                    position,
                    VisionLine {
                        indent_columns,
                        name,
                        usages,
                        implementations: show_implementations
                            .then_some(declaration.implementations)
                            .flatten(),
                        author: None,
                    },
                ));
            }
        }

        let authors = if settings.author {
            self.code_vision_authors(&lookups, cx)
        } else {
            vec![None; lookups.len()]
        };

        let mut desired: HashMap<MultiBufferRow, (Anchor, VisionLine)> = HashMap::default();
        for ((position, mut line), author) in candidates.into_iter().zip(authors) {
            line.author = author;
            if line.usages.is_none() && line.implementations.is_none() && line.author.is_none() {
                continue;
            }
            let row = MultiBufferRow(position.to_point(&snapshot).row);
            desired.entry(row).or_insert((position, line));
        }

        let editor_handle = cx.entity().downgrade();
        let old_blocks = std::mem::take(&mut self.code_vision.blocks)
            .into_values()
            .flatten()
            .collect::<Vec<_>>();

        let mut kept_blocks = Vec::new();
        let mut blocks_to_remove = HashSet::default();
        let mut renderers_to_replace = HashMap::default();
        for old in old_blocks {
            let row = MultiBufferRow(old.anchor.to_point(&snapshot).row);
            match desired.remove(&row) {
                None => {
                    blocks_to_remove.insert(old.block_id);
                }
                Some((_, line)) if line == old.line => kept_blocks.push(old),
                Some((_, line)) => {
                    renderers_to_replace.insert(
                        old.block_id,
                        build_renderer(line.clone(), editor_handle.clone()),
                    );
                    kept_blocks.push(VisionBlock { line, ..old });
                }
            }
        }

        let mut properties = Vec::new();
        let mut metadata = Vec::new();
        for (_, (position, line)) in desired {
            properties.push(BlockProperties {
                placement: BlockPlacement::Above(position),
                height: Some(1),
                style: BlockStyle::Spacer,
                render: build_renderer(line.clone(), editor_handle.clone()),
                priority: 0,
            });
            metadata.push((position, line));
        }

        let changed = !blocks_to_remove.is_empty()
            || !renderers_to_replace.is_empty()
            || !properties.is_empty();
        if !blocks_to_remove.is_empty() {
            self.remove_blocks(blocks_to_remove, None, cx);
        }
        if !renderers_to_replace.is_empty() {
            self.replace_blocks(renderers_to_replace, None, cx);
        }
        if !properties.is_empty() {
            let block_ids = self.insert_blocks(properties, None, cx);
            for (block_id, (anchor, line)) in block_ids.into_iter().zip(metadata) {
                kept_blocks.push(VisionBlock {
                    block_id,
                    anchor,
                    line,
                });
            }
        }

        let mut blocks_by_buffer: HashMap<BufferId, Vec<VisionBlock>> = HashMap::default();
        for block in kept_blocks {
            let buffer_id = block
                .anchor
                .raw_text_anchor()
                .map(|anchor| anchor.buffer_id);
            if let Some(buffer_id) = buffer_id {
                blocks_by_buffer.entry(buffer_id).or_default().push(block);
            }
        }
        self.code_vision.blocks = blocks_by_buffer;
        if changed {
            cx.notify();
        }
    }
}

async fn run_refresh(
    editor: WeakEntity<Editor>,
    settings: CodeVision,
    cx: &mut gpui::AsyncApp,
) {
    let Ok(Some((buffer, items_task))) =
        editor.update(cx, |editor, cx| editor.code_vision_targets(cx))
    else {
        return;
    };
    let items = items_task.await;
    log::debug!("code vision outline items: {}", items.len());
    let Ok((to_compute, version)) = editor.update(cx, |editor, cx| {
        let version = buffer.read(cx).version();
        (
            editor.plan_code_vision(&buffer, items, &settings, cx),
            version,
        )
    }) else {
        return;
    };
    log::debug!("code vision declarations to compute: {}", to_compute.len());
    editor
        .update(cx, |editor, cx| editor.rebuild_code_vision_blocks(cx))
        .ok();

    let mut any_failed = false;
    for chunk in to_compute.chunks(CONCURRENT_REQUESTS) {
        let Ok(tasks) = editor.update(cx, |editor, cx| {
            editor.start_code_vision_requests(&buffer, chunk, &settings, cx)
        }) else {
            return;
        };
        let outcomes = join_all(tasks).await;
        let Ok(failed) = editor.update(cx, |editor, cx| {
            editor.apply_code_vision_outcomes(&buffer, &version, outcomes, cx)
        }) else {
            return;
        };
        any_failed |= failed;
    }

    let retry = editor.update(cx, |editor, _| {
        if any_failed && editor.code_vision.retry_attempts < MAX_RETRY_ATTEMPTS {
            editor.code_vision.retry_attempts += 1;
            true
        } else {
            if !any_failed {
                editor.code_vision.retry_attempts = 0;
            }
            false
        }
    });
    if retry.unwrap_or(false) {
        cx.background_executor().timer(RETRY_DELAY).await;
        editor
            .update(cx, |editor, cx| editor.refresh_code_vision(cx))
            .ok();
    }
}

/// Decides whether an outline entry deserves a code vision line, and how it
/// should be treated. `before` and `after` are the text on the declaration's
/// line on either side of its name; the classification is deliberately
/// language-agnostic because outline items carry no symbol kind.
pub(super) fn classify_declaration(
    before: &str,
    after: &str,
    depth: usize,
    parent_role: Option<DeclarationRole>,
) -> Option<(DeclarationKind, DeclarationRole)> {
    const TYPE_KEYWORDS: &[&str] = &[
        "type",
        "struct",
        "interface",
        "trait",
        "enum",
        "class",
        "union",
        "protocol",
        "record",
    ];
    const INTERFACE_KEYWORDS: &[&str] = &["interface", "trait", "protocol"];
    const FUNCTION_KEYWORDS: &[&str] = &["func", "fn", "def", "function", "fun", "sub"];
    const VARIABLE_KEYWORDS: &[&str] = &["var", "const", "let", "val", "static"];

    let words = |text: &str| -> Vec<String> {
        text.split(|character: char| !(character.is_alphanumeric() || character == '_'))
            .filter(|word| !word.is_empty())
            .map(str::to_string)
            .collect()
    };
    let before_words = words(before);
    let after_trimmed = after.trim_start();
    let after_first_word = words(after_trimmed.split_whitespace().next().unwrap_or(""))
        .into_iter()
        .next()
        .unwrap_or_default();

    let has_before = |keywords: &[&str]| {
        before_words
            .iter()
            .any(|word| keywords.contains(&word.as_str()))
    };

    if before_words
        .first()
        .is_some_and(|word| VARIABLE_KEYWORDS.contains(&word.as_str()))
    {
        return None;
    }

    let is_type = has_before(TYPE_KEYWORDS)
        || matches!(after_first_word.as_str(), "struct" | "interface");
    if is_type {
        let interface_like = has_before(INTERFACE_KEYWORDS)
            || after_first_word == "interface"
            || matches!(after_first_word.as_str(), "trait" | "protocol");
        let role = if interface_like {
            DeclarationRole::InterfaceLike
        } else {
            DeclarationRole::Concrete
        };
        return Some((DeclarationKind::Type, role));
    }

    let call_follows = after_trimmed.starts_with('(')
        || (after_trimmed.starts_with(['<', '[']) && after_trimmed.contains('('));
    let is_function = has_before(FUNCTION_KEYWORDS) || call_follows;
    if !is_function {
        return None;
    }

    let is_method = depth > 0
        || before.trim_start().starts_with("func (")
        || before.trim_start().starts_with("func(");
    let kind = if is_method {
        DeclarationKind::Method
    } else {
        DeclarationKind::Function
    };
    let role = match parent_role {
        Some(DeclarationRole::InterfaceLike) => DeclarationRole::InterfaceLike,
        _ => DeclarationRole::Concrete,
    };
    Some((kind, role))
}

fn relative_time(now: i64, then: i64) -> String {
    let seconds = (now - then).max(0);
    let plural = |count: i64, unit: &str| {
        if count == 1 {
            format!("1 {unit} ago")
        } else {
            format!("{count} {unit}s ago")
        }
    };
    match seconds {
        0..=59 => "just now".to_string(),
        60..=3599 => plural(seconds / 60, "minute"),
        3600..=86_399 => plural(seconds / 3600, "hour"),
        86_400..=2_591_999 => plural(seconds / 86_400, "day"),
        2_592_000..=31_535_999 => plural(seconds / 2_592_000, "month"),
        _ => plural(seconds / 31_536_000, "year"),
    }
}

fn count_label(count: usize, singular: &str, plural: &str, empty: &str) -> SharedString {
    match count {
        0 => SharedString::from(empty.to_string()),
        1 => SharedString::from(format!("1 {singular}")),
        _ => SharedString::from(format!("{count} {plural}")),
    }
}

fn build_renderer(line: VisionLine, editor: WeakEntity<Editor>) -> RenderBlock {
    Arc::new(move |cx| {
        let font = theme_settings::ThemeSettings::get_global(cx.app).ui_font.clone();
        let font_size = cx
            .editor_style
            .text
            .font_size
            .to_pixels(cx.window.rem_size())
            * 0.85;
        let colors = cx.app.theme().colors();
        let muted = colors
            .editor_code_lens_foreground
            .unwrap_or(colors.text_muted);
        let hover = colors.text;

        let clickable = |id: &'static str,
                         label: SharedString,
                         on_click: Box<dyn Fn(&mut Window, &mut gpui::App)>|
         -> AnyElement {
            div()
                .id(id)
                .font(font.clone())
                .text_size(font_size)
                .text_color(muted)
                .cursor_pointer()
                .hover(move |style| style.text_color(hover))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| on_click(window, cx))
                .child(label)
                .into_any_element()
        };

        let mut children: Vec<AnyElement> = Vec::new();
        let separator = |font: gpui::Font| {
            div()
                .font(font)
                .text_size(font_size)
                .text_color(muted)
                .child(LINE_SEPARATOR_WIDTH)
                .into_any_element()
        };

        if let Some(usages) = line.usages {
            let editor = editor.clone();
            let name = line.name;
            children.push(clickable(
                "code-vision-usages",
                count_label(usages, "usage", "usages", "no usages"),
                Box::new(move |window, cx| {
                    show_for_declaration(&editor, name, DeclarationAction::Usages, window, cx);
                }),
            ));
        }
        if let Some(implementations) = line.implementations {
            if !children.is_empty() {
                children.push(separator(font.clone()));
            }
            let editor = editor.clone();
            let name = line.name;
            children.push(clickable(
                "code-vision-implementations",
                count_label(
                    implementations,
                    "implementation",
                    "implementations",
                    "no implementations",
                ),
                Box::new(move |window, cx| {
                    show_for_declaration(
                        &editor,
                        name,
                        DeclarationAction::Implementations,
                        window,
                        cx,
                    );
                }),
            ));
        }
        if let Some(author) = line.author.clone() {
            if !children.is_empty() {
                children.push(separator(font.clone()));
            }
            children.push(
                h_flex()
                    .gap_1()
                    .items_center()
                    .font(font.clone())
                    .text_size(font_size)
                    .text_color(muted)
                    .child(
                        Icon::new(IconName::Person)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(author)
                    .into_any_element(),
            );
        }

        div()
            .id(cx.block_id)
            .pl(cx.em_width * (line.indent_columns as f32 + 0.5))
            .h_full()
            .flex()
            .flex_row()
            .items_end()
            .children(children)
            .into_any_element()
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DeclarationAction {
    Usages,
    Implementations,
}

pub(super) fn show_for_declaration(
    editor: &WeakEntity<Editor>,
    name: Anchor,
    action: DeclarationAction,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    let Some(editor) = editor.upgrade() else {
        return;
    };
    let focus_handle = editor.update(cx, |editor, cx| {
        editor.change_selections(SelectionEffects::default(), window, cx, |selections| {
            selections.select_anchor_ranges([name..name]);
        });
        editor.focus_handle(cx)
    });
    window.focus(&focus_handle, cx);
    match action {
        DeclarationAction::Usages => focus_handle.dispatch_action(
            &FindAllReferences {
                always_open_multibuffer: true,
                open_results_in: Some(OpenResultsIn::Picker),
            },
            window,
            cx,
        ),
        DeclarationAction::Implementations => focus_handle.dispatch_action(
            &GoToImplementation {
                open_results_in: Some(OpenResultsIn::Picker),
            },
            window,
            cx,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt as _;

    #[test]
    fn classifies_go_declarations() {
        assert_eq!(
            classify_declaration("type ", " interface {", 0, None),
            Some((DeclarationKind::Type, DeclarationRole::InterfaceLike))
        );
        assert_eq!(
            classify_declaration("type ", " struct {", 0, None),
            Some((DeclarationKind::Type, DeclarationRole::Concrete))
        );
        assert_eq!(
            classify_declaration("\t", " interface {", 1, None),
            Some((DeclarationKind::Type, DeclarationRole::InterfaceLike))
        );
        assert_eq!(
            classify_declaration("\t", "() float64", 1, Some(DeclarationRole::InterfaceLike)),
            Some((DeclarationKind::Method, DeclarationRole::InterfaceLike))
        );
        assert_eq!(
            classify_declaration("func (c *Circle) ", "() float64 {", 0, None),
            Some((DeclarationKind::Method, DeclarationRole::Concrete))
        );
        assert_eq!(
            classify_declaration("func ", "(x int) int {", 0, None),
            Some((DeclarationKind::Function, DeclarationRole::Concrete))
        );
        assert_eq!(classify_declaration("\t", " string", 1, None), None);
        assert_eq!(classify_declaration("var ", " = 3", 0, None), None);
        assert_eq!(classify_declaration("const ", " = 3", 0, None), None);
    }

    #[test]
    fn classifies_rust_declarations() {
        assert_eq!(
            classify_declaration("pub trait ", " {", 0, None),
            Some((DeclarationKind::Type, DeclarationRole::InterfaceLike))
        );
        assert_eq!(
            classify_declaration("pub struct ", " {", 0, None),
            Some((DeclarationKind::Type, DeclarationRole::Concrete))
        );
        assert_eq!(
            classify_declaration("    pub fn ", "(&self) -> u32 {", 1, None),
            Some((DeclarationKind::Method, DeclarationRole::Concrete))
        );
    }

    #[test]
    fn formats_relative_time() {
        assert_eq!(relative_time(1000, 990), "just now");
        assert_eq!(relative_time(10_000, 10_000 - 120), "2 minutes ago");
        assert_eq!(relative_time(100_000, 100_000 - 86_400), "1 day ago");
        assert_eq!(relative_time(100_000_000, 100_000_000 - 70_000_000), "2 years ago");
    }

    #[test]
    fn labels_counts() {
        assert_eq!(count_label(0, "usage", "usages", "no usages"), "no usages");
        assert_eq!(count_label(1, "usage", "usages", "no usages"), "1 usage");
        assert_eq!(count_label(4, "usage", "usages", "no usages"), "4 usages");
    }

    #[gpui::test]
    async fn test_code_vision_counts_usages_excluding_the_declaration(cx: &mut gpui::TestAppContext) {
        use crate::{
            editor_tests::init_test,
            test::editor_lsp_test_context::EditorLspTestContext,
        };

        init_test(cx, |_| {});
        let mut cx = EditorLspTestContext::new_rust(
            lsp::ServerCapabilities {
                references_provider: Some(lsp::OneOf::Left(true)),
                ..lsp::ServerCapabilities::default()
            },
            cx,
        )
        .await;
        cx.update_editor(|editor, window, cx| editor.set_visible_line_count(20.0, window, cx));

        let mut references =
            cx.set_request_handler::<lsp::request::References, _, _>(move |url, _, _| async move {
                let location = |row: u32, start: u32, end: u32| lsp::Location {
                    uri: url.clone(),
                    range: lsp::Range::new(lsp::Position::new(row, start), lsp::Position::new(row, end)),
                };
                Ok(Some(vec![location(0, 3, 8), location(3, 4, 9), location(4, 4, 9)]))
            });

        cx.set_state("fn hello() {}\n\nfn caller() {\n    hello();\n    hello();\n}ˇ");
        references.next().await;
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();

        cx.editor(|editor, _, cx| {
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            let usages = editor
                .code_vision
                .declarations
                .values()
                .flatten()
                .map(|declaration| {
                    (
                        declaration.name_anchor.to_point(&snapshot.as_singleton().expect("singleton")).row,
                        declaration.usages,
                    )
                })
                .collect::<Vec<_>>();
            assert!(
                usages.contains(&(0, Some(2))),
                "hello should have two usages once its own declaration is excluded, got {usages:?}"
            );
        });
    }
}
