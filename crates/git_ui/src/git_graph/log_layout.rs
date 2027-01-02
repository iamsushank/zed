use super::*;
use crate::shelf_ui::show_problem;
use db::kvp::KeyValueStore;
use git::operation::CommitOperation;
use gpui::{BorderStyle, FontWeight, canvas, fill, quad, size};
use serde::{Deserialize, Serialize};

const LANE_WIDTH: Pixels = px(14.);
const LINE_WIDTH: Pixels = px(1.4);
const NODE_RADIUS: Pixels = px(3.8);
// A circle of radius 5 with a stroke of 1.5 around its edge in the reference design.
const HEAD_RING_SIZE: Pixels = px(11.5);
const HEAD_NODE_INNER_RADIUS: Pixels = px(2.5);
const HEAD_NODE_BORDER: Pixels = px(1.5);
const VIEW_OPTIONS_KEY: &str = "git_log_view_options";

// Sizes of the reference design, which is drawn with 13px text, scaled with the UI font.
const ROW_HEIGHT: Rems = spec_rems(26.);
const SUBJECT_MIN_WIDTH: Rems = rems(5.);

// The widths and the shrinking of the reference design's columns, in its pixels.
const COLUMN_MIN_WIDTH: f32 = 40.;
const COLUMN_MAX_WIDTH: f32 = 800.;
const SUBJECT_BASIS_WIDTH: f32 = 220.;
const ROW_SPACING: f32 = 8.;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum LogColumn {
    Author,
    Date,
    Hash,
}

impl LogColumn {
    const ALL: [Self; 3] = [Self::Author, Self::Date, Self::Hash];

    fn default_width(self) -> u16 {
        match self {
            Self::Author => 130,
            Self::Date => 140,
            Self::Hash => 72,
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Author => 0,
            Self::Date => 1,
            Self::Hash => 2,
        }
    }
}

/// A column of the commit list; `None` is the commit message, which takes the room that is left.
type ColumnSlot = Option<LogColumn>;

const DEFAULT_COLUMN_ORDER: [ColumnSlot; 4] = [
    None,
    Some(LogColumn::Author),
    Some(LogColumn::Date),
    Some(LogColumn::Hash),
];

fn column_title(slot: ColumnSlot) -> &'static str {
    match slot {
        None => "Commit",
        Some(LogColumn::Author) => "Author",
        Some(LogColumn::Date) => "Date",
        Some(LogColumn::Hash) => "Hash",
    }
}

/// `order` with `source` moved before or behind `target`.
fn moved_column(
    order: [ColumnSlot; 4],
    source: ColumnSlot,
    target: ColumnSlot,
    after: bool,
) -> [ColumnSlot; 4] {
    if source == target {
        return order;
    }
    let mut moved = order.to_vec();
    moved.retain(|slot| *slot != source);
    let Some(position) = moved.iter().position(|slot| *slot == target) else {
        return order;
    };
    moved.insert(position + usize::from(after), source);
    moved.try_into().unwrap_or(order)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ColumnLayout {
    /// The padding of the row, which is also the gap between its cells.
    spacing: f32,
    subject: f32,
    /// Zero for a hidden column.
    columns: [f32; 3],
}

/// The message keeps half of the row, up to `SUBJECT_BASIS_WIDTH`, and takes what the other
/// columns leave. Those shrink together, in proportion to their widths, when the row is too narrow.
fn column_layout(row_width: f32, widths: [Option<f32>; 3]) -> ColumnLayout {
    let spacing = (row_width * 0.02).clamp(0., ROW_SPACING);
    let content = (row_width - spacing * 2.).max(0.);
    let basis = SUBJECT_BASIS_WIDTH.min(content * 0.5);
    let gaps = spacing * widths.iter().flatten().count() as f32;
    let total: f32 = widths.iter().flatten().sum();
    let available = (content - basis - gaps).max(0.);
    let scale = if total > available {
        available / total
    } else {
        1.
    };
    let columns = widths.map(|width| width.map_or(0., |width| width * scale));
    ColumnLayout {
        spacing,
        subject: (content - gaps - columns.iter().sum::<f32>()).max(basis),
        columns,
    }
}

/// The widths after the divider on the left edge of `column` moved `distance` to the right.
/// `order` holds the shown columns. Only the columns on both sides of the divider change; the
/// message takes up the rest.
fn resized_columns(
    widths: [u16; 3],
    order: &[ColumnSlot],
    column: ColumnSlot,
    distance: f32,
) -> [u16; 3] {
    let clamp = |width: f32| width.clamp(COLUMN_MIN_WIDTH, COLUMN_MAX_WIDTH).round();
    let mut resized = widths;
    // The first column has no divider that could move.
    let Some(previous) = order
        .iter()
        .position(|slot| *slot == column)
        .and_then(|position| order.get(position.checked_sub(1)?))
        .copied()
    else {
        return widths;
    };
    let width_of = |column: LogColumn| widths.get(column.index()).map(|&width| width as f32);
    let mut set = |column: LogColumn, width: f32| {
        if let Some(slot) = resized.get_mut(column.index()) {
            *slot = width as u16;
        }
    };
    match (previous, column) {
        (Some(previous), Some(column)) => {
            if let Some((previous_width, width)) = width_of(previous).zip(width_of(column)) {
                let left = clamp(previous_width + distance);
                set(previous, left);
                set(column, clamp(width + previous_width - left));
            }
        }
        (None, Some(column)) => {
            if let Some(width) = width_of(column) {
                set(column, clamp(width - distance));
            }
        }
        (Some(previous), None) => {
            if let Some(width) = width_of(previous) {
                set(previous, clamp(width + distance));
            }
        }
        (None, None) => {}
    }
    resized
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ColumnDrag {
    column: ColumnSlot,
    start_x: Pixels,
    widths: [u16; 3],
}

struct DraggedColumnDivider;

/// A column header that is dragged to another place.
struct DraggedColumnHeader {
    column: ColumnSlot,
}

impl Render for DraggedColumnHeader {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .rounded(px(4.))
            .bg(cx.theme().colors().elevated_surface_background)
            .child(Label::new(column_title(self.column)).color(Color::Muted))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct LogViewOptions {
    compact_references: bool,
    tag_names: bool,
    references_on_the_left: bool,
    show_author: bool,
    show_date: bool,
    show_hash: bool,
    highlight_my_commits: bool,
    highlight_merge_commits: bool,
    highlight_current_branch: bool,
    pub(super) group_branches_by_directory: bool,
    pub(super) group_branches_by_repository: bool,
    /// Widths that the user chose, in the order of `LogColumn`.
    column_widths: [Option<u16>; 3],
    column_order: [ColumnSlot; 4],
    show_column_headers: bool,
    show_column_dividers: bool,
}

impl Default for LogViewOptions {
    fn default() -> Self {
        Self {
            compact_references: true,
            tag_names: false,
            references_on_the_left: false,
            show_author: true,
            show_date: true,
            show_hash: false,
            highlight_my_commits: true,
            highlight_merge_commits: true,
            highlight_current_branch: true,
            group_branches_by_directory: true,
            group_branches_by_repository: false,
            column_widths: [None; 3],
            column_order: DEFAULT_COLUMN_ORDER,
            show_column_headers: false,
            show_column_dividers: false,
        }
    }
}

type ViewOption = (&'static str, fn(&mut LogViewOptions) -> &mut bool);

const SHOW_OPTIONS: [ViewOption; 3] = [
    ("Compact References View", |options| {
        &mut options.compact_references
    }),
    ("Tag Names", |options| &mut options.tag_names),
    ("References on the Left", |options| {
        &mut options.references_on_the_left
    }),
];
const COLUMN_OPTIONS: [ViewOption; 5] = [
    ("Author", |options| &mut options.show_author),
    ("Date", |options| &mut options.show_date),
    ("Hash", |options| &mut options.show_hash),
    ("Column Headers", |options| &mut options.show_column_headers),
    ("Column Dividers", |options| {
        &mut options.show_column_dividers
    }),
];
const HIGHLIGHT_OPTIONS: [ViewOption; 3] = [
    ("My Commits", |options| &mut options.highlight_my_commits),
    ("Merge Commits", |options| {
        &mut options.highlight_merge_commits
    }),
    ("Current Branch", |options| {
        &mut options.highlight_current_branch
    }),
];

impl LogViewOptions {
    fn column_width(&self, column: LogColumn) -> u16 {
        self.column_widths
            .get(column.index())
            .copied()
            .flatten()
            .unwrap_or_else(|| column.default_width())
    }

    fn shown_columns(&self) -> [bool; 3] {
        [self.show_author, self.show_date, self.show_hash]
    }

    fn shows(&self, slot: ColumnSlot) -> bool {
        slot.is_none_or(|column| {
            self.shown_columns()
                .get(column.index())
                .is_some_and(|shown| *shown)
        })
    }

    /// The shown columns from left to right.
    fn shown_order(&self) -> Vec<ColumnSlot> {
        // A stored order that lacks a column or names one twice is not one of ours.
        let complete = DEFAULT_COLUMN_ORDER
            .iter()
            .all(|slot| self.column_order.contains(slot));
        let order = if complete {
            self.column_order
        } else {
            DEFAULT_COLUMN_ORDER
        };
        order.into_iter().filter(|&slot| self.shows(slot)).collect()
    }

    pub(super) fn load(cx: &App) -> Self {
        KeyValueStore::global(cx)
            .read_kvp(VIEW_OPTIONS_KEY)
            .log_err()
            .flatten()
            .and_then(|stored| serde_json::from_str(&stored).log_err())
            .unwrap_or_default()
    }

    fn save(&self, cx: &App) {
        let Some(serialized) = serde_json::to_string(self).log_err() else {
            return;
        };
        let store = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            store
                .write_kvp(VIEW_OPTIONS_KEY.to_string(), serialized)
                .await
        })
        .detach_and_log_err(cx);
    }
}

/// The user that Git commits as in the repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GitIdentity {
    email: String,
    normalized_name: String,
    normalized_mailbox: String,
}

fn normalize_identity(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn mailbox(email: &str) -> &str {
    email.split('@').next().unwrap_or(email)
}

impl GitIdentity {
    fn new(name: &str, email: &str) -> Option<Self> {
        let (name, email) = (name.trim(), email.trim());
        (!name.is_empty() || !email.is_empty()).then(|| Self {
            email: email.to_lowercase(),
            normalized_name: normalize_identity(name),
            normalized_mailbox: normalize_identity(mailbox(email)),
        })
    }

    fn is_author(&self, name: &str, email: &str) -> bool {
        let matches =
            |own: &str, other: &str| !own.is_empty() && own == normalize_identity(other).as_str();
        (!self.email.is_empty() && self.email == email.to_lowercase())
            || matches(&self.normalized_name, name)
            || matches(&self.normalized_mailbox, mailbox(email))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefLabelKind {
    Head,
    Local,
    Remote,
    Tag,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RefLabel {
    kind: RefLabelKind,
    /// Empty for a tag that is shown without its name.
    text: SharedString,
    title: SharedString,
    /// The decorations in Git's format that this label stands for.
    decorations: Vec<SharedString>,
}

/// The labels of a commit. In the compact view a local branch absorbs its remote-tracking
/// branches ("origin & main") and `HEAD` is left out next to other references.
fn ref_labels(
    decorations: &[SharedString],
    options: &LogViewOptions,
    is_remote: impl Fn(&str) -> bool,
) -> Vec<RefLabel> {
    let mut has_head = false;
    let mut tags = Vec::new();
    let mut locals = Vec::new();
    let mut remotes = Vec::new();
    for decoration in decorations {
        if let Some(tag) = decoration.strip_prefix("tag: ") {
            tags.push((tag, decoration));
            continue;
        }
        let name = match decoration.strip_prefix("HEAD -> ") {
            Some(name) => {
                has_head = true;
                name
            }
            None if decoration.as_ref() == "HEAD" => {
                has_head = true;
                continue;
            }
            None => decoration.as_ref(),
        };
        if !is_remote(name) {
            locals.push((name, decoration));
        } else if !name.ends_with("/HEAD") {
            remotes.push((name, decoration));
        }
    }

    let mut labels = Vec::new();
    if has_head && (!options.compact_references || (locals.is_empty() && remotes.is_empty())) {
        labels.push(RefLabel {
            kind: RefLabelKind::Head,
            text: "HEAD".into(),
            title: "HEAD".into(),
            decorations: Vec::new(),
        });
    }
    for (local, decoration) in locals {
        let mut prefixes = Vec::new();
        let mut title = local.to_string();
        let mut label_decorations = vec![decoration.clone()];
        if options.compact_references {
            remotes.retain(|(remote, decoration)| {
                let Some(prefix) = remote
                    .strip_suffix(local)
                    .and_then(|prefix| prefix.strip_suffix('/'))
                else {
                    return true;
                };
                prefixes.push(prefix);
                title.push_str(", ");
                title.push_str(remote);
                label_decorations.push((*decoration).clone());
                false
            });
        }
        labels.push(RefLabel {
            kind: RefLabelKind::Local,
            text: if prefixes.is_empty() {
                local.to_string().into()
            } else {
                format!("{} & {local}", prefixes.join(", ")).into()
            },
            title: title.into(),
            decorations: label_decorations,
        });
    }
    labels.extend(remotes.into_iter().map(|(remote, decoration)| RefLabel {
        kind: RefLabelKind::Remote,
        text: remote.to_string().into(),
        title: remote.to_string().into(),
        decorations: vec![decoration.clone()],
    }));
    if options.tag_names {
        labels.extend(tags.into_iter().map(|(tag, decoration)| RefLabel {
            kind: RefLabelKind::Tag,
            text: tag.to_string().into(),
            title: tag.to_string().into(),
            decorations: vec![decoration.clone()],
        }));
    } else if !tags.is_empty() {
        let names = tags.iter().map(|(tag, _)| *tag).collect::<Vec<_>>();
        labels.push(RefLabel {
            kind: RefLabelKind::Tag,
            text: SharedString::default(),
            title: names.join(", ").into(),
            decorations: tags
                .iter()
                .map(|(_, decoration)| (*decoration).clone())
                .collect(),
        });
    }
    labels
}

/// A straight piece of an edge inside one row. The columns are lanes, and the rows go from 0
/// at the top of the row to 1 at its bottom.
#[derive(Clone, Copy, Debug, PartialEq)]
struct GraphPiece {
    from: (f32, f32),
    to: (f32, f32),
    color: Hsla,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct RowGraph {
    pieces: Vec<GraphPiece>,
    /// How many lanes the row takes, so that its message starts right after them.
    lanes: usize,
}

impl RowGraph {
    fn reserve_lane(&mut self, lane: f32) {
        self.lanes = self.lanes.max(lane.ceil() as usize + 1);
    }

    fn push(&mut self, from: (f32, f32), to: (f32, f32), color: Hsla) {
        self.reserve_lane(from.0.max(to.0));
        self.pieces.push(GraphPiece { from, to, color });
    }
}

struct RowGraphs {
    range: Range<usize>,
    rows: Vec<RowGraph>,
}

impl RowGraphs {
    fn push(&mut self, row: usize, from: (f32, f32), to: (f32, f32), color: Hsla) {
        if let Some(row) = row
            .checked_sub(self.range.start)
            .and_then(|index| self.rows.get_mut(index))
        {
            row.push(from, to, color);
        }
    }

    fn push_straight(&mut self, lane: f32, from_row: usize, to_row: usize, color: Hsla) {
        for row in from_row.max(self.range.start)..(to_row + 1).min(self.range.end) {
            let top = if row == from_row { 0.5 } else { 0. };
            let bottom = if row == to_row { 0.5 } else { 1. };
            if top < bottom {
                self.push(row, (lane, top), (lane, bottom), color);
            }
        }
    }

    fn push_diagonal(&mut self, from_lane: f32, to_lane: f32, to_row: usize, color: Hsla) {
        let middle = (from_lane + to_lane) / 2.;
        if let Some(from_row) = to_row.checked_sub(1) {
            self.push(from_row, (from_lane, 0.5), (middle, 1.), color);
        }
        self.push(to_row, (middle, 0.), (to_lane, 0.5), color);
    }
}

/// The parts of the edges that cross each row of `range`. Edges are straight, and change
/// lanes diagonally between two rows.
fn row_graphs(data: &GraphData, range: Range<usize>) -> Vec<RowGraph> {
    let mut graphs = RowGraphs {
        rows: vec![RowGraph::default(); range.len()],
        range,
    };
    for (row, commit) in graphs
        .rows
        .iter_mut()
        .zip(data.commits.get(graphs.range.clone()).unwrap_or_default())
    {
        row.reserve_lane(commit.lane as f32);
    }

    let lines = match graphs.range.end.checked_sub(1) {
        Some(last_row) => data.lines_touching(graphs.range.start, last_row),
        None => Vec::new(),
    };
    for line in lines {
        let color = line.color.get();
        let mut lane = line.child_column as f32;
        let mut row = line.full_interval.start;
        for segment in &line.segments {
            match segment {
                CommitLineSegment::Straight { to_row } => {
                    graphs.push_straight(lane, row, *to_row, color);
                    row = *to_row;
                }
                CommitLineSegment::Curve {
                    to_column, on_row, ..
                } => {
                    let to_lane = *to_column as f32;
                    if *on_row > row {
                        graphs.push_straight(lane, row, on_row - 1, color);
                        graphs.push_diagonal(lane, to_lane, *on_row, color);
                    } else {
                        graphs.push(row, (lane, 0.5), (to_lane, 0.5), color);
                    }
                    lane = to_lane;
                    row = *on_row;
                }
            }
        }
    }
    graphs.rows
}

fn paint_circle(center: Point<Pixels>, radius: Pixels, color: Hsla, window: &mut Window) {
    let bounds = Bounds::centered_at(center, size(radius * 2., radius * 2.));
    window.paint_quad(fill(bounds, color).corner_radii(radius));
}

fn render_row_graph(
    graph: RowGraph,
    lane: usize,
    color: Hsla,
    is_head: bool,
    background: Hsla,
) -> impl IntoElement {
    let width = LANE_WIDTH * graph.lanes as f32;
    let paint = move |bounds: Bounds<Pixels>, _: (), window: &mut Window, _: &mut App| {
        let position = |(lane, row): (f32, f32)| {
            bounds.origin + point(LANE_WIDTH * (lane + 0.5), bounds.size.height * row)
        };
        for piece in &graph.pieces {
            let (from, to) = (position(piece.from), position(piece.to));
            let color = piece.color;
            if from.x == to.x {
                let line = Bounds::from_corners(
                    from - point(LINE_WIDTH / 2., px(0.)),
                    to + point(LINE_WIDTH / 2., px(0.)),
                );
                window.paint_quad(fill(line, color));
                continue;
            }
            let mut builder = PathBuilder::stroke(LINE_WIDTH);
            builder.move_to(from);
            builder.line_to(to);
            if let Some(path) = builder.build().log_err() {
                window.paint_path(path, color);
            }
        }

        let center = position((lane as f32, 0.5));
        if is_head {
            window.paint_quad(quad(
                Bounds::centered_at(center, size(HEAD_RING_SIZE, HEAD_RING_SIZE)),
                HEAD_RING_SIZE / 2.,
                background,
                HEAD_NODE_BORDER,
                color,
                BorderStyle::Solid,
            ));
            paint_circle(center, HEAD_NODE_INNER_RADIUS, color, window);
        } else {
            paint_circle(center, NODE_RADIUS, color, window);
        }
    };
    // The lanes that leave no room for the message are cut off.
    div()
        .flex_none()
        .h_full()
        .max_w(relative(0.5))
        .overflow_hidden()
        .child(canvas(|_, _, _| {}, paint).w(width).h_full())
}

/// "5 min ago", "Today 10:42" or "Yesterday 10:42"; older commits show their date and time.
fn format_pretty_time(time: OffsetDateTime, now: OffsetDateTime) -> String {
    let age = now - time;
    if !age.is_negative() {
        if age.whole_minutes() < 1 {
            return "Moments ago".to_string();
        }
        if age.whole_hours() < 1 {
            return format!("{} min ago", age.whole_minutes());
        }
    }
    let clock = time_format::format_time(time);
    if time.date() == now.date() {
        format!("Today {clock}")
    } else if now.date().previous_day() == Some(time.date()) {
        format!("Yesterday {clock}")
    } else {
        format!("{} {clock}", time_format::format_date(time, now, false))
    }
}

fn format_commit_time(timestamp: i64, cx: &App) -> String {
    let date_style = GitGraphSettings::get_global(cx).date_style;
    let Ok(time) = OffsetDateTime::from_unix_timestamp(timestamp) else {
        return format_timestamp(timestamp, date_style, cx);
    };
    let local_offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
    let time = time.to_offset(local_offset);
    let has_own_format = ProjectSettings::get_global(cx)
        .git
        .date_format
        .format(time)
        .is_some();
    if date_style == GitDateStyle::Relative || has_own_format {
        format_timestamp(timestamp, date_style, cx)
    } else {
        format_pretty_time(time, OffsetDateTime::now_utc().to_offset(local_offset))
    }
}

impl GitGraph {
    pub(super) fn log_row_height(window: &Window) -> Pixels {
        let scale = window.scale_factor();
        (ROW_HEIGHT.to_pixels(window.rem_size()) * scale).round() / scale
    }

    pub(super) fn load_git_identity(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let path = repository.read(cx).work_directory_abs_path.clone();
        let git_store = self.git_store.read(cx);
        let read = |key: &str| {
            git_store.git_config(path.clone(), vec!["--get".to_string(), key.to_string()], cx)
        };
        let (name, email) = (read("user.name"), read("user.email"));
        self._git_identity_task = cx.spawn(async move |this, cx| {
            // Git fails when the value is not set, which only means that no commit is marked.
            let name = name.await.unwrap_or_default();
            let email = email.await.unwrap_or_default();
            this.update(cx, |this, cx| {
                this.git_identity = GitIdentity::new(&name, &email);
                cx.notify();
            })
            .log_err();
        });
    }

    pub(super) fn update_view_options(
        &mut self,
        change: impl FnOnce(&mut LogViewOptions),
        cx: &mut Context<Self>,
    ) {
        change(&mut self.view_options);
        self.view_options.save(cx);
        self.invalidate_sidebar();
        cx.notify();
    }

    /// The commits of the current branch are only marked while others are shown as well.
    fn marks_current_branch(&self, cx: &App) -> bool {
        if !self.view_options.highlight_current_branch || self.is_comparison {
            return false;
        }
        match &self.log_source {
            LogSource::All => true,
            LogSource::Branch(name) => {
                name.as_ref() != "HEAD"
                    && self.get_repository(cx).is_none_or(|repository| {
                        repository
                            .read(cx)
                            .branch
                            .as_ref()
                            .is_none_or(|branch| branch.name() != name.as_ref())
                    })
            }
            LogSource::Path(_) | LogSource::Sha(_) => false,
        }
    }

    pub(super) fn render_log_rows(
        &self,
        display_commit_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row_height = Self::log_row_height(window);
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .tab_index(2)
            .tab_group()
            .tab_stop(false)
            .on_drag_move::<DraggedColumnDivider>(cx.listener(
                |this, event: &DragMoveEvent<DraggedColumnDivider>, window, cx| {
                    this.drag_column(event.event.position.x, window, cx);
                },
            ))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.finish_column_drag(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.finish_column_drag(cx)),
            )
            .flex()
            .flex_col()
            .children(self.render_column_headers(window, cx))
            .child(
                Table::new(1)
                    .interactable(&self.table_interaction_state)
                    .disable_base_style()
                    .hide_row_borders()
                    .hide_row_hover()
                    .map_row(self.map_commit_row(row_height, self.marks_current_branch(cx), cx))
                    .uniform_list(
                        "git-log-commits",
                        display_commit_count,
                        cx.processor(Self::render_log_row_contents),
                    ),
            )
            .into_any_element()
    }

    fn render_log_row_contents(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Vec<AnyElement>> {
        let row_height = Self::log_row_height(window);
        let options = self.view_options;
        let repository = self.get_repository(cx);
        if let Some(repository) = repository.as_ref() {
            self.prefetch_commit_data(range.clone(), repository, cx);
        }
        let shows_graph = self.commit_filter.is_none() && !self.is_path_history();
        let mut graphs = if shows_graph {
            row_graphs(&self.graph_data, range.clone())
        } else {
            Vec::new()
        }
        .into_iter();

        let commits = range
            .map(|row| {
                let index = self.display_row_to_commit_idx(row);
                (index, self.graph_data.commits.get(index).cloned())
            })
            .collect::<Vec<_>>();
        let remote_names = &self.graph_data.remote_branch_names;
        let marks_current_branch = self.marks_current_branch(cx);
        let is_focused = self.is_list_focused(window, cx);
        let (pixel, layout) = self.log_column_layout(window, cx);
        let order = options.shown_order();
        let spacing = pixel * layout.spacing;

        commits
            .into_iter()
            .map(|(index, commit)| {
                let graph = graphs.next();
                let Some((commit, repository)) = commit.zip(repository.as_ref()) else {
                    return vec![div().h(row_height).into_any_element()];
                };
                let data = repository.update(cx, |repository, cx| {
                    match repository.fetch_commit_data(commit.data.sha, false, cx) {
                        CommitDataState::Loaded(data) => Some(data.clone()),
                        CommitDataState::Loading(_) => None,
                    }
                });

                let is_head = commit
                    .data
                    .ref_names
                    .iter()
                    .any(|name| name.as_ref() == "HEAD" || name.starts_with("HEAD -> "));
                let is_merge = options.highlight_merge_commits && commit.data.parents.len() > 1;
                let is_mine = options.highlight_my_commits
                    && self.git_identity.as_ref().zip(data.as_ref()).is_some_and(
                        |(identity, data)| {
                            identity.is_author(&data.author_name, &data.author_email)
                        },
                    );
                let color = if is_merge {
                    Color::Placeholder
                } else {
                    Color::Default
                };
                let (subject, author, time) = match &data {
                    Some(data) => (
                        data.subject.clone(),
                        data.author_name.clone(),
                        format_commit_time(data.commit_timestamp, cx),
                    ),
                    None => ("Loading…".into(), SharedString::default(), String::new()),
                };

                let highlights = if self.search_state.matches.contains(&commit.data.sha) {
                    self.search_highlights(&subject)
                } else {
                    Vec::new()
                };
                let subject = HighlightedLabel::from_ranges(subject, highlights)
                    .color(color)
                    .when(is_head, |label| label.weight(FontWeight::SEMIBOLD))
                    .truncate();

                let labels = ref_labels(&commit.data.ref_names, &options, |name| {
                    if remote_names.is_empty() {
                        name.contains('/')
                    } else {
                        remote_names.contains(name)
                    }
                });
                let references = (!labels.is_empty())
                    .then(|| self.render_ref_labels(index, labels, cx).into_any_element());
                let (references_before, references_after) = if options.references_on_the_left {
                    (references, None)
                } else {
                    (None, references)
                };

                let graph = graph.map(|graph| {
                    let background = self
                        .row_background(
                            index,
                            is_focused,
                            marks_current_branch && commit.on_head_branch,
                            cx,
                        )
                        .map_or(cx.theme().colors().editor_background, |color| {
                            cx.theme().colors().editor_background.blend(color)
                        });
                    render_row_graph(graph, commit.lane, commit.color.get(), is_head, background)
                });
                let first = order.first().copied();
                let column = |column: LogColumn, text: SharedString, weight: Option<FontWeight>| {
                    let width = layout.columns.get(column.index()).copied();
                    div()
                        .relative()
                        .flex_none()
                        .h_full()
                        .w(pixel * width.unwrap_or_default())
                        .child(
                            h_flex().size_full().pl(spacing).overflow_hidden().child(
                                Label::new(text)
                                    .color(color)
                                    .when_some(weight, |label, weight| label.weight(weight))
                                    .truncate(),
                            ),
                        )
                        .when(first != Some(Some(column)), |this| {
                            this.child(self.render_column_divider(Some(index), Some(column), cx))
                        })
                };

                let message = h_flex()
                    .relative()
                    .flex_none()
                    .w(pixel * layout.subject)
                    .h_full()
                    .overflow_hidden()
                    .gap_1p5()
                    .children(graph)
                    .children(references_before)
                    .child(
                        div()
                            .id(("log-subject", index))
                            .flex_1()
                            .min_w(SUBJECT_MIN_WIDTH)
                            .overflow_hidden()
                            .child(subject),
                    )
                    .children(references_after)
                    .when(first != Some(None), |this| {
                        this.child(self.render_column_divider(Some(index), None, cx))
                    });

                let mut message = Some(message);
                let mut cells = Vec::with_capacity(order.len());
                for &slot in &order {
                    match slot {
                        None => cells.extend(message.take().map(IntoElement::into_any_element)),
                        Some(LogColumn::Author) => cells.push(
                            column(
                                LogColumn::Author,
                                author.clone(),
                                is_mine.then_some(FontWeight::SEMIBOLD),
                            )
                            .into_any_element(),
                        ),
                        Some(LogColumn::Date) => cells.push(
                            column(LogColumn::Date, time.clone().into(), None).into_any_element(),
                        ),
                        Some(LogColumn::Hash) => cells.push(
                            column(
                                LogColumn::Hash,
                                commit.data.sha.display_short().into(),
                                None,
                            )
                            .into_any_element(),
                        ),
                    }
                }

                vec![
                    h_flex()
                        .h(row_height)
                        .w_full()
                        .px(spacing)
                        .gap(spacing)
                        .children(cells)
                        .into_any_element(),
                ]
            })
            .collect()
    }

    /// The widths of the columns, in pixels of the reference design, and the size of one.
    fn log_column_layout(&self, window: &Window, cx: &App) -> (Pixels, ColumnLayout) {
        // The list knows its width before it asks for the rows.
        let row_width = self
            .table_interaction_state
            .read(cx)
            .scroll_handle
            .0
            .borrow()
            .last_item_size
            .map_or(window.viewport_size().width, |size| size.item.width);
        let pixel = spec_rems(1.).to_pixels(window.rem_size());
        let options = self.view_options;
        let layout = column_layout(
            row_width / pixel,
            LogColumn::ALL.map(|column| {
                options
                    .shows(Some(column))
                    .then(|| options.column_width(column) as f32)
            }),
        );
        (pixel, layout)
    }

    /// The strip on the left edge of a column, which resizes it. Its line is only painted if
    /// dividers are turned on; the header, which has no commit, also shows a grip.
    fn render_column_divider(
        &self,
        commit_index: Option<usize>,
        slot: ColumnSlot,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let name = slot.map_or_else(|| "Commit".to_string(), |column| format!("{column:?}"));
        let row = commit_index.map_or_else(|| "header".to_string(), |index| index.to_string());
        let shows_line = self.view_options.show_column_dividers;
        let colors = cx.theme().colors();
        div()
            .id(SharedString::from(format!(
                "git-log-column-divider-{row}-{name}"
            )))
            .debug_selector(|| format!("git-log-column-divider-{row}-{name}"))
            .absolute()
            .top_0()
            .left(spec_rems(-4.))
            .w(spec_rems(8.))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_col_resize()
            .when(shows_line, |this| {
                this.child(
                    div()
                        .absolute()
                        .top_0()
                        .left(spec_rems(4.))
                        .w(px(1.))
                        .h_full()
                        .bg(colors.border),
                )
                .when(commit_index.is_none(), |this| {
                    this.child(
                        div()
                            .w(px(2.))
                            .h(spec_rems(16.))
                            .rounded(px(1.))
                            .bg(colors.text_disabled),
                    )
                })
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if event.click_count == 2 {
                        if let Some(column) = slot {
                            this.reset_column_width(column, cx);
                        }
                        return;
                    }
                    // Escape reaches the list while the divider is dragged.
                    window.focus(&this.focus_handle, cx);
                    let widths =
                        LogColumn::ALL.map(|column| this.view_options.column_width(column));
                    this.column_drag = Some(ColumnDrag {
                        column: slot,
                        start_x: event.position.x,
                        widths,
                    });
                }),
            )
            .on_click(|_, _, cx| cx.stop_propagation())
            .on_drag(DraggedColumnDivider, |_, _, _, cx| cx.new(|_| gpui::Empty))
    }

    /// The names of the columns, by which they are dragged to another place.
    pub(super) fn render_column_headers(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if !self.view_options.show_column_headers {
            return None;
        }
        let (pixel, layout) = self.log_column_layout(window, cx);
        let spacing = pixel * layout.spacing;
        let order = self.view_options.shown_order();
        let colors = cx.theme().colors();
        let accent = colors.border_focused;
        let cells = order.iter().enumerate().map(|(position, &slot)| {
            let width = match slot {
                None => layout.subject,
                Some(column) => layout
                    .columns
                    .get(column.index())
                    .copied()
                    .unwrap_or_default(),
            };
            let source_of_drop = order.clone();
            div()
                .id(SharedString::from(format!(
                    "git-log-column-header-{}",
                    column_title(slot)
                )))
                .relative()
                .flex_none()
                .h_full()
                .w(pixel * width)
                .cursor_pointer()
                .child(
                    h_flex().size_full().pl(spacing).overflow_hidden().child(
                        Label::new(column_title(slot))
                            .color(Color::Muted)
                            .truncate(),
                    ),
                )
                .when(position > 0, |this| {
                    this.child(self.render_column_divider(None, slot, cx))
                })
                .drag_over::<DraggedColumnHeader>(move |style, _, _, _| {
                    style.bg(accent.opacity(0.25))
                })
                .on_drag(
                    DraggedColumnHeader { column: slot },
                    move |_, _, window, cx| {
                        cx.stop_propagation();
                        window.refresh();
                        cx.new(|_| DraggedColumnHeader { column: slot })
                    },
                )
                .on_drop(
                    cx.listener(move |this, dragged: &DraggedColumnHeader, _, cx| {
                        let from = source_of_drop
                            .iter()
                            .position(|other| *other == dragged.column);
                        let after = from.is_some_and(|from| from < position);
                        this.move_column(dragged.column, slot, after, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| window.focus(&this.focus_handle, cx)),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.deploy_column_menu(event.position, slot, window, cx);
                    }),
                )
        });
        Some(
            h_flex()
                .flex_none()
                .h(ROW_HEIGHT)
                .w_full()
                .px(spacing)
                .gap(spacing)
                .border_b_1()
                .border_color(colors.border_variant)
                .children(cells.collect::<Vec<_>>())
                .into_any_element(),
        )
    }

    fn move_column(
        &mut self,
        source: ColumnSlot,
        target: ColumnSlot,
        after: bool,
        cx: &mut Context<Self>,
    ) {
        self.update_view_options(
            |options| {
                options.column_order = moved_column(options.column_order, source, target, after)
            },
            cx,
        );
    }

    fn deploy_column_menu(
        &mut self,
        position: Point<Pixels>,
        slot: ColumnSlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let order = self.view_options.shown_order();
        let index = order.iter().position(|other| *other == slot);
        let left = index.and_then(|index| order.get(index.checked_sub(1)?).copied());
        let right = index.and_then(|index| order.get(index + 1).copied());
        let graph = cx.weak_entity();
        let context_menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for (label, target, after) in [("Move Left", left, false), ("Move Right", right, true)]
            {
                let graph = graph.clone();
                if let Some(target) = target {
                    menu = menu.entry(label, None, move |_, cx| {
                        graph
                            .update(cx, |graph, cx| graph.move_column(slot, target, after, cx))
                            .log_err();
                    });
                }
            }
            if let Some(column) = slot {
                let reset = graph.clone();
                let hide = graph.clone();
                menu = menu
                    .entry("Reset Width", None, move |_, cx| {
                        reset
                            .update(cx, |graph, cx| graph.reset_column_width(column, cx))
                            .log_err();
                    })
                    .separator()
                    .entry("Hide Column", None, move |_, cx| {
                        hide.update(cx, |graph, cx| {
                            graph.update_view_options(
                                |options| match column {
                                    LogColumn::Author => options.show_author = false,
                                    LogColumn::Date => options.show_date = false,
                                    LogColumn::Hash => options.show_hash = false,
                                },
                                cx,
                            )
                        })
                        .log_err();
                    });
            }
            menu
        });
        self.set_context_menu(context_menu, position, None, window, cx);
    }

    /// Ends a drag of a column or of its divider; false if there is none.
    pub(super) fn cancel_column_drag(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let resizing = self.column_drag.is_some();
        self.finish_column_drag(cx);
        let dragging = cx.has_active_drag();
        if dragging {
            cx.stop_active_drag(window);
        }
        resizing || dragging
    }

    fn drag_column(&mut self, pointer_x: Pixels, window: &Window, cx: &mut Context<Self>) {
        let Some(drag) = self.column_drag else {
            return;
        };
        let distance = (pointer_x - drag.start_x) / spec_rems(1.).to_pixels(window.rem_size());
        let resized = resized_columns(
            drag.widths,
            &self.view_options.shown_order(),
            drag.column,
            distance,
        );
        let mut stored = self.view_options.column_widths;
        for ((slot, width), start) in stored.iter_mut().zip(resized).zip(drag.widths) {
            if width != start {
                *slot = Some(width);
            }
        }
        if stored != self.view_options.column_widths {
            self.view_options.column_widths = stored;
            cx.notify();
        }
    }

    fn finish_column_drag(&mut self, cx: &mut Context<Self>) {
        if self.column_drag.take().is_some() {
            self.view_options.save(cx);
        }
    }

    fn reset_column_width(&mut self, column: LogColumn, cx: &mut Context<Self>) {
        self.update_view_options(
            |options| {
                if let Some(width) = options.column_widths.get_mut(column.index()) {
                    *width = None;
                }
            },
            cx,
        );
    }

    fn render_ref_labels(
        &self,
        commit_idx: usize,
        labels: Vec<RefLabel>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let remote_color = theme
            .syntax()
            .style_for_name("attribute")
            .and_then(|style| style.color)
            .map_or(Color::Warning, Color::Custom);
        let labels = labels
            .into_iter()
            .enumerate()
            .map(|(label_idx, label)| {
                let icon_color = match label.kind {
                    RefLabelKind::Head => Color::Warning,
                    RefLabelKind::Local => Color::Created,
                    RefLabelKind::Remote => remote_color,
                    RefLabelKind::Tag => Color::Placeholder,
                };
                let RefLabel {
                    text,
                    title,
                    decorations,
                    ..
                } = label;
                h_flex()
                    .id(SharedString::from(format!(
                        "git-log-ref-{commit_idx}-{label_idx}"
                    )))
                    .debug_selector(|| format!("git-log-ref-{commit_idx}-{label_idx}"))
                    .min_w(px(11.))
                    .overflow_hidden()
                    .gap_1()
                    .child(
                        Icon::new(IconName::GitRefLabel)
                            .size(IconSize::Custom(spec_rems(11.)))
                            .color(icon_color),
                    )
                    .when(!text.is_empty(), |this| {
                        this.child(
                            Label::new(text)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        )
                    })
                    .tooltip(move |_, cx| Tooltip::simple(title.clone(), cx))
                    .when(!decorations.is_empty(), |this| {
                        this.on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                match decorations.as_slice() {
                                    [decoration] => this.deploy_ref_context_menu(
                                        event.position,
                                        commit_idx,
                                        decoration.clone(),
                                        window,
                                        cx,
                                    ),
                                    _ => this.deploy_hidden_refs_context_menu(
                                        event.position,
                                        commit_idx,
                                        decorations.clone(),
                                        window,
                                        cx,
                                    ),
                                }
                            }),
                        )
                    })
            })
            .collect::<Vec<_>>();
        h_flex()
            .flex_none()
            // The message of the commit is more important than the names of its branches.
            .max_w(relative(if self.view_options.compact_references {
                1. / 3.
            } else {
                0.7
            }))
            .overflow_hidden()
            .gap_2()
            .children(labels)
    }

    /// The buttons above the commits, in the order of the reference design.
    pub(super) fn render_filter_actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let graph = cx.weak_entity();
        let options_menu = |id: &'static str, icon: IconName, title: &'static str| {
            PopoverMenu::new(id)
                .trigger_with_tooltip(
                    IconButton::new((id, 0usize), icon).icon_size(IconSize::Small),
                    Tooltip::text(title),
                )
                .anchor(Anchor::TopRight)
        };
        let recent_graph = cx.weak_entity();
        let tab_focus_handle = self.focus_handle.clone();
        let button = |id: &'static str, icon: IconName, title: &'static str| {
            IconButton::new(id, icon)
                .icon_size(IconSize::Small)
                .tooltip(Tooltip::text(title))
        };
        let can_cherry_pick = self.cherry_pick_candidate().is_some();
        h_flex()
            .flex_none()
            .ml_auto()
            .gap_1()
            .child(
                button(
                    "git-log-bookmarks",
                    IconName::Bookmark,
                    "Bookmarked Commits",
                )
                .disabled(true),
            )
            .when(!self.is_comparison, |this| {
                this.child(
                    options_menu("git-log-new-tab", IconName::Plus, "Open Another Log Tab").menu(
                        move |window, cx| {
                            let focus_handle = tab_focus_handle.clone();
                            Some(ContextMenu::build(window, cx, move |menu, _, _| {
                                menu.context(focus_handle)
                                    .action(
                                        "In Tool Window",
                                        crate::git_tool_window::OpenLogTab.boxed_clone(),
                                    )
                                    .action("In Editor", Open.boxed_clone())
                            }))
                        },
                    ),
                )
            })
            .child(
                options_menu("git-log-recent-filters", IconName::Clock, "Recent Filters").menu(
                    move |window, cx| {
                        let recent = recent_graph
                            .read_with(cx, |graph, _| graph.recent_filters.clone())
                            .ok()?;
                        let graph = recent_graph.clone();
                        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                            for filters in recent {
                                let graph = graph.clone();
                                menu = menu.entry(filters.label(), None, move |window, cx| {
                                    graph
                                        .update(cx, |graph, cx| {
                                            graph.apply_filters(filters.clone(), window, cx)
                                        })
                                        .log_err();
                                });
                            }
                            menu
                        }))
                    },
                ),
            )
            .child(
                button("git-log-refresh", IconName::ArrowCircle, "Refresh")
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            )
            .child(
                button(
                    "git-log-cherry-pick",
                    IconName::GitCherryPick,
                    "Cherry-Pick",
                )
                .disabled(!can_cherry_pick)
                .on_click(cx.listener(|this, _, window, cx| this.cherry_pick(window, cx))),
            )
            .child(
                options_menu(
                    "git-log-graph-options",
                    IconName::SortAlphabetically,
                    "Graph Options",
                )
                .menu({
                    let graph = graph.clone();
                    move |window, cx| {
                        let current = graph.read_with(cx, |graph, _| graph.log_order).ok()?;
                        let graph = graph.clone();
                        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                            menu = menu.header("Sort");
                            for (label, order) in [
                                ("By Commit Date", LogOrder::DateOrder),
                                ("Topologically", LogOrder::TopoOrder),
                            ] {
                                let graph = graph.clone();
                                menu = menu.toggleable_entry(
                                    label,
                                    current == order,
                                    IconPosition::Start,
                                    None,
                                    move |_, cx| {
                                        graph
                                            .update(cx, |graph, cx| graph.set_log_order(order, cx))
                                            .log_err();
                                    },
                                );
                            }
                            menu
                        }))
                    }
                }),
            )
            .child(
                options_menu("git-log-view-options", IconName::Eye, "View Options").menu(
                    move |window, cx| {
                        let current = graph.read_with(cx, |graph, _| graph.view_options).ok()?;
                        let graph = graph.clone();
                        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                            for (header, options) in [
                                ("Show", SHOW_OPTIONS.as_slice()),
                                ("Columns", COLUMN_OPTIONS.as_slice()),
                                ("Highlight", HIGHLIGHT_OPTIONS.as_slice()),
                            ] {
                                menu = menu.header(header);
                                for &(label, option) in options {
                                    let graph = graph.clone();
                                    let mut current = current;
                                    menu = menu.toggleable_entry(
                                        label,
                                        *option(&mut current),
                                        IconPosition::Start,
                                        None,
                                        move |_, cx| {
                                            graph
                                                .update(cx, |graph, cx| {
                                                    graph.update_view_options(
                                                        |options| {
                                                            let value = option(options);
                                                            *value = !*value;
                                                        },
                                                        cx,
                                                    )
                                                })
                                                .log_err();
                                        },
                                    );
                                }
                            }
                            menu
                        }))
                    },
                ),
            )
            .child(
                button(
                    "git-log-go-to",
                    IconName::MagnifyingGlass,
                    "Go to Hash/Branch/Tag",
                )
                .on_click(cx.listener(|this, _, window, cx| this.open_go_to_revision(window, cx))),
            )
    }

    fn set_log_order(&mut self, log_order: LogOrder, cx: &mut Context<Self>) {
        if self.log_order != log_order {
            self.log_order = log_order;
            self.invalidate_state(cx);
        }
    }
}

/// What the filter bar was set to.
#[derive(Clone, PartialEq)]
pub(super) struct RecentFilters {
    log_source: LogSource,
    user: Option<SharedString>,
    date: Option<DateFilter>,
    text: String,
    regex: bool,
}

const RECENT_FILTERS_LIMIT: usize = 10;

/// `RecentFilters` as they are kept between sessions.
#[derive(Serialize, Deserialize)]
struct StoredFilters {
    branch: Option<String>,
    path: Option<String>,
    user: Option<String>,
    date: Option<DateFilter>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    regex: bool,
}

fn recent_filters_key(work_directory: &std::path::Path) -> String {
    format!(
        "git_log_recent_filters:{}",
        work_directory.to_string_lossy()
    )
}

pub(super) fn load_recent_filters(
    work_directory: &std::path::Path,
    cx: &App,
) -> Vec<RecentFilters> {
    KeyValueStore::global(cx)
        .read_kvp(&recent_filters_key(work_directory))
        .log_err()
        .flatten()
        .and_then(|stored| serde_json::from_str::<Vec<StoredFilters>>(&stored).log_err())
        .unwrap_or_default()
        .into_iter()
        .take(RECENT_FILTERS_LIMIT)
        .map(|stored| RecentFilters {
            log_source: match (stored.branch, stored.path) {
                (Some(branch), _) => LogSource::Branch(branch.into()),
                (None, Some(path)) => RepoPath::new(&path)
                    .log_err()
                    .map_or(LogSource::All, LogSource::Path),
                (None, None) => LogSource::All,
            },
            user: stored.user.map(Into::into),
            date: stored.date,
            text: stored.text,
            regex: stored.regex,
        })
        .collect()
}

/// Writes after `previous`: tasks of their own may run in any order, and an older list must not
/// end up over a newer one.
fn save_recent_filters(
    work_directory: &std::path::Path,
    filters: &[RecentFilters],
    previous: Task<()>,
    cx: &App,
) -> Task<()> {
    let stored = filters
        .iter()
        .map(|filters| StoredFilters {
            branch: match &filters.log_source {
                LogSource::Branch(name) => Some(name.to_string()),
                _ => None,
            },
            path: match &filters.log_source {
                LogSource::Path(path) => Some(path.as_unix_str().to_string()),
                _ => None,
            },
            user: filters.user.as_ref().map(ToString::to_string),
            date: filters.date,
            text: filters.text.clone(),
            regex: filters.regex,
        })
        .collect::<Vec<_>>();
    let Some(serialized) = serde_json::to_string(&stored).log_err() else {
        return previous;
    };
    let key = recent_filters_key(work_directory);
    let store = KeyValueStore::global(cx);
    cx.background_spawn(async move {
        previous.await;
        store.write_kvp(key, serialized).await.log_err();
    })
}

impl RecentFilters {
    fn label(&self) -> String {
        let source = match &self.log_source {
            LogSource::Branch(name) if name.as_ref() != "HEAD" => Some(name.to_string()),
            LogSource::Path(path) => Some(path.as_unix_str().to_string()),
            _ => None,
        };
        let parts = [
            source,
            self.user.as_ref().map(ToString::to_string),
            (!self.text.is_empty()).then(|| self.text.clone()),
            self.date.map(|date| date.label().to_string()),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        if parts.is_empty() {
            "All commits".to_string()
        } else {
            parts.join(" · ")
        }
    }
}

/// The commit that a branch, a tag or the start of a hash names, among the loaded ones.
fn find_revision<'a>(
    commits: impl Iterator<Item = (Oid, &'a [SharedString])> + Clone,
    text: &str,
) -> Option<Oid> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let named = commits.clone().find(|(_, decorations)| {
        decorations.iter().any(|decoration| {
            let name = decoration
                .strip_prefix("tag: ")
                .or_else(|| decoration.strip_prefix("HEAD -> "))
                .unwrap_or(decoration);
            name == text || (text == "HEAD" && decoration.starts_with("HEAD -> "))
        })
    });
    if let Some((sha, _)) = named {
        return Some(sha);
    }
    if text.len() < 4 || !text.chars().all(|character| character.is_ascii_hexdigit()) {
        return None;
    }
    let prefix = text.to_ascii_lowercase();
    commits
        .map(|(sha, _)| sha)
        .find(|sha| sha.to_string().starts_with(&prefix))
}

struct GoToRevisionModal {
    editor: Entity<Editor>,
    graph: WeakEntity<GitGraph>,
}

impl EventEmitter<DismissEvent> for GoToRevisionModal {}
impl ModalView for GoToRevisionModal {}

impl Focusable for GoToRevisionModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for GoToRevisionModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("GoToRevision")
            .w(spec_rems(420.))
            .elevation_2(cx)
            .p_2()
            .gap_1()
            .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| {
                let text = this.editor.read(cx).text(cx);
                this.graph
                    .update(cx, |graph, cx| graph.go_to_revision(&text, cx))
                    .log_err();
                cx.emit(DismissEvent);
            }))
            .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(DismissEvent)))
            .child(Label::new("Go to Hash/Branch/Tag"))
            .child(self.editor.clone())
    }
}

impl GitGraph {
    fn current_filters(&self, cx: &App) -> RecentFilters {
        RecentFilters {
            log_source: self.log_source.clone(),
            user: self.user_filter.clone(),
            date: self.date_filter,
            text: self.search_state.editor.read(cx).text(cx),
            regex: self.search_regex,
        }
    }

    pub(super) fn remember_filters(&mut self, cx: &App) {
        if !self.embedded_mode {
            return;
        }
        let filters = self.current_filters(cx);
        self.recent_filters.retain(|recent| *recent != filters);
        self.recent_filters.insert(0, filters);
        self.recent_filters.truncate(RECENT_FILTERS_LIMIT);
        if let Some(repository) = self.get_repository(cx) {
            let previous = std::mem::replace(&mut self.saving_filters, Task::ready(()));
            self.saving_filters = save_recent_filters(
                &repository.read(cx).work_directory_abs_path,
                &self.recent_filters,
                previous,
                cx,
            );
        }
    }

    fn apply_filters(
        &mut self,
        filters: RecentFilters,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.user_filter = filters.user;
        self.date_filter = filters.date;
        self.search_regex = filters.regex;
        self.search_state.editor.update(cx, |editor, cx| {
            editor.set_text(filters.text.clone(), window, cx)
        });
        self.set_log_source(filters.log_source, cx);
        self.recompute_filtered_indices(cx);
        if !filters.regex {
            self.search(filters.text.into(), cx);
        }
        self.remember_filters(cx);
        cx.notify();
    }

    /// The selected commit, if it can be picked: it is not in the current branch yet.
    fn cherry_pick_candidate(&self) -> Option<Oid> {
        let commit = self.graph_data.commits.get(self.selected_entry_idx?)?;
        (!commit.on_head_branch && commit.data.parents.len() < 2).then_some(commit.data.sha)
    }

    fn cherry_pick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((sha, operations)) = self.cherry_pick_candidate().zip(self.operations(cx)) else {
            return;
        };
        operations.run_on_commit(CommitOperation::CherryPick, sha, window, cx);
    }

    fn open_go_to_revision(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let graph = cx.weak_entity();
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    let editor = cx.new(|cx| {
                        let mut editor = Editor::single_line(window, cx);
                        editor.set_placeholder_text("Hash, branch or tag", window, cx);
                        editor
                    });
                    GoToRevisionModal { editor, graph }
                });
            })
            .log_err();
    }

    fn go_to_revision(&mut self, text: &str, cx: &mut Context<Self>) {
        let found = find_revision(
            self.graph_data
                .commits
                .iter()
                .map(|commit| (commit.data.sha, commit.data.ref_names.as_slice())),
            text,
        );
        if let Some(sha) = found {
            self.select_commit_by_sha(sha, cx);
            return;
        }
        let message = format!("'{}' was not found in the log", text.trim());
        self.workspace
            .update(cx, |workspace, cx| show_problem(workspace, message, cx))
            .log_err();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shelf_tests::{git, open_prepared, wait_until};
    use gpui::{TestAppContext, VisualTestContext};
    use time::macros::datetime;

    fn labels(decorations: &[&str], options: LogViewOptions) -> Vec<(RefLabelKind, String)> {
        let decorations = decorations
            .iter()
            .map(|name| SharedString::from(name.to_string()))
            .collect::<Vec<_>>();
        ref_labels(&decorations, &options, |name| name.starts_with("origin/"))
            .into_iter()
            .map(|label| (label.kind, label.text.to_string()))
            .collect()
    }

    #[test]
    fn labels_of_a_commit() {
        let decorations = [
            "HEAD -> main",
            "tag: v1",
            "tag: v2",
            "origin/main",
            "origin/HEAD",
            "origin/fix/x",
            "team/x",
        ];
        assert_eq!(
            labels(&decorations, LogViewOptions::default()),
            [
                (RefLabelKind::Local, "origin & main".to_string()),
                (RefLabelKind::Local, "team/x".to_string()),
                (RefLabelKind::Remote, "origin/fix/x".to_string()),
                (RefLabelKind::Tag, String::new()),
            ]
        );
        assert_eq!(
            labels(
                &decorations,
                LogViewOptions {
                    compact_references: false,
                    tag_names: true,
                    ..Default::default()
                }
            ),
            [
                (RefLabelKind::Head, "HEAD".to_string()),
                (RefLabelKind::Local, "main".to_string()),
                (RefLabelKind::Local, "team/x".to_string()),
                (RefLabelKind::Remote, "origin/main".to_string()),
                (RefLabelKind::Remote, "origin/fix/x".to_string()),
                (RefLabelKind::Tag, "v1".to_string()),
                (RefLabelKind::Tag, "v2".to_string()),
            ]
        );
        assert_eq!(
            labels(&["HEAD"], LogViewOptions::default()),
            [(RefLabelKind::Head, "HEAD".to_string())]
        );
    }

    #[test]
    fn columns_shrink_together_and_leave_the_message_its_room() {
        let widths = [Some(130.), Some(140.), None];
        let wide = column_layout(1000., widths);
        assert_eq!(wide.columns, [130., 140., 0.]);
        assert_eq!(wide.spacing, 8.);
        assert_eq!(wide.subject, 1000. - 16. - 16. - 270.);

        let narrow = column_layout(355., widths);
        let [author, date, hash] = narrow.columns;
        assert!((narrow.subject - (355. - narrow.spacing * 2.) / 2.).abs() < 0.01);
        assert!(author < 130. && date < 140. && hash == 0.);
        assert!((author / date - 130. / 140.).abs() < 0.001);
        let used = narrow.subject + author + date + narrow.spacing * 4.;
        assert!((used - 355.).abs() < 0.01, "{used}");

        for row_width in [60., 10., 0.] {
            let tiny = column_layout(row_width, [Some(130.), Some(140.), Some(72.)]);
            assert!(tiny.columns.iter().all(|width| *width >= 0.), "{tiny:?}");
            assert!(tiny.subject >= 0. && tiny.subject <= row_width, "{tiny:?}");
        }
    }

    #[test]
    fn a_divider_moves_width_between_its_neighbours() {
        let widths = [130, 140, 72];
        let order = DEFAULT_COLUMN_ORDER;
        let (author, date, hash) = (
            Some(LogColumn::Author),
            Some(LogColumn::Date),
            Some(LogColumn::Hash),
        );
        // The message gives the first column its room, and takes it back.
        assert_eq!(
            resized_columns(widths, &order, author, -20.),
            [150, 140, 72]
        );
        assert_eq!(resized_columns(widths, &order, date, 20.), [150, 120, 72]);
        assert_eq!(resized_columns(widths, &order, date, -200.), [40, 230, 72]);
        assert_eq!(
            resized_columns(widths, &[None, date, hash], date, 10.),
            [130, 130, 72]
        );
        assert_eq!(
            resized_columns(widths, &[None, author, hash], hash, 10.),
            [140, 140, 62]
        );
        assert_eq!(
            resized_columns(widths, &order, author, -5000.),
            [800, 140, 72]
        );
        assert_eq!(
            resized_columns(widths, &order, author, 5000.),
            [40, 140, 72]
        );
        // Behind the message, its divider resizes the column before it.
        assert_eq!(
            resized_columns(widths, &[author, None, date], None, 10.),
            [140, 140, 72]
        );
        assert_eq!(
            resized_columns(widths, &[author, None], author, 10.),
            widths
        );
    }

    #[test]
    fn columns_are_moved_before_and_behind_others() {
        let (author, date, hash) = (
            Some(LogColumn::Author),
            Some(LogColumn::Date),
            Some(LogColumn::Hash),
        );
        assert_eq!(
            moved_column(DEFAULT_COLUMN_ORDER, date, None, false),
            [date, None, author, hash]
        );
        assert_eq!(
            moved_column(DEFAULT_COLUMN_ORDER, None, hash, true),
            [author, date, hash, None]
        );
        assert_eq!(
            moved_column(DEFAULT_COLUMN_ORDER, date, date, true),
            DEFAULT_COLUMN_ORDER
        );
    }

    #[test]
    fn a_stored_order_that_is_not_complete_is_not_used() {
        let options: LogViewOptions =
            serde_json::from_str(r#"{"column_order":["Date","Date",null,"Hash"]}"#)
                .expect("the options are valid");
        assert_eq!(
            options.shown_order(),
            [None, Some(LogColumn::Author), Some(LogColumn::Date)]
        );
        let options: LogViewOptions = serde_json::from_str("{}").expect("the options are valid");
        assert_eq!(options.column_order, DEFAULT_COLUMN_ORDER);
        assert!(!options.show_column_headers && !options.show_column_dividers);
    }

    #[test]
    fn stored_options_keep_their_column_widths() {
        let options: LogViewOptions =
            serde_json::from_str(r#"{"show_hash":true}"#).expect("options of an older build");
        assert_eq!(options.column_width(LogColumn::Date), 140);
        assert!(options.show_hash);
        let mut options = options;
        options.column_widths = [Some(90), None, None];
        let stored = serde_json::to_string(&options).expect("serializable");
        assert_eq!(
            serde_json::from_str::<LogViewOptions>(&stored).expect("readable"),
            options
        );
    }

    #[test]
    fn a_revision_is_found_by_name_or_hash() {
        let first: Oid = "aaaa111100000000000000000000000000000000"
            .parse()
            .expect("hash");
        let second: Oid = "bbbb222200000000000000000000000000000000"
            .parse()
            .expect("hash");
        let first_names: Vec<SharedString> = vec!["HEAD -> main".into()];
        let second_names: Vec<SharedString> = vec!["tag: v1".into(), "origin/cafe".into()];
        let commits = [
            (first, first_names.as_slice()),
            (second, second_names.as_slice()),
        ];
        let find = |text| find_revision(commits.into_iter(), text);
        assert_eq!(find("main"), Some(first));
        assert_eq!(find("HEAD"), Some(first));
        assert_eq!(find(" v1 "), Some(second));
        assert_eq!(find("origin/cafe"), Some(second));
        assert_eq!(find("BBBB2"), Some(second));
        assert_eq!(find("bbb"), None);
        assert_eq!(find("missing"), None);
        assert_eq!(find(""), None);
    }

    #[test]
    fn own_commits_are_found_by_name_or_address() {
        let identity = GitIdentity::new("Ann Example\n", "Ann.E@example.com\n").unwrap();
        assert!(identity.is_author("Somebody", "ann.e@EXAMPLE.com"));
        assert!(identity.is_author("ann-example", "other@example.com"));
        assert!(identity.is_author("Somebody", "anne@another.example"));
        assert!(!identity.is_author("Ben", "ben@example.com"));
        assert!(!identity.is_author("", ""));
        assert_eq!(GitIdentity::new("\n", ""), None);
    }

    #[test]
    fn recent_times_are_pretty() {
        let now = datetime!(2026-03-01 10:30 UTC);
        let clock = |time| time_format::format_time(time);
        let shown = |time| format_pretty_time(time, now);
        assert_eq!(shown(datetime!(2026-03-01 10:29:30 UTC)), "Moments ago");
        assert_eq!(shown(datetime!(2026-03-01 10:21 UTC)), "9 min ago");
        let time = datetime!(2026-03-01 09:30 UTC);
        assert_eq!(shown(time), format!("Today {}", clock(time)));
        let time = datetime!(2026-02-28 23:59 UTC);
        assert_eq!(shown(time), format!("Yesterday {}", clock(time)));
        let time = datetime!(2026-02-27 23:59 UTC);
        let date = time_format::format_date(time, now, false);
        assert_eq!(shown(time), format!("{date} {}", clock(time)));
        let time = datetime!(2026-03-01 11:00 UTC);
        assert_eq!(shown(time), format!("Today {}", clock(time)));
    }

    fn commits(edges: &[(u32, &[u32], &str)]) -> Vec<Arc<InitialGraphCommitData>> {
        let oid = |number: u32| Oid::from_bytes(&[number.to_be_bytes(); 5].concat()).unwrap();
        edges
            .iter()
            .map(|(sha, parents, name)| {
                Arc::new(InitialGraphCommitData {
                    sha: oid(*sha),
                    parents: parents.iter().map(|parent| oid(*parent)).collect(),
                    ref_names: if name.is_empty() {
                        Vec::new()
                    } else {
                        vec![name.to_string().into()]
                    },
                })
            })
            .collect()
    }

    #[test]
    fn edges_are_split_into_rows() {
        let mut data = GraphData::new().tracking_head_branch();
        data.add_commits(&commits(&[
            (5, &[3], "feature"),
            (4, &[2, 3], "HEAD -> main"),
            (3, &[1], ""),
            (2, &[1], ""),
            (1, &[], ""),
        ]));
        assert_eq!(
            data.commits
                .iter()
                .map(|commit| commit.on_head_branch)
                .collect::<Vec<_>>(),
            [false, true, true, true, true]
        );

        let rows = row_graphs(&data, 0..5);
        assert_eq!(rows.len(), 5);
        // Every edge continues where it left the row above.
        for pair in rows.windows(2) {
            let ends = |row: &RowGraph, bottom: bool| {
                let mut lanes = row
                    .pieces
                    .iter()
                    .filter_map(|piece| {
                        let (end, edge) = if bottom {
                            (piece.to, 1.)
                        } else {
                            (piece.from, 0.)
                        };
                        (end.1 == edge).then_some((end.0 * 2.) as usize)
                    })
                    .collect::<Vec<_>>();
                lanes.sort_unstable();
                lanes
            };
            assert_eq!(ends(&pair[0], true), ends(&pair[1], false), "{pair:?}");
        }
        assert!(rows[0].pieces.iter().all(|piece| piece.from.1 >= 0.5));
        assert!(rows[4].pieces.iter().all(|piece| piece.to.1 <= 0.5));
        for (row, commit) in rows.iter().zip(&data.commits) {
            assert!(row.lanes > commit.lane);
        }
        assert_eq!(rows[0].lanes, 1);

        for start in 0..5 {
            assert_eq!(row_graphs(&data, start..5), rows[start..]);
        }
        assert_eq!(row_graphs(&data, 5..7), vec![RowGraph::default(); 2]);
    }

    fn open(fixture: &crate::shelf_tests::Fixture, cx: &mut VisualTestContext) -> Entity<GitGraph> {
        let repository = fixture
            .project
            .read_with(cx, |project, cx| project.active_repository(cx))
            .unwrap();
        let git_store = fixture
            .project
            .read_with(cx, |project, _| project.git_store().clone());
        fixture.workspace.update_in(cx, |workspace, window, cx| {
            let handle = workspace.weak_handle();
            let graph = cx.new(|cx| {
                GitGraph::new_embedded(
                    repository.read(cx).id,
                    git_store,
                    handle,
                    Some(LogSource::All),
                    window,
                    cx,
                )
            });
            workspace.add_item_to_active_pane(Box::new(graph.clone()), None, true, window, cx);
            graph
        })
    }

    #[test]
    fn numbers_in_names_are_ordered_as_numbers() {
        let mut tags = ["v1.9", "v1.10", "beta", "v1.2", "Alpha"];
        tags.sort_by(|left, right| natural_order(right, left));
        assert_eq!(tags, ["v1.10", "v1.9", "v1.2", "beta", "Alpha"]);
    }

    #[gpui::test]
    async fn only_the_visible_branches_become_elements(cx: &mut TestAppContext) {
        const COUNT: usize = 2000;
        let prepare = |root: &std::path::Path| {
            git(root, &["commit", "-q", "--allow-empty", "-m", "base"]);
            let head = std::fs::read_to_string(root.join(".git/refs/heads/main")).unwrap();
            let head = head.trim();
            let mut packed = String::new();
            for kind in ["heads", "tags"] {
                for number in 0..COUNT {
                    packed.push_str(&format!("{head} refs/{kind}/n{number:04}\n"));
                }
            }
            std::fs::write(root.join(".git/packed-refs"), packed).unwrap();
        };
        let (fixture, mut cx) = open_prepared(prepare, cx).await;
        let cx = &mut cx;
        let graph = open(&fixture, cx);
        wait_until("the branches and tags", cx, |cx| {
            graph.read_with(cx, |graph, cx| {
                // The HEAD row, both groups and all their refs, `main` among them.
                graph.sidebar_content(cx).rows.len() == 2 * COUNT + 4
            })
        })
        .await;
        graph.read_with(cx, |graph, cx| {
            let content = graph.sidebar_content(cx);
            let clashing = LogSource::Branch("tags/n0000".into());
            assert!(content.rows.iter().any(|row| matches!(
                &row.target,
                BranchSidebarTarget::Source(log_source) if *log_source == clashing
            )));
        });

        let draw = |cx: &mut VisualTestContext| {
            graph.update(cx, |_, cx| cx.notify());
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        draw(cx);
        let builds = graph.read_with(cx, |graph, _| graph.sidebar_builds.get());
        draw(cx);
        draw(cx);
        graph.read_with(cx, |graph, _| {
            assert_eq!(graph.sidebar_builds.get(), builds);
            let drawn = graph.sidebar_rows_drawn.get();
            assert!(drawn > 0 && drawn < 200, "{drawn}");
        });

        // The rows are 24 high, 12 from the sides and touch each other, as in the reference design.
        let pixel = cx.update(|window, _| spec_rems(1.).to_pixels(window.rem_size()));
        let padding = cx.update(|window, _| rems(0.25).to_pixels(window.rem_size()));
        let tree = cx.debug_bounds("git-sidebar-tree").unwrap();
        let head = cx
            .debug_bounds("git-sidebar-row-git-graph-sidebar-head")
            .unwrap();
        let local = cx.debug_bounds("git-sidebar-row-local").unwrap();
        let close = |left: Pixels, right: Pixels| (left - right).abs() < px(1.);
        assert!(close(head.size.height, pixel * 24.), "{head:?}");
        assert!(close(local.top(), head.bottom()), "{head:?} {local:?}");
        assert!(
            close(head.left() - tree.left(), pixel * 12.),
            "{head:?} {tree:?}"
        );
        assert!(
            close(tree.right() - head.right(), pixel * 12.),
            "{head:?} {tree:?}"
        );
        assert!(close(head.top() - tree.top(), padding), "{head:?} {tree:?}");

        graph.update(cx, |graph, cx| {
            let last = graph.sidebar_content(cx).rows.len() - 1;
            graph
                .sidebar_scroll_handle
                .scroll_to_item(last, ScrollStrategy::Bottom);
        });
        draw(cx);
        draw(cx);
        let last = cx
            .debug_bounds("git-sidebar-row-git-graph-sidebar-branch-tags-n0000")
            .expect("the last tag after scrolling to it");
        assert!(last.bottom() <= tree.bottom() + px(1.), "{last:?} {tree:?}");
        assert!(cx.debug_bounds("git-sidebar-row-local").is_none());

        graph.update_in(cx, |graph, window, cx| {
            graph.branch_sidebar_filter.update(cx, |editor, cx| {
                editor.set_text("n1999", window, cx);
            });
        });
        cx.run_until_parked();
        draw(cx);
        draw(cx);
        graph.read_with(cx, |graph, cx| {
            assert_eq!(graph.sidebar_builds.get(), builds + 1);
            // HEAD, and each group with its one match.
            assert_eq!(graph.sidebar_content(cx).rows.len(), 5);
        });
    }

    #[gpui::test]
    async fn the_branches_have_a_group_of_tags(cx: &mut TestAppContext) {
        let prepare = |root: &std::path::Path| {
            git(root, &["commit", "-q", "--allow-empty", "-m", "base"]);
            git(root, &["tag", "v2"]);
            git(root, &["tag", "v10"]);
        };
        let (fixture, mut cx) = open_prepared(prepare, cx).await;
        let cx = &mut cx;
        let graph = open(&fixture, cx);
        wait_until("the tags", cx, |cx| {
            graph.read_with(cx, |graph, _| {
                graph.sidebar_tags.get(&graph.repo_id)
                    == Some(&vec!["v10".to_string(), "v2".to_string()])
            })
        })
        .await;
    }

    #[gpui::test]
    async fn recent_filters_are_kept_for_the_next_log(cx: &mut TestAppContext) {
        let prepare = |root: &std::path::Path| {
            git(root, &["commit", "-q", "--allow-empty", "-m", "base"]);
        };
        let (fixture, mut cx) = open_prepared(prepare, cx).await;
        let cx = &mut cx;
        let graph = open(&fixture, cx);
        graph.update(cx, |graph, cx| {
            graph.set_log_source(LogSource::Branch("main".into()), cx);
            graph.user_filter = Some("Test".into());
            graph.date_filter = Some(DateFilter::Last7Days);
            graph.remember_filters(cx);
        });
        let expected = graph.read_with(cx, |graph, _| graph.recent_filters.clone());
        assert_eq!(expected.len(), 2);
        // The database writes on a thread of its own.
        wait_until("the stored filters", cx, |cx| {
            cx.update(|_, cx| load_recent_filters(&fixture.root, cx) == expected)
        })
        .await;

        let next = open(&fixture, cx);
        next.read_with(cx, |graph, _| assert!(graph.recent_filters == expected));
    }

    #[gpui::test]
    async fn an_unmerged_branch_is_deleted_only_when_forced(cx: &mut TestAppContext) {
        let prepare = |root: &std::path::Path| {
            git(root, &["commit", "-q", "--allow-empty", "-m", "base"]);
            git(root, &["checkout", "-q", "-b", "unmerged-for-the-toolbar"]);
            git(root, &["commit", "-q", "--allow-empty", "-m", "only here"]);
            git(root, &["checkout", "-q", "main"]);
        };
        let (fixture, mut cx) = open_prepared(prepare, cx).await;
        let cx = &mut cx;
        let graph = open(&fixture, cx);
        let delete = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                let operations = graph.read(cx).operations(cx).expect("a repository");
                operations.delete_local_branch("unmerged-for-the-toolbar".into(), window, cx);
            });
        };
        let exists = || {
            !git(
                &fixture.root,
                &["branch", "--list", "unmerged-for-the-toolbar"],
            )
            .is_empty()
        };

        delete(cx);
        wait_until("the question", cx, |cx| cx.has_pending_prompt()).await;
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(exists());

        delete(cx);
        wait_until("the question", cx, |cx| cx.has_pending_prompt()).await;
        cx.simulate_prompt_answer("Force Delete");
        wait_until("the branch to be gone", cx, |_| !exists()).await;
        assert!(
            git::console::lines()
                .iter()
                .any(|line| line.text.ends_with("unmerged-for-the-toolbar")
                    && line.text.starts_with("git branch "))
        );
    }

    #[gpui::test]
    async fn the_log_shows_labels_beside_the_message(cx: &mut TestAppContext) {
        let prepare = |root: &std::path::Path| {
            let commit = |message| {
                git(root, &["commit", "-q", "--allow-empty", "-m", message]);
            };
            commit("base");
            git(root, &["checkout", "-q", "-b", "feature"]);
            commit("feature");
            git(root, &["checkout", "-q", "main"]);
            git(root, &["merge", "-q", "--no-ff", "--no-edit", "feature"]);
            git(root, &["checkout", "-q", "-b", "other", "HEAD~1"]);
            commit("other");
            git(root, &["checkout", "-q", "main"]);
        };
        let (fixture, mut cx) = open_prepared(prepare, cx).await;
        let cx = &mut cx;
        let graph = open(&fixture, cx);
        let label_of = |graph: &GitGraph, name: &str| {
            graph
                .graph_data
                .commits
                .iter()
                .position(|commit| commit.data.ref_names.iter().any(|label| label == name))
        };
        wait_until("the commits and the user", cx, |cx| {
            graph.read_with(cx, |graph, _| {
                label_of(graph, "HEAD -> main").is_some() && graph.git_identity.is_some()
            }) && fixture.project.read_with(cx, |project, cx| {
                project
                    .active_repository(cx)
                    .is_some_and(|repository| repository.read(cx).branch.is_some())
            })
        })
        .await;
        let (main, other) = graph.read_with(cx, |graph, cx| {
            assert!(graph.marks_current_branch(cx));
            let other = label_of(graph, "other").unwrap();
            for (index, commit) in graph.graph_data.commits.iter().enumerate() {
                assert_eq!(commit.on_head_branch, index != other);
            }
            (label_of(graph, "HEAD -> main").unwrap(), other)
        });

        let left = |row: usize, cx: &mut VisualTestContext| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let selector: &'static str = format!("git-log-ref-{row}-0").leak();
            cx.debug_bounds(selector).unwrap().left()
        };
        let (main_right, other_right) = (left(main, cx), left(other, cx));
        graph.update(cx, |graph, cx| {
            graph.update_view_options(|options| options.references_on_the_left = true, cx)
        });
        assert!(left(main, cx) < main_right);
        assert!(left(other, cx) < other_right);

        // The options are kept for the next Log.
        cx.run_until_parked();
        let stored = cx.update(|_, cx| LogViewOptions::load(cx));
        assert!(stored.references_on_the_left);

        graph.update(cx, |graph, cx| {
            graph.set_log_source(LogSource::Branch("main".into()), cx);
            assert!(!graph.marks_current_branch(cx));
            graph.set_log_source(LogSource::Branch("other".into()), cx);
            assert!(graph.marks_current_branch(cx));
        });
    }

    #[test]
    fn a_long_history_is_not_coloured_anew_for_every_page() {
        const PAGES: u32 = 300;
        const PAGE: u32 = 1000;
        let history = long_history(PAGES * PAGE);
        let mut data = GraphData::new();
        for page in history.chunks(PAGE as usize) {
            data.add_commits(page);
        }
        data.finish_coloring();
        assert!(data.recolor_count < 40, "{}", data.recolor_count);
        assert_eq!(data.colored_count, history.len());

        let started = Instant::now();
        data.recolor();
        println!(
            "colouring {} commits: {:?}",
            history.len(),
            started.elapsed()
        );
    }

    #[test]
    fn commits_between_two_colourings_have_the_colour_of_their_line() {
        let history = long_history(1100);
        let mut data = GraphData::new();
        data.add_commits(&history[..1000]);
        data.add_commits(&history[1000..]);
        assert_eq!(data.recolor_count, 1);
        let color = |row: usize| data.commits.get(row).map(|commit| commit.color.get());
        assert_eq!(color(1099), color(999));
    }

    #[test]
    fn the_index_of_lines_finds_what_a_walk_over_all_of_them_finds() {
        // A side branch that spans many blocks beside short merges.
        let mut history = (2..=1000u32)
            .rev()
            .map(|number| {
                let parents = match number {
                    1000 => vec![999, 3],
                    _ if number.is_multiple_of(7) && number > 10 => {
                        vec![number - 1, number - 5]
                    }
                    _ => vec![number - 1],
                };
                (number, parents)
            })
            .collect::<Vec<_>>();
        history.push((1, Vec::new()));
        let edges = history
            .iter()
            .map(|(number, parents)| (*number, parents.as_slice(), ""))
            .collect::<Vec<_>>();
        let mut data = GraphData::new();
        data.add_commits(&commits(&edges));

        for (first, last) in [
            (0, 0),
            (0, 39),
            (127, 128),
            (100, 400),
            (500, 540),
            (960, 999),
        ] {
            let walked = data
                .lines
                .iter()
                .filter(|line| line.full_interval.start <= last && line.full_interval.end >= first)
                .map(Rc::as_ptr)
                .collect::<Vec<_>>();
            let found = data
                .lines_touching(first, last)
                .into_iter()
                .map(Rc::as_ptr)
                .collect::<Vec<_>>();
            assert!(!walked.is_empty());
            assert_eq!(found, walked, "{first}..={last}");
        }
    }

    /// `count` commits in one line, every fifth of them a merge.
    fn long_history(count: u32) -> Vec<Arc<InitialGraphCommitData>> {
        let history = (0..count)
            .map(|index| {
                let number = count - index;
                let parents = match number {
                    0 | 1 => Vec::new(),
                    _ if number.is_multiple_of(5) => vec![number - 1, number - 4],
                    _ => vec![number - 1],
                };
                (number, parents)
            })
            .collect::<Vec<_>>();
        let mut edges = history
            .iter()
            .map(|(number, parents)| (*number, parents.as_slice(), ""))
            .collect::<Vec<_>>();
        if let Some(first) = edges.first_mut() {
            first.2 = "HEAD -> main";
        }
        commits(&edges)
    }

    /// Prints what the layout costs with a long history.
    #[test]
    #[ignore]
    fn measure_the_rows_of_a_long_history() {
        const COUNT: u32 = 100_000;
        let commits = long_history(COUNT);
        let load = |mut data: GraphData| {
            let started = Instant::now();
            data.add_commits(&commits);
            println!("adding {COUNT} commits: {:?}", started.elapsed());
            data
        };
        load(GraphData::new());
        let mut data = load(GraphData::new().tracking_head_branch());
        let started = Instant::now();
        data.recolor();
        println!("colouring {COUNT} commits: {:?}", started.elapsed());
        for start in [0, COUNT as usize / 2, COUNT as usize - 40] {
            let started = Instant::now();
            for _ in 0..100 {
                std::hint::black_box(row_graphs(&data, start..start + 40));
            }
            println!("40 rows from {start}: {:?}", started.elapsed() / 100);
        }
    }
}
