use std::{ops::Range, sync::Arc, time::Duration};

use collections::{HashMap, HashSet};
use futures::{FutureExt as _, StreamExt as _, future::LocalBoxFuture, select_biased, stream};
use git::blame::BlameEntry;
use gpui::{
    AsyncApp, Entity, Focusable as _, ImageSource, MouseButton, Resource, SharedString,
    Subscription, Task, WeakEntity, img, svg,
};
use itertools::Itertools as _;
use language::{Buffer, BufferId, BufferSnapshot, OutlineItem};
use multi_buffer::{Anchor, MultiBufferRow, MultiBufferSnapshot, ToPoint as _};
use project::Project;
use settings::{OpenResultsIn, Settings as _};
use text::{Point, ToOffset as _, ToPoint as _};
use time::{OffsetDateTime, UtcOffset};
use ui::{Context, Tooltip, Window, div, prelude::*};

use crate::{
    DisplayPoint, DisplayRow, Editor, EditorSettings, EditorSnapshot, GitBlame, GotoDefinitionKind,
    SelectionEffects,
    actions::FindAllReferences,
    display_map::{
        BlockPlacement, BlockProperties, BlockStyle, CustomBlockId, RenderBlock,
        ToDisplayPoint as _,
    },
    editor_settings::CodeVision,
    hover_links::{DefinitionLocations, OpenDefinitionLocations},
    inheritance_markers::{
        InheritanceMarker, MarkerCandidate, MarkerKind, SuperLookup, TypeScope, classify_item,
        find_inheritors, find_super_methods, find_supers, marker_candidate,
    },
};

const REFRESH_DEBOUNCE: Duration = Duration::from_millis(350);
const CONCURRENT_REQUESTS: usize = 8;
const ANSWER_BATCH_DELAY: Duration = Duration::from_millis(50);
const RETRY_DELAY: Duration = Duration::from_secs(3);
const MAX_RETRY_ATTEMPTS: u32 = 8;
/// How long the gutter keeps the room of icons that are gone, so that icons which come back
/// after an edit do not shift the text twice.
const ICON_AREA_SETTLE_DELAY: Duration = Duration::from_secs(2);

const ROW_HEIGHT: Pixels = px(16.);
const ROW_INSET: Pixels = px(2.5);
const ROW_ITEM_GAP: Pixels = px(12.);
const AUTHOR_ICON_SIZE: Pixels = px(10.);

pub(super) const ICON_AREA_LEADING: Pixels = px(9.);
const ICON_AREA_TRAILING: Pixels = px(1.);
pub(super) const ICON_GAP: Pixels = px(2.);

pub(super) fn gutter_icon_size(editor_font_size: Pixels) -> Pixels {
    (editor_font_size + px(1.)).clamp(px(10.), px(32.))
}

/// The room for `slots` icons between the line numbers and the fold arrows.
pub(super) fn icon_area_width(slots: usize, editor_font_size: Pixels) -> Pixels {
    if slots == 0 {
        return Pixels::ZERO;
    }
    ICON_AREA_LEADING
        + gutter_icon_size(editor_font_size) * slots as f32
        + ICON_GAP * (slots - 1) as f32
        + ICON_AREA_TRAILING
}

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
    name_anchor: text::Anchor,
    line_anchor: text::Anchor,
    range: Range<text::Anchor>,
    /// `None` for an entry that only carries gutter icons, such as a Rust `impl` block.
    kind: Option<DeclarationKind>,
    candidate: Option<MarkerCandidate>,
    author: Option<AuthorSummary>,
    usages: Option<usize>,
    inheritors: Option<Arc<InheritanceMarker>>,
    supers: Option<Arc<InheritanceMarker>>,
    computed: ComputedVersions,
}

/// The text versions that the answers belong to. Kept apart so that one failing request does
/// not discard the others.
#[derive(Clone, Debug, Default)]
struct ComputedVersions {
    usages: Option<clock::Global>,
    inheritors: Option<clock::Global>,
    supers: Option<clock::Global>,
}

impl Declaration {
    fn is_inheritable(&self) -> bool {
        self.candidate
            .as_ref()
            .is_some_and(|candidate| candidate.is_inheritable)
    }

    fn super_lookup(&self) -> SuperLookup {
        self.candidate
            .as_ref()
            .map_or(SuperLookup::None, |candidate| candidate.supers)
    }

    /// The icons of its line, those pointing down first.
    fn markers(&self) -> impl Iterator<Item = &Arc<InheritanceMarker>> {
        self.inheritors.iter().chain(&self.supers)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AuthorSummary {
    /// Everyone who changed the declaration, latest change first.
    authors: Vec<SharedString>,
    /// When the first author last changed it, in seconds since the epoch.
    time: Option<i64>,
}

impl AuthorSummary {
    fn new<'a>(entries: impl IntoIterator<Item = &'a BlameEntry>) -> Option<Self> {
        let mut latest: Vec<(&str, i64)> = Vec::new();
        for entry in entries {
            if entry.sha.is_zero() {
                continue;
            }
            let Some(author) = entry.author.as_deref().filter(|author| !author.is_empty()) else {
                continue;
            };
            let time = entry.author_time.unwrap_or_default();
            match latest.iter_mut().find(|(name, _)| *name == author) {
                Some((_, latest_time)) => *latest_time = time.max(*latest_time),
                None => latest.push((author, time)),
            }
        }
        latest.sort_by_key(|(_, time)| std::cmp::Reverse(*time));
        let (_, time) = *latest.first()?;
        Some(Self {
            authors: latest
                .into_iter()
                .map(|(author, _)| SharedString::from(author.to_string()))
                .collect(),
            time: (time > 0).then_some(time),
        })
    }

    fn date(&self) -> Option<OffsetDateTime> {
        let date = OffsetDateTime::from_unix_timestamp(self.time?).ok()?;
        Some(date.to_offset(UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC)))
    }

    fn label(&self) -> String {
        let mut label = self.authors.iter().take(1).join("");
        if self.authors.len() > 1 {
            label.push_str(&format!(" +{}", self.authors.len() - 1));
        }
        if let Some(date) = self.date() {
            label.push(' ');
            label.push_str(&time_format::format_date(date, date, false));
        }
        label
    }

    fn tooltip(&self) -> String {
        let mut tooltip = format!("Last changed by {}", self.authors.iter().take(1).join(""));
        if let Some(date) = self.date() {
            tooltip.push_str(" on ");
            tooltip.push_str(&time_format::format_date_medium(date, date, false));
        }
        if self.authors.len() > 1 {
            tooltip.push_str("; also ");
            tooltip.push_str(&self.authors.iter().skip(1).join(", "));
        }
        tooltip
    }
}

#[derive(Clone, Debug, PartialEq)]
struct VisionLine {
    indent_columns: u32,
    name: Anchor,
    title: SharedString,
    usages: Option<usize>,
    inheritors: Option<(SharedString, Arc<InheritanceMarker>)>,
    author: Option<AuthorSummary>,
}

struct VisionBlock {
    block_id: CustomBlockId,
    anchor: Anchor,
    line: VisionLine,
}

pub(super) struct CodeVisionState {
    declarations: HashMap<BufferId, Vec<Declaration>>,
    blocks: HashMap<BufferId, Vec<VisionBlock>>,
    refresh_task: Task<()>,
    blame: Option<Entity<GitBlame>>,
    _blame_subscription: Option<Subscription>,
    settings: Option<CodeVision>,
    retry_attempts: u32,
    icon_slots: usize,
    narrow_icon_area_task: Option<Task<()>>,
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
            icon_slots: 0,
            narrow_icon_area_task: None,
        }
    }
}

impl CodeVisionState {
    /// How many icons the gutter has room for beside each line number.
    pub(super) fn icon_slots(&self) -> usize {
        self.icon_slots
    }
}

enum Lookup {
    Usages(text::Anchor),
    Inheritors(text::Anchor, MarkerCandidate),
    Supers(text::Anchor, MarkerCandidate),
    SuperMethods {
        owner: text::Anchor,
        methods: Vec<(text::Anchor, MarkerCandidate)>,
    },
}

enum Answer {
    Usages(text::Anchor, Option<usize>),
    Inheritors(text::Anchor, Option<Arc<InheritanceMarker>>),
    Supers(text::Anchor, Option<Arc<InheritanceMarker>>),
    Failed,
}

#[derive(Clone, Copy, Default)]
struct Unanswered {
    failed: bool,
    server_busy: bool,
}

impl Lookup {
    async fn run(
        self,
        project: Entity<Project>,
        buffer: Entity<Buffer>,
        mut cx: AsyncApp,
    ) -> Vec<Answer> {
        let cx = &mut cx;
        let answers = match self {
            Self::Usages(name) => count_usages(&project, &buffer, name, cx)
                .await
                .map(|usages| vec![Answer::Usages(name, usages)]),
            Self::Inheritors(name, candidate) => {
                find_inheritors(&project, &buffer, name, &candidate, cx)
                    .await
                    .map(|marker| vec![Answer::Inheritors(name, marker.map(Arc::new))])
            }
            Self::Supers(name, candidate) => find_supers(&project, &buffer, name, &candidate, cx)
                .await
                .map(|marker| vec![Answer::Supers(name, marker.map(Arc::new))]),
            Self::SuperMethods { owner, methods } => {
                find_super_methods(&project, &buffer, owner, methods, cx)
                    .await
                    .map(|markers| {
                        markers
                            .into_iter()
                            .map(|(name, marker)| Answer::Supers(name, marker.map(Arc::new)))
                            .collect()
                    })
            }
        };
        answers.unwrap_or_else(|error| {
            log::debug!("code vision request failed: {error:#}");
            vec![Answer::Failed]
        })
    }
}

/// The references to the declaration at `name` without the declaration itself, or `None` when
/// no server took the request.
async fn count_usages(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    name: text::Anchor,
    cx: &mut AsyncApp,
) -> anyhow::Result<Option<usize>> {
    let locations = project
        .update(cx, |project, cx| project.references(buffer, name, cx))
        .await?;
    Ok(locations.map(|locations| {
        buffer.read_with(cx, |buffer, cx| {
            let name_offset = name.to_offset(buffer);
            locations
                .iter()
                .filter(|location| {
                    let is_declaration = location.buffer.read(cx).remote_id() == buffer.remote_id()
                        && location.range.start.to_offset(buffer) <= name_offset
                        && name_offset <= location.range.end.to_offset(buffer);
                    !is_declaration
                })
                .count()
        })
    }))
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
            let supports_implementations =
                lsp_store
                    .lsp_server_capabilities
                    .values()
                    .any(|capabilities| {
                        capabilities.implementation_provider.is_some()
                            || capabilities.declaration_provider.is_some()
                            || lsp::supports_type_hierarchy(capabilities)
                    });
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
                    declaration.computed = ComputedVersions::default();
                }
            }
            self.rebuild_code_vision_blocks(cx);
        }

        self.code_vision.refresh_task = cx.spawn(async move |editor, cx| {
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
            editor.update_code_vision_authors(cx);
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
        self.code_vision.icon_slots = 0;
        self.code_vision.narrow_icon_area_task = None;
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

    fn update_code_vision_declarations(
        &mut self,
        buffer: &Entity<Buffer>,
        items: Vec<OutlineItem<text::Anchor>>,
        cx: &mut Context<Self>,
    ) {
        let snapshot = buffer.read(cx).snapshot();
        let buffer_id = snapshot.remote_id();
        let mut previous: HashMap<usize, Declaration> = self
            .code_vision
            .declarations
            .remove(&buffer_id)
            .unwrap_or_default()
            .into_iter()
            .map(|declaration| (declaration.name_anchor.to_offset(&snapshot), declaration))
            .collect();

        let mut scopes: Vec<Option<TypeScope>> = Vec::new();
        let mut declarations = Vec::new();
        for item in &items {
            scopes.resize(item.depth, None);
            let parent = scopes.last().and_then(|scope| scope.as_ref());
            let classification = classify_item(item, parent.map(TypeScope::role), &snapshot);
            let kind = classification.map(|(kind, _)| kind);
            let scope = TypeScope::new(item, classification, &snapshot);
            let candidate = marker_candidate(item, kind, scope.as_ref(), parent, &snapshot);
            scopes.push(scope);
            if kind.is_none() && candidate.is_none() {
                continue;
            }

            let line_anchor =
                snapshot.anchor_before(Point::new(declaration_row(item, &snapshot), 0));
            let name_offset = item.selection_range.start.to_offset(&snapshot);
            let mut declaration = previous
                .remove(&name_offset)
                .unwrap_or_else(|| Declaration {
                    name_anchor: item.selection_range.start,
                    line_anchor,
                    range: item.range.clone(),
                    kind,
                    candidate: None,
                    author: None,
                    usages: None,
                    inheritors: None,
                    supers: None,
                    computed: ComputedVersions::default(),
                });
            declaration.name_anchor = item.selection_range.start;
            declaration.line_anchor = line_anchor;
            declaration.range = item.range.clone();
            declaration.kind = kind;
            declaration.candidate = candidate;
            if !declaration.is_inheritable() {
                declaration.inheritors = None;
            }
            if declaration.super_lookup() == SuperLookup::None {
                declaration.supers = None;
            }
            declarations.push(declaration);
        }
        // Looked up by position for every frame.
        declarations.sort_by(|left, right| left.name_anchor.cmp(&right.name_anchor, &snapshot));
        self.code_vision
            .declarations
            .insert(buffer_id, declarations);
        self.update_code_vision_authors(cx);
    }

    /// The requests for the declarations on screen that have no answer for the current text.
    fn plan_code_vision(
        &mut self,
        buffer: &Entity<Buffer>,
        settings: &CodeVision,
        cx: &mut Context<Self>,
    ) -> Vec<Lookup> {
        let snapshot = buffer.read(cx).snapshot();
        let buffer_id = snapshot.remote_id();
        let version = Some(snapshot.version());
        let Some(visible_rows) = self
            .visible_buffer_ranges(cx)
            .into_iter()
            .find(|(visible_snapshot, _, _)| visible_snapshot.remote_id() == buffer_id)
            .map(|(_, range, _)| {
                snapshot.offset_to_point(range.start.0).row
                    ..snapshot.offset_to_point(range.end.0).row + 1
            })
        else {
            return Vec::new();
        };
        let Some(declarations) = self.code_vision.declarations.get(&buffer_id) else {
            return Vec::new();
        };

        let mut lookups = Vec::new();
        let mut owners = Vec::new();
        for declaration in declarations {
            let name = declaration.name_anchor;
            if !visible_rows.contains(&name.to_point(&snapshot).row) {
                continue;
            }
            if settings.usages
                && declaration.kind.is_some()
                && declaration.computed.usages.as_ref() != version
            {
                lookups.push(Lookup::Usages(name));
            }
            if !settings.implementations {
                continue;
            }
            let Some(candidate) = &declaration.candidate else {
                continue;
            };
            if candidate.is_inheritable && declaration.computed.inheritors.as_ref() != version {
                lookups.push(Lookup::Inheritors(name, candidate.clone()));
            }
            if declaration.computed.supers.as_ref() != version {
                match candidate.supers {
                    SuperLookup::None => {}
                    SuperLookup::TypeHierarchy(owner) => {
                        if !owners.contains(&owner) {
                            owners.push(owner);
                        }
                    }
                    SuperLookup::Implementation
                    | SuperLookup::Definition(_)
                    | SuperLookup::Declaration => {
                        lookups.push(Lookup::Supers(name, candidate.clone()));
                    }
                }
            }
        }
        for owner in owners {
            // Methods below the screen are answered along, as they cost no further request.
            let methods = declarations
                .iter()
                .filter(|declaration| {
                    declaration.super_lookup() == SuperLookup::TypeHierarchy(owner)
                        && declaration.computed.supers.as_ref() != version
                })
                .filter_map(|declaration| {
                    Some((declaration.name_anchor, declaration.candidate.clone()?))
                })
                .collect();
            lookups.push(Lookup::SuperMethods { owner, methods });
        }
        lookups
    }

    /// Whether a server that code vision asks is still loading the project, when it answers
    /// with nothing instead of an error.
    fn is_code_vision_server_busy(&self, cx: &gpui::App) -> bool {
        let Some(project) = self.project.as_ref() else {
            return false;
        };
        let lsp_store = project.read(cx).lsp_store().read(cx);
        lsp_store
            .language_server_statuses()
            .any(|(server_id, status)| {
                let is_asked = lsp_store
                    .lsp_server_capabilities
                    .get(&server_id)
                    .is_some_and(|capabilities| {
                        capabilities.references_provider.is_some()
                            || capabilities.implementation_provider.is_some()
                    });
                is_asked
                    && status
                        .pending_work
                        .values()
                        .any(|progress| !progress.is_disk_based_diagnostics_progress)
            })
    }

    fn apply_code_vision_answers(
        &mut self,
        buffer: &Entity<Buffer>,
        version: &clock::Global,
        answers: Vec<Answer>,
        cx: &mut Context<Self>,
    ) -> Unanswered {
        let mut unanswered = Unanswered::default();
        let is_server_busy = self.is_code_vision_server_busy(cx);
        let buffer_id = buffer.read(cx).remote_id();
        let Some(declarations) = self.code_vision.declarations.get_mut(&buffer_id) else {
            return unanswered;
        };
        for answer in answers {
            let (name, is_empty) = match &answer {
                Answer::Failed | Answer::Usages(_, None) => {
                    unanswered.failed = true;
                    continue;
                }
                Answer::Usages(name, Some(usages)) => (*name, *usages == 0),
                Answer::Inheritors(name, marker) | Answer::Supers(name, marker) => {
                    (*name, marker.is_none())
                }
            };
            let Some(declaration) = declarations
                .iter_mut()
                .find(|declaration| declaration.name_anchor == name)
            else {
                continue;
            };
            let computed_version = if is_empty && is_server_busy {
                unanswered.server_busy = true;
                None
            } else {
                Some(version.clone())
            };
            match answer {
                Answer::Usages(_, usages) => {
                    declaration.usages = usages;
                    declaration.computed.usages = computed_version;
                }
                Answer::Inheritors(_, marker) => {
                    declaration.inheritors = marker;
                    declaration.computed.inheritors = computed_version;
                }
                Answer::Supers(_, marker) => {
                    declaration.supers = marker;
                    declaration.computed.supers = computed_version;
                }
                Answer::Failed => {}
            }
        }
        self.rebuild_code_vision_blocks(cx);
        unanswered
    }

    fn update_code_vision_authors(&mut self, cx: &mut Context<Self>) {
        let Some(blame) = self.code_vision.blame.clone() else {
            return;
        };
        for (buffer_id, declarations) in &mut self.code_vision.declarations {
            let Some(buffer) = self.buffer.read(cx).buffer(*buffer_id) else {
                continue;
            };
            let snapshot = buffer.read(cx).snapshot();
            blame.update(cx, |blame, cx| {
                blame.sync_buffer(*buffer_id, cx);
                for declaration in declarations {
                    let rows = declaration.range.start.to_point(&snapshot).row
                        ..declaration.range.end.to_point(&snapshot).row + 1;
                    declaration.author = declaration
                        .kind
                        .and_then(|_| AuthorSummary::new(blame.entries_in_rows(*buffer_id, rows)));
                }
            });
        }
    }

    /// Room for the icons of the line with the most of them, and for one as soon as the file has
    /// a declaration that can get any, so that the server's first answer does not shift the text.
    pub(super) fn update_icon_slots(&mut self, cx: &mut Context<Self>) {
        let mut slots = 0;
        if self
            .code_vision
            .settings
            .is_some_and(|settings| settings.implementations)
        {
            for (buffer_id, declarations) in &self.code_vision.declarations {
                let Some(buffer) = self.buffer.read(cx).buffer(*buffer_id) else {
                    continue;
                };
                let buffer = buffer.read(cx);
                let mut kinds_by_row: HashMap<u32, HashSet<MarkerKind>> = HashMap::default();
                for declaration in declarations {
                    if declaration.candidate.is_some() {
                        slots = slots.max(1);
                    }
                    for marker in declaration.markers() {
                        let row = declaration.name_anchor.to_point(buffer).row;
                        kinds_by_row.entry(row).or_default().insert(marker.kind);
                    }
                }
                let runnables = self.runnables.runnable_rows_of(*buffer_id);
                slots = kinds_by_row
                    .iter()
                    .map(|(row, kinds)| {
                        // A run icon stands in front of the icons of its line.
                        let has_run_icon = runnables.is_some_and(|rows| rows.contains_key(row));
                        kinds.len() + usize::from(has_run_icon)
                    })
                    .fold(slots, usize::max);
            }
        }

        if slots >= self.code_vision.icon_slots {
            self.code_vision.narrow_icon_area_task = None;
            if slots > self.code_vision.icon_slots {
                self.code_vision.icon_slots = slots;
                cx.notify();
            }
        } else {
            self.code_vision.narrow_icon_area_task = Some(cx.spawn(async move |editor, cx| {
                cx.background_executor().timer(ICON_AREA_SETTLE_DELAY).await;
                editor
                    .update(cx, |editor, cx| {
                        editor.code_vision.icon_slots = slots;
                        cx.notify();
                    })
                    .ok();
            }));
        }
    }

    /// The icons of each row in `range`, from left to right.
    pub(super) fn implementation_markers(
        &self,
        range: Range<DisplayRow>,
        snapshot: &EditorSnapshot,
    ) -> Vec<(DisplayRow, Vec<Arc<InheritanceMarker>>)> {
        if !self
            .code_vision
            .settings
            .is_some_and(|settings| settings.implementations)
        {
            return Vec::new();
        }
        let buffer_snapshot = snapshot.buffer_snapshot();
        let mut markers_by_row: HashMap<DisplayRow, Vec<Arc<InheritanceMarker>>> =
            HashMap::default();
        let first_row = range.start.min(snapshot.max_point().row());
        let last_row = range.end.min(snapshot.max_point().row());
        let visible_start = DisplayPoint::new(DisplayRow(first_row.0.saturating_sub(1)), 0);
        let visible_end = DisplayPoint::new(last_row, snapshot.line_len(last_row));
        let visible_range = visible_start.to_point(snapshot)..visible_end.to_point(snapshot);
        let visible_declarations = buffer_snapshot
            .range_to_buffer_ranges(visible_range)
            .into_iter()
            .filter_map(|(buffer, offsets, _)| {
                let declarations = self.code_vision.declarations.get(&buffer.remote_id())?;
                let first_row = buffer.offset_to_point(offsets.start.0).row;
                let start = buffer.anchor_before(Point::new(first_row, 0));
                let end = buffer.anchor_after(offsets.end.0);
                let first = declarations
                    .partition_point(|other| other.name_anchor.cmp(&start, buffer).is_lt());
                let after_last = declarations
                    .partition_point(|other| other.name_anchor.cmp(&end, buffer).is_le());
                declarations.get(first..after_last)
            })
            .flatten();
        for declaration in visible_declarations {
            if declaration.markers().next().is_none() {
                continue;
            }
            let Some(name) = buffer_snapshot.anchor_in_excerpt(declaration.name_anchor) else {
                continue;
            };
            let line_start = Point::new(name.to_point(buffer_snapshot).row, 0);
            let row = line_start.to_display_point(snapshot).row();
            let is_folded_away = DisplayPoint::new(row, 0).to_point(snapshot) != line_start;
            if range.contains(&row) && !is_folded_away {
                markers_by_row
                    .entry(row)
                    .or_default()
                    .extend(declaration.markers().cloned());
            }
        }
        markers_by_row
            .into_iter()
            .map(|(row, markers)| {
                let mut by_kind: Vec<(MarkerKind, Vec<Arc<InheritanceMarker>>)> = Vec::new();
                for marker in markers {
                    match by_kind.iter_mut().find(|(kind, _)| *kind == marker.kind) {
                        Some((_, same_kind)) => same_kind.push(marker),
                        None => by_kind.push((marker.kind, vec![marker])),
                    }
                }
                let merged = by_kind
                    .iter()
                    .filter_map(|(_, same_kind)| InheritanceMarker::merge(same_kind))
                    .collect();
                (row, merged)
            })
            .sorted_by_key(|(row, _)| *row)
            .collect()
    }

    pub(super) fn render_implementation_markers(
        &self,
        row: DisplayRow,
        markers: &[Arc<InheritanceMarker>],
        editor_font_size: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let icon_size = gutter_icon_size(editor_font_size);
        let appearance = cx.theme().appearance();
        h_flex()
            .pl(ICON_AREA_LEADING)
            .pr(ICON_AREA_TRAILING)
            .gap(ICON_GAP)
            .children(markers.iter().enumerate().map(|(index, marker)| {
                let editor = cx.weak_entity();
                let icon_path = marker.kind.icon_path(appearance);
                div()
                    .id(("inheritance-marker", ((row.0 as u64) << 8) | index as u64))
                    .debug_selector(|| format!("INHERITANCE-MARKER-{}-{index}", row.0))
                    .size(icon_size)
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click({
                        let marker = marker.clone();
                        move |_, window, cx| {
                            cx.stop_propagation();
                            open_marker_targets(&editor, marker.clone(), window, cx);
                        }
                    })
                    .tooltip(Tooltip::text(marker.tooltip.clone()))
                    .child(
                        img(ImageSource::Resource(Resource::Embedded(icon_path.into())))
                            .size(icon_size),
                    )
            }))
    }

    pub(super) fn rebuild_code_vision_blocks(&mut self, cx: &mut Context<Self>) {
        let Some(settings) = self.code_vision.settings else {
            return;
        };
        self.update_icon_slots(cx);
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let tab_size = self.buffer.read(cx).language_settings(cx).tab_size.get();

        let mut desired: HashMap<MultiBufferRow, (Anchor, VisionLine)> = HashMap::default();
        for (buffer_id, declarations) in &self.code_vision.declarations {
            let Some(buffer) = self.buffer.read(cx).buffer(*buffer_id) else {
                continue;
            };
            let buffer_snapshot = buffer.read(cx).snapshot();
            for declaration in declarations {
                if declaration.kind.is_none() {
                    continue;
                }
                let usages = settings.usages.then_some(declaration.usages).flatten();
                let inheritors = declaration
                    .candidate
                    .as_ref()
                    .zip(declaration.inheritors.as_ref())
                    .filter(|_| settings.implementations)
                    .map(|(candidate, marker)| {
                        let label = candidate.inheritors_label(marker.targets.len());
                        (label.into(), marker.clone())
                    });
                let author = declaration.author.clone().filter(|_| settings.author);
                if usages.is_none() && inheritors.is_none() && author.is_none() {
                    continue;
                }
                let (Some(position), Some(name)) = (
                    snapshot.anchor_in_excerpt(declaration.line_anchor),
                    snapshot.anchor_in_excerpt(declaration.name_anchor),
                ) else {
                    continue;
                };
                let line_row = declaration.line_anchor.to_point(&buffer_snapshot).row;
                let indent = buffer_snapshot.indent_size_for_line(line_row);
                let indent_columns = match indent.kind {
                    language::IndentKind::Space => indent.len,
                    language::IndentKind::Tab => indent.len * tab_size,
                };
                let title = buffer_snapshot
                    .chars_at(declaration.name_anchor)
                    .take_while(|character| character.is_alphanumeric() || *character == '_')
                    .collect::<String>();
                desired
                    .entry(MultiBufferRow(position.to_point(&snapshot).row))
                    .or_insert((
                        position,
                        VisionLine {
                            indent_columns,
                            name,
                            title: title.into(),
                            usages,
                            inheritors,
                            author,
                        },
                    ));
            }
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

async fn run_refresh(editor: WeakEntity<Editor>, settings: CodeVision, cx: &mut AsyncApp) {
    // A file that was just opened gets its rows and the room for its icons at once; only the
    // requests wait for typing and scrolling to pause.
    let is_first_refresh = editor
        .read_with(cx, |editor, _| editor.code_vision.declarations.is_empty())
        .unwrap_or(false);
    if !is_first_refresh {
        cx.background_executor().timer(REFRESH_DEBOUNCE).await;
    }
    let Ok(Some((buffer, items_task))) =
        editor.update(cx, |editor, cx| editor.code_vision_targets(cx))
    else {
        return;
    };
    let items = items_task.await;
    if editor
        .update(cx, |editor, cx| {
            editor.update_code_vision_declarations(&buffer, items, cx);
            editor.rebuild_code_vision_blocks(cx);
        })
        .is_err()
    {
        return;
    }
    if is_first_refresh {
        cx.background_executor().timer(REFRESH_DEBOUNCE).await;
    }

    let Ok((project, lookups, version)) = editor.update(cx, |editor, cx| {
        (
            editor.project.clone(),
            editor.plan_code_vision(&buffer, &settings, cx),
            buffer.read(cx).version(),
        )
    }) else {
        return;
    };
    let Some(project) = project else {
        return;
    };
    log::debug!("code vision lookups: {}", lookups.len());

    let (usages, markers): (Vec<_>, Vec<_>) = lookups
        .into_iter()
        .partition(|lookup| matches!(lookup, Lookup::Usages(_)));
    // Counting usages can take long, which must not hold back the icons.
    let run_all = |lookups: Vec<Lookup>| {
        let requests = lookups
            .into_iter()
            .map(|lookup| {
                lookup
                    .run(project.clone(), buffer.clone(), cx.clone())
                    .boxed_local()
            })
            .collect::<Vec<LocalBoxFuture<'static, Vec<Answer>>>>();
        stream::iter(requests).buffer_unordered(CONCURRENT_REQUESTS)
    };
    let mut answers = stream::select(run_all(markers), run_all(usages)).fuse();

    let mut unanswered = Unanswered::default();
    while let Some(mut batch) = answers.next().await {
        // Every update goes over all rows of the file, so answers that arrive together share one.
        let mut batch_end = cx.background_executor().timer(ANSWER_BATCH_DELAY).fuse();
        loop {
            select_biased! {
                more = answers.next() => match more {
                    Some(more) => batch.extend(more),
                    None => break,
                },
                _ = batch_end => break,
            }
        }
        let Ok(outcome) = editor.update(cx, |editor, cx| {
            editor.apply_code_vision_answers(&buffer, &version, batch, cx)
        }) else {
            return;
        };
        unanswered.failed |= outcome.failed;
        unanswered.server_busy |= outcome.server_busy;
    }

    if unanswered.server_busy {
        loop {
            cx.background_executor().timer(RETRY_DELAY).await;
            match editor.read_with(cx, |editor, cx| editor.is_code_vision_server_busy(cx)) {
                Ok(true) => {}
                Ok(false) => break,
                Err(_) => return,
            }
        }
    } else {
        let should_retry = editor
            .update(cx, |editor, _| {
                let attempts = &mut editor.code_vision.retry_attempts;
                if !unanswered.failed {
                    *attempts = 0;
                    return false;
                }
                *attempts += 1;
                *attempts <= MAX_RETRY_ATTEMPTS
            })
            .unwrap_or(false);
        if !should_retry {
            return;
        }
        cx.background_executor().timer(RETRY_DELAY).await;
    }
    editor
        .update(cx, |editor, cx| editor.refresh_code_vision(cx))
        .ok();
}

/// The first line of a declaration with its attributes, but without its documentation, which
/// stays right above the code it describes.
fn declaration_row(item: &OutlineItem<text::Anchor>, snapshot: &BufferSnapshot) -> u32 {
    let mut row = item
        .range
        .start
        .to_point(snapshot)
        .row
        .min(item.selection_range.start.to_point(snapshot).row);
    while let Some(previous) = row.checked_sub(1) {
        let line = snapshot
            .text_for_range(
                Point::new(previous, 0)..Point::new(previous, snapshot.line_len(previous)),
            )
            .flat_map(str::chars)
            .skip_while(|character| character.is_whitespace())
            .take(3)
            .collect::<String>();
        let is_attribute = line.starts_with("#[")
            || line.starts_with("#![")
            || line.strip_prefix('@').is_some_and(|name| {
                name.starts_with(|first: char| first.is_alphanumeric() || first == '_')
            });
        if !is_attribute {
            break;
        }
        row = previous;
    }
    row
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

    let is_type =
        has_before(TYPE_KEYWORDS) || matches!(after_first_word.as_str(), "struct" | "interface");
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

fn count_label(count: usize, singular: &str, plural: &str, empty: &str) -> SharedString {
    match count {
        0 => SharedString::from(empty.to_string()),
        1 => SharedString::from(format!("1 {singular}")),
        _ => SharedString::from(format!("{count} {plural}")),
    }
}

fn build_renderer(line: VisionLine, editor: WeakEntity<Editor>) -> RenderBlock {
    Arc::new(move |cx| {
        let font = theme_settings::ThemeSettings::get_global(cx.app)
            .ui_font
            .clone();
        let font_size = cx
            .editor_style
            .text
            .font_size
            .to_pixels(cx.window.rem_size())
            - px(1.);
        let colors = cx.app.theme().colors();
        let foreground = colors
            .editor_code_lens_foreground
            .unwrap_or(cx.app.theme().status().hint);
        let hovered = colors.text_accent;

        let item = |id: &'static str, tooltip: SharedString| {
            h_flex()
                .id(id)
                .group(id)
                .flex_none()
                .gap(px(4.))
                .cursor_pointer()
                .hover(move |style| style.text_color(hovered).underline())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .tooltip(Tooltip::text(tooltip))
        };

        let usages = line.usages.map(|usages| {
            let editor = editor.clone();
            let name = line.name;
            item(
                "code-vision-usages",
                format!("Show usages of {}", line.title).into(),
            )
            .child(count_label(usages, "usage", "usages", "no usages"))
            .on_click(move |_, window, cx| show_usages(&editor, name, window, cx))
        });
        let inheritors = line.inheritors.clone().map(|(label, marker)| {
            let editor = editor.clone();
            item("code-vision-inheritors", marker.tooltip.clone())
                .child(label)
                .on_click(move |_, window, cx| {
                    open_marker_targets(&editor, marker.clone(), window, cx)
                })
        });
        let author = line.author.as_ref().map(|author| {
            let editor = editor.clone();
            item("code-vision-author", author.tooltip().into())
                .child(
                    svg()
                        .path("icons/gutter/author.svg")
                        .size(AUTHOR_ICON_SIZE)
                        .flex_none()
                        .text_color(foreground)
                        .group_hover("code-vision-author", move |style| style.text_color(hovered)),
                )
                .child(author.label())
                .on_click(move |_, window, cx| toggle_annotations(&editor, window, cx))
        });

        // Blocks take whole lines, so the row sits at the bottom of its line, as close to the
        // declaration as it would be with a height of its own.
        div()
            .id(cx.block_id)
            .h_full()
            .flex()
            .flex_col()
            .justify_end()
            .child(
                h_flex()
                    .min_h(ROW_HEIGHT.min(cx.line_height))
                    .pl(ROW_INSET + cx.em_width * line.indent_columns as f32)
                    .gap(ROW_ITEM_GAP)
                    .font(font)
                    .text_size(font_size)
                    .line_height(ROW_HEIGHT.max(font_size * 1.2).min(cx.line_height))
                    .text_color(foreground)
                    .whitespace_nowrap()
                    .children(usages)
                    .children(inheritors)
                    .children(author),
            )
            .into_any_element()
    })
}

fn show_usages(editor: &WeakEntity<Editor>, name: Anchor, window: &mut Window, cx: &mut gpui::App) {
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
    focus_handle.dispatch_action(
        &FindAllReferences {
            always_open_multibuffer: true,
            open_results_in: Some(OpenResultsIn::Picker),
        },
        window,
        cx,
    );
}

fn toggle_annotations(editor: &WeakEntity<Editor>, window: &mut Window, cx: &mut gpui::App) {
    let Some(editor) = editor.upgrade() else {
        return;
    };
    let focus_handle = editor.focus_handle(cx);
    window.focus(&focus_handle, cx);
    editor.update(cx, |editor, cx| {
        editor.toggle_git_blame(&::git::Blame, window, cx);
    });
}

/// Jumps to the marker's only target, or offers its targets in a chooser.
fn open_marker_targets(
    editor: &WeakEntity<Editor>,
    marker: Arc<InheritanceMarker>,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    let Some(editor) = editor.upgrade() else {
        return;
    };
    editor.update(cx, |editor, cx| {
        let Some(project) = editor.project.clone() else {
            return;
        };
        cx.spawn_in(window, async move |editor, cx| {
            let mut locations = Vec::with_capacity(marker.targets.len());
            for target in &marker.targets {
                match target.open(&project, cx).await {
                    Ok(location) => locations.push(location),
                    // One deleted file must not keep the others from being offered.
                    Err(error) if marker.targets.len() > 1 => {
                        log::error!("could not open an inheritance target: {error:#}");
                    }
                    Err(error) => return Err(error),
                }
            }
            if locations.len() > 1 {
                return editor.update_in(cx, |editor, window, cx| {
                    let position = editor.selections.newest_anchor().head();
                    let action = OpenDefinitionLocations(Arc::new(DefinitionLocations {
                        editor: cx.weak_entity(),
                        position,
                        kind: GotoDefinitionKind::Implementation,
                        locations,
                        origin: editor.navigation_entry(position, cx),
                        title: Some(marker.chooser_title.clone()),
                    }));
                    editor.dispatch_open_definition_locations(action, window, cx);
                });
            }
            if let Some(location) = locations.pop() {
                editor
                    .update_in(cx, |editor, window, cx| {
                        editor.open_location(location, false, window, cx)
                    })?
                    .await?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{editor_tests::init_test, test::editor_lsp_test_context::EditorLspTestContext};
    use parking_lot::Mutex;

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
    fn labels_counts() {
        assert_eq!(count_label(0, "usage", "usages", "no usages"), "no usages");
        assert_eq!(count_label(1, "usage", "usages", "no usages"), "1 usage");
        assert_eq!(count_label(4, "usage", "usages", "no usages"), "4 usages");
    }

    fn blame_line(author: &str, time: Option<i64>) -> BlameEntry {
        BlameEntry {
            sha: "a".repeat(40).parse().expect("valid object id"),
            range: 0..1,
            original_line_number: 0,
            author: Some(author.to_string()),
            author_mail: None,
            author_time: time,
            author_tz: None,
            committer_name: None,
            committer_email: None,
            committer_time: None,
            committer_tz: None,
            summary: None,
            previous: None,
            filename: String::new(),
            boundary: false,
        }
    }

    fn uncommitted_line() -> BlameEntry {
        BlameEntry {
            sha: "0".repeat(40).parse().expect("valid object id"),
            ..blame_line("Not Committed Yet", None)
        }
    }

    const JUNE_15_2025: i64 = 1_749_988_800;

    #[test]
    fn names_the_latest_author_and_counts_the_others() {
        let lines = [
            blame_line("Ann", Some(JUNE_15_2025 - 200)),
            blame_line("Thomas", Some(JUNE_15_2025)),
            blame_line("Bob", Some(JUNE_15_2025 - 100)),
            blame_line("Ann", Some(JUNE_15_2025 - 250)),
            uncommitted_line(),
        ];
        let summary = AuthorSummary::new(&lines).expect("committed lines");
        assert_eq!(summary.authors, ["Thomas", "Bob", "Ann"]);
        assert_eq!(summary.time, Some(JUNE_15_2025));

        let date = summary.date().expect("valid time");
        let short_date = time_format::format_date(date, date, false);
        let long_date = time_format::format_date_medium(date, date, false);
        assert_eq!(summary.label(), format!("Thomas +2 {short_date}"));
        assert_eq!(
            summary.tooltip(),
            format!("Last changed by Thomas on {long_date}; also Bob, Ann")
        );
        assert!(
            short_date.contains("15") && short_date.contains("25") && !short_date.contains("ago"),
            "expected a short date, got {short_date}"
        );
    }

    #[test]
    fn shows_a_single_author_without_a_count() {
        let lines = [blame_line("Ann", Some(JUNE_15_2025))];
        let summary = AuthorSummary::new(&lines).expect("committed line");
        let date = summary.date().expect("valid time");
        assert_eq!(
            summary.label(),
            format!("Ann {}", time_format::format_date(date, date, false))
        );
        assert_eq!(
            summary.tooltip(),
            format!(
                "Last changed by Ann on {}",
                time_format::format_date_medium(date, date, false)
            )
        );
    }

    #[test]
    fn ignores_uncommitted_lines() {
        assert_eq!(AuthorSummary::new(&[uncommitted_line()]), None);
        assert_eq!(AuthorSummary::new(&[]), None);
    }

    #[test]
    fn leaves_the_date_off_without_a_timestamp() {
        let summary = AuthorSummary::new(&[blame_line("Carol", None)]).expect("committed line");
        assert_eq!(summary.label(), "Carol");
        assert_eq!(summary.tooltip(), "Last changed by Carol");
    }

    #[test]
    fn sizes_the_icon_area_by_its_icons() {
        assert_eq!(icon_area_width(0, px(13.)), px(0.));
        assert_eq!(icon_area_width(1, px(13.)), px(24.));
        assert_eq!(icon_area_width(2, px(13.)), px(40.));
        assert_eq!(gutter_icon_size(px(6.)), px(10.));
        assert_eq!(gutter_icon_size(px(40.)), px(32.));
    }

    fn go_language() -> language::Language {
        Arc::into_inner(languages::language("go", tree_sitter_go::LANGUAGE.into()))
            .expect("unshared language")
    }

    fn range(row: u32, start: u32, end: u32) -> lsp::Range {
        lsp::Range::new(lsp::Position::new(row, start), lsp::Position::new(row, end))
    }

    fn inheritance_capabilities() -> lsp::ServerCapabilities {
        let mut capabilities = lsp::ServerCapabilities {
            references_provider: Some(lsp::OneOf::Left(true)),
            implementation_provider: Some(lsp::ImplementationProviderCapability::Simple(true)),
            ..lsp::ServerCapabilities::default()
        };
        lsp::set_type_hierarchy_provider(&mut capabilities, true.into());
        capabilities
    }

    fn settle(cx: &mut EditorLspTestContext) {
        cx.update_editor(|editor, window, cx| editor.set_visible_line_count(40.0, window, cx));
        for _ in 0..3 {
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
        }
    }

    /// The buffer row, kind and tooltip of each icon, as laid out in the gutter.
    fn shown_markers(cx: &mut EditorLspTestContext) -> Vec<(u32, Vec<(MarkerKind, String)>)> {
        cx.update_editor(|editor, window, cx| {
            let snapshot = editor.snapshot(window, cx);
            editor
                .implementation_markers(DisplayRow(0)..DisplayRow(u32::MAX), &snapshot)
                .into_iter()
                .map(|(row, markers)| {
                    let row = DisplayPoint::new(row, 0).to_point(&snapshot).row;
                    let markers = markers
                        .iter()
                        .map(|marker| (marker.kind, marker.tooltip.to_string()))
                        .collect();
                    (row, markers)
                })
                .collect()
        })
    }

    const GO_SOURCE: &str = indoc::indoc! {"
        package main

        type Measurable interface {
        \tArea() float64
        }

        type Shape interface {
        \tArea() float64
        }

        type Square struct{}

        func (square *Square) Area() float64 { return 1 }

        type Circle struct{}

        func (circle Circle) Area() float64 { return 3 }
        ˇ"};

    /// Answers like gopls: the concrete side for an interface, the interfaces for a concrete one.
    fn serve_go_shapes(cx: &mut EditorLspTestContext) -> Arc<Mutex<Vec<&'static str>>> {
        let requests = Arc::new(Mutex::new(Vec::new()));
        cx.set_request_handler::<lsp::request::References, _, _>(|_, _, _| async move {
            Ok(Some(Vec::new()))
        });
        cx.set_request_handler::<lsp::request::GotoImplementation, _, _>({
            let requests = requests.clone();
            move |uri, params, _| {
                requests.lock().push("implementation");
                let position = params.text_document_position_params.position;
                let targets = match position.line {
                    2 | 6 => vec![range(10, 5, 11), range(14, 5, 11)],
                    3 | 7 => vec![range(12, 22, 26), range(16, 21, 25)],
                    10 | 14 => vec![range(6, 5, 10)],
                    12 | 16 => vec![range(7, 1, 5)],
                    _ => Vec::new(),
                };
                async move {
                    Ok(Some(lsp::GotoDefinitionResponse::Array(
                        targets
                            .into_iter()
                            .map(|range| lsp::Location::new(uri.clone(), range))
                            .collect(),
                    )))
                }
            }
        });
        let item = |uri: lsp::Uri, name: &str, range: lsp::Range| lsp::TypeHierarchyItem {
            name: name.to_string(),
            kind: lsp::SymbolKind::INTERFACE,
            tags: None,
            detail: None,
            uri,
            range,
            selection_range: range,
            data: None,
        };
        cx.set_request_handler::<lsp::request::TypeHierarchyPrepare, _, _>({
            let requests = requests.clone();
            move |uri, params, _| {
                requests.lock().push("prepare");
                let answer = match params.text_document_position_params.position.line {
                    2 => item(uri, "Measurable", range(2, 5, 15)),
                    _ => item(uri, "Shape", range(6, 5, 10)),
                };
                async move { Ok(Some(vec![answer])) }
            }
        });
        let uri = cx.buffer_lsp_url.clone();
        cx.lsp
            .set_request_handler::<lsp::request::TypeHierarchySupertypes, _, _>({
                let requests = requests.clone();
                move |params, _| {
                    requests.lock().push("supertypes");
                    let answer = (params.item.name == "Shape")
                        .then(|| item(uri.clone(), "Measurable", range(2, 5, 15)));
                    async move { Ok(Some(answer.into_iter().collect())) }
                }
            });
        requests
    }

    #[gpui::test]
    async fn test_go_declarations_show_the_icons_of_both_directions(cx: &mut gpui::TestAppContext) {
        init_test(cx, |_| {});
        let mut cx = EditorLspTestContext::new(go_language(), inheritance_capabilities(), cx).await;
        let requests = serve_go_shapes(&mut cx);
        cx.set_state(GO_SOURCE);
        settle(&mut cx);

        let implemented = |tooltip: &str| (MarkerKind::Implemented, tooltip.to_string());
        let implementing = |tooltip: &str| (MarkerKind::Implementing, tooltip.to_string());
        assert_eq!(
            shown_markers(&mut cx),
            vec![
                (2, vec![implemented("Is implemented by Circle, Square")]),
                (3, vec![implemented("Is implemented in Circle, Square")]),
                (6, vec![implemented("Is implemented by Circle, Square")]),
                (
                    7,
                    vec![
                        implemented("Is implemented in Circle, Square"),
                        implementing("Implements method in Measurable"),
                    ]
                ),
                (10, vec![implementing("Implements Shape")]),
                (12, vec![implementing("Implements method in Shape")]),
                (14, vec![implementing("Implements Shape")]),
                (16, vec![implementing("Implements method in Shape")]),
            ]
        );
        cx.editor(|editor, _, _| assert_eq!(editor.code_vision.icon_slots(), 2));

        let count = |method| {
            requests
                .lock()
                .iter()
                .filter(|request| **request == method)
                .count()
        };
        assert_eq!(count("implementation"), 8);
        assert_eq!(count("prepare"), 2);
        assert_eq!(count("supertypes"), 2);

        settle(&mut cx);
        assert_eq!(
            requests.lock().len(),
            12,
            "answers should be kept until the text changes"
        );
    }

    #[gpui::test]
    async fn test_a_single_target_is_opened_from_the_icon_beside_the_line_number(
        cx: &mut gpui::TestAppContext,
    ) {
        init_test(cx, |_| {});
        let mut cx = EditorLspTestContext::new(go_language(), inheritance_capabilities(), cx).await;
        serve_go_shapes(&mut cx);
        cx.set_state(GO_SOURCE);
        settle(&mut cx);

        let (display_row, dimensions) = cx.update_editor(|editor, window, cx| {
            let snapshot = editor.snapshot(window, cx);
            let row = Point::new(12, 0).to_display_point(&snapshot).row();
            (row, editor.gutter_dimensions)
        });
        let gutter_left = cx
            .editor(|editor, _, _| editor.last_bounds().map(|bounds| bounds.left()))
            .expect("the editor is painted");
        let selector: &'static str = format!("INHERITANCE-MARKER-{}-0", display_row.0).leak();
        let bounds = cx.debug_bounds(selector).expect("the icon is painted");
        assert!(dimensions.icon_area_width > px(0.));
        let area_start = dimensions.width - dimensions.line_number_right_padding();
        let expected_left = gutter_left + area_start + ICON_AREA_LEADING;
        assert!(
            (bounds.left() - expected_left).abs() < px(1.),
            "the icon starts at {:?} instead of {expected_left:?}",
            bounds.left()
        );
        assert!(bounds.right() < gutter_left + dimensions.width - dimensions.right_padding);

        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        cx.update_editor(|editor, window, cx| {
            let snapshot = editor.snapshot(window, cx);
            let selection = editor
                .selections
                .newest::<Point>(&snapshot.display_snapshot);
            assert_eq!(selection.start.row, 7, "should jump to Shape.Area");
        });
    }

    #[gpui::test]
    async fn test_icons_of_a_file_that_is_parsed_after_it_was_opened(
        cx: &mut gpui::TestAppContext,
    ) {
        init_test(cx, |_| {});
        let mut cx = EditorLspTestContext::new(go_language(), inheritance_capabilities(), cx).await;
        let _requests = serve_go_shapes(&mut cx);
        cx.set_state(GO_SOURCE);
        settle(&mut cx);
        let markers = shown_markers(&mut cx);
        assert!(!markers.is_empty());

        // What a refresh finds before the file is parsed.
        cx.update_editor(|editor, _, cx| {
            let buffer = editor.buffer.read(cx).as_singleton().expect("one buffer");
            editor.update_code_vision_declarations(&buffer, Vec::new(), cx);
        });
        assert_eq!(shown_markers(&mut cx), Vec::new());

        cx.update_buffer(|buffer, cx| {
            buffer.set_sync_parse_timeout(None);
            buffer.reparse(cx, false);
        });
        // Resizing the editor, as `settle` does, would refresh the icons as well.
        for _ in 0..3 {
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
        }
        assert_eq!(shown_markers(&mut cx), markers);
    }

    #[gpui::test]
    async fn test_no_icons_without_the_capabilities(cx: &mut gpui::TestAppContext) {
        init_test(cx, |_| {});
        let mut cx = EditorLspTestContext::new(
            go_language(),
            lsp::ServerCapabilities {
                references_provider: Some(lsp::OneOf::Left(true)),
                ..lsp::ServerCapabilities::default()
            },
            cx,
        )
        .await;
        let requests = serve_go_shapes(&mut cx);
        cx.set_state(GO_SOURCE);
        settle(&mut cx);

        assert_eq!(shown_markers(&mut cx), Vec::new());
        assert!(requests.lock().is_empty());
        cx.editor(|editor, _, _| assert_eq!(editor.code_vision.icon_slots(), 0));
    }

    #[gpui::test]
    async fn test_icons_survive_failing_usages(cx: &mut gpui::TestAppContext) {
        init_test(cx, |_| {});
        let mut cx = EditorLspTestContext::new(go_language(), inheritance_capabilities(), cx).await;
        serve_go_shapes(&mut cx);
        cx.set_request_handler::<lsp::request::References, _, _>(|_, _, _| async move {
            Err(anyhow::anyhow!("no package metadata"))
        });
        cx.set_state(GO_SOURCE);
        settle(&mut cx);
        assert_eq!(shown_markers(&mut cx).len(), 8);
    }

    #[gpui::test]
    async fn test_empty_answers_of_a_loading_server_are_asked_again(cx: &mut gpui::TestAppContext) {
        init_test(cx, |_| {});
        let mut cx = EditorLspTestContext::new(go_language(), inheritance_capabilities(), cx).await;
        cx.set_request_handler::<lsp::request::References, _, _>(|_, _, _| async move {
            Ok(Some(Vec::new()))
        });
        cx.set_request_handler::<lsp::request::GotoImplementation, _, _>(|_, _, _| async move {
            Ok(None)
        });
        cx.lsp.start_progress("loading").await;
        cx.set_state(GO_SOURCE);
        settle(&mut cx);
        assert_eq!(shown_markers(&mut cx), Vec::new());

        let requests = serve_go_shapes(&mut cx);
        cx.executor().advance_clock(Duration::from_secs(10));
        cx.run_until_parked();
        assert!(
            requests.lock().is_empty(),
            "should not ask while the server is loading"
        );

        cx.lsp.end_progress("loading");
        cx.run_until_parked();
        cx.executor().advance_clock(RETRY_DELAY);
        cx.run_until_parked();
        settle(&mut cx);
        assert_eq!(shown_markers(&mut cx).len(), 8);
    }

    #[gpui::test]
    async fn test_rust_trait_methods_and_their_implementations(cx: &mut gpui::TestAppContext) {
        init_test(cx, |_| {});
        let mut cx = EditorLspTestContext::new_rust(
            lsp::ServerCapabilities {
                references_provider: Some(lsp::OneOf::Left(true)),
                implementation_provider: Some(lsp::ImplementationProviderCapability::Simple(true)),
                definition_provider: Some(lsp::OneOf::Left(true)),
                declaration_provider: Some(lsp::DeclarationCapability::Simple(true)),
                ..lsp::ServerCapabilities::default()
            },
            cx,
        )
        .await;
        cx.set_request_handler::<lsp::request::References, _, _>(|_, _, _| async move {
            Ok(Some(Vec::new()))
        });
        cx.set_request_handler::<lsp::request::GotoImplementation, _, _>(
            |uri, params, _| async move {
                let target = match params.text_document_position_params.position.line {
                    0 => range(7, 21, 27),
                    1 => range(8, 7, 11),
                    2 => range(9, 7, 11),
                    line => panic!("unexpected implementation request on line {line}"),
                };
                Ok(Some(lsp::GotoDefinitionResponse::Scalar(
                    lsp::Location::new(uri, target),
                )))
            },
        );
        cx.set_request_handler::<lsp::request::GotoDefinition, _, _>(|uri, params, _| async move {
            assert_eq!(
                params.text_document_position_params.position,
                lsp::Position::new(7, 12),
                "should ask at the trait's own name"
            );
            Ok(Some(lsp::GotoDefinitionResponse::Scalar(
                lsp::Location::new(uri, range(0, 6, 11)),
            )))
        });
        cx.set_request_handler::<lsp::request::GotoDeclaration, _, _>(
            |uri, params, _| async move {
                let target = match params.text_document_position_params.position.line {
                    8 => range(1, 7, 11),
                    _ => range(2, 7, 11),
                };
                Ok(Some(lsp::GotoDefinitionResponse::Scalar(
                    lsp::Location::new(uri, target),
                )))
            },
        );
        cx.set_state(indoc::indoc! {"
            trait Shape {
                fn area(&self) -> f64;
                fn name(&self) -> u32 { 0 }
            }

            struct Square;

            impl crate::Shape for Square {
                fn area(&self) -> f64 { 1.0 }
                fn name(&self) -> u32 { 1 }
            }

            impl Square {
                fn side(&self) -> f64 { 1.0 }
            }
            ˇ"});
        settle(&mut cx);

        let marker = |kind, tooltip: &str| vec![(kind, tooltip.to_string())];
        assert_eq!(
            shown_markers(&mut cx),
            vec![
                (
                    0,
                    marker(MarkerKind::Implemented, "Is implemented by Square")
                ),
                (
                    1,
                    marker(MarkerKind::Implemented, "Is implemented in Square")
                ),
                (2, marker(MarkerKind::Overridden, "Is overridden in Square")),
                (7, marker(MarkerKind::Implementing, "Implements Shape")),
                (
                    8,
                    marker(MarkerKind::Implementing, "Implements method in Shape")
                ),
                (
                    9,
                    marker(MarkerKind::Overriding, "Overrides method in Shape")
                ),
            ]
        );
    }

    #[gpui::test]
    async fn test_author_covers_the_whole_declaration(cx: &mut gpui::TestAppContext) {
        init_test(cx, |_| {});
        let mut cx = EditorLspTestContext::new(go_language(), inheritance_capabilities(), cx).await;
        serve_go_shapes(&mut cx);
        let project = cx
            .workspace
            .read_with(&cx.cx.cx, |workspace, _| workspace.project().clone());
        let fs = project.read_with(&cx.cx.cx, |project, _| project.fs().clone());
        let line = |rows: Range<u32>, sha: &str, author: &str, time| BlameEntry {
            range: rows,
            sha: sha.repeat(40).parse().expect("valid object id"),
            ..blame_line(author, Some(time))
        };
        let root = EditorLspTestContext::root_path();
        fs.as_fake().set_blame_for_repo(
            &root.join(".git"),
            vec![(
                git::repository::repo_path("dir/file.go"),
                git::blame::Blame {
                    entries: vec![
                        line(0..3, "a", "Ann", JUNE_15_2025 - 1_000_000),
                        line(3..4, "b", "Thomas", JUNE_15_2025),
                        line(4..17, "a", "Ann", JUNE_15_2025 - 1_000_000),
                    ],
                    ..Default::default()
                },
            )],
        );
        cx.set_state(GO_SOURCE);
        settle(&mut cx);
        cx.update_editor(|editor, _, cx| {
            editor.clear_code_vision(cx);
            editor.refresh_code_vision(cx);
        });
        settle(&mut cx);

        cx.update_editor(|editor, _, _| {
            let authors = editor
                .code_vision
                .blocks
                .values()
                .flatten()
                .filter_map(|block| {
                    let label = block.line.author.as_ref()?.label();
                    Some((block.line.title.to_string(), label))
                })
                .collect::<HashMap<_, _>>();
            assert!(
                authors
                    .get("Measurable")
                    .is_some_and(|label| label.starts_with("Thomas +1 ")),
                "the newest change is on the second line, got {authors:?}"
            );
            assert!(
                authors
                    .get("Shape")
                    .is_some_and(|label| label.starts_with("Ann ") && !label.contains('+')),
                "got {authors:?}"
            );
        });
    }

    #[gpui::test]
    async fn test_code_vision_counts_usages_excluding_the_declaration(
        cx: &mut gpui::TestAppContext,
    ) {
        init_test(cx, |_| {});
        let mut cx = EditorLspTestContext::new_rust(
            lsp::ServerCapabilities {
                references_provider: Some(lsp::OneOf::Left(true)),
                ..lsp::ServerCapabilities::default()
            },
            cx,
        )
        .await;
        cx.set_request_handler::<lsp::request::References, _, _>(move |uri, _, _| async move {
            Ok(Some(
                [range(0, 3, 8), range(3, 4, 9), range(4, 4, 9)]
                    .into_iter()
                    .map(|range| lsp::Location::new(uri.clone(), range))
                    .collect(),
            ))
        });
        cx.set_state("fn hello() {}\n\nfn caller() {\n    hello();\n    hello();\n}ˇ");
        settle(&mut cx);

        cx.editor(|editor, _, cx| {
            let buffer = editor.buffer().read(cx).as_singleton().expect("singleton");
            let usages = editor
                .code_vision
                .declarations
                .values()
                .flatten()
                .map(|declaration| {
                    let row = declaration.name_anchor.to_point(buffer.read(cx)).row;
                    (row, declaration.usages)
                })
                .collect::<Vec<_>>();
            assert!(
                usages.contains(&(0, Some(2))),
                "hello should have two usages once its own declaration is excluded, got {usages:?}"
            );
        });
    }
}
