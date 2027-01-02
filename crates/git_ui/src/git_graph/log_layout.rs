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

/// Every branch gets its own colour; they are computed, so they do not run out like the
/// accents of a theme.
pub(super) const LANE_COLOR_COUNT: usize = 255;

// Sizes of the reference design, which is drawn with 13px text, scaled with the UI font.
const ROW_HEIGHT: Rems = spec_rems(26.);
const SUBJECT_MIN_WIDTH: Rems = rems(5.);

// The widths and the shrinking of the reference design's columns, in its pixels.
const COLUMN_MIN_WIDTH: f32 = 40.;
const COLUMN_MAX_WIDTH: f32 = 800.;
const SUBJECT_BASIS_WIDTH: f32 = 220.;
const ROW_SPACING: f32 = 8.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
/// Only the columns on both sides of the divider change; the message takes up the rest.
fn resized_columns(
    widths: [u16; 3],
    shown: [bool; 3],
    column: LogColumn,
    distance: f32,
) -> [u16; 3] {
    let clamp = |width: f32| width.clamp(COLUMN_MIN_WIDTH, COLUMN_MAX_WIDTH).round();
    let mut resized = widths;
    let index = column.index();
    let Some(&width) = widths.get(index) else {
        return widths;
    };
    let previous = shown
        .iter()
        .take(index)
        .rposition(|shown| *shown)
        .and_then(|previous| Some((previous, *widths.get(previous)?)));
    let new_width = match previous {
        Some((previous, previous_width)) => {
            let left = clamp(previous_width as f32 + distance);
            if let Some(slot) = resized.get_mut(previous) {
                *slot = left as u16;
            }
            clamp(width as f32 + previous_width as f32 - left)
        }
        None => clamp(width as f32 - distance),
    };
    if let Some(slot) = resized.get_mut(index) {
        *slot = new_width as u16;
    }
    resized
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ColumnDrag {
    column: LogColumn,
    start_x: Pixels,
    widths: [u16; 3],
}

struct DraggedColumnDivider;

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
    /// Widths that the user chose, in the order of `LogColumn`.
    column_widths: [Option<u16>; 3],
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
            column_widths: [None; 3],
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
const COLUMN_OPTIONS: [ViewOption; 3] = [
    ("Author", |options| &mut options.show_author),
    ("Date", |options| &mut options.show_date),
    ("Hash", |options| &mut options.show_hash),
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
    color_idx: usize,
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

    fn push(&mut self, from: (f32, f32), to: (f32, f32), color_idx: usize) {
        self.reserve_lane(from.0.max(to.0));
        self.pieces.push(GraphPiece {
            from,
            to,
            color_idx,
        });
    }
}

struct RowGraphs {
    range: Range<usize>,
    rows: Vec<RowGraph>,
}

impl RowGraphs {
    fn push(&mut self, row: usize, from: (f32, f32), to: (f32, f32), color_idx: usize) {
        if let Some(row) = row
            .checked_sub(self.range.start)
            .and_then(|index| self.rows.get_mut(index))
        {
            row.push(from, to, color_idx);
        }
    }

    fn push_straight(&mut self, lane: f32, from_row: usize, to_row: usize, color_idx: usize) {
        for row in from_row.max(self.range.start)..(to_row + 1).min(self.range.end) {
            let top = if row == from_row { 0.5 } else { 0. };
            let bottom = if row == to_row { 0.5 } else { 1. };
            if top < bottom {
                self.push(row, (lane, top), (lane, bottom), color_idx);
            }
        }
    }

    fn push_diagonal(&mut self, from_lane: f32, to_lane: f32, to_row: usize, color_idx: usize) {
        let middle = (from_lane + to_lane) / 2.;
        if let Some(from_row) = to_row.checked_sub(1) {
            self.push(from_row, (from_lane, 0.5), (middle, 1.), color_idx);
        }
        self.push(to_row, (middle, 0.), (to_lane, 0.5), color_idx);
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

    for line in &data.lines {
        if line.full_interval.start >= graphs.range.end
            || line.full_interval.end < graphs.range.start
        {
            continue;
        }
        let color_idx = line.color_idx;
        let mut lane = line.child_column as f32;
        let mut row = line.full_interval.start;
        for segment in &line.segments {
            match segment {
                CommitLineSegment::Straight { to_row } => {
                    graphs.push_straight(lane, row, *to_row, color_idx);
                    row = *to_row;
                }
                CommitLineSegment::Curve {
                    to_column, on_row, ..
                } => {
                    let to_lane = *to_column as f32;
                    if *on_row > row {
                        graphs.push_straight(lane, row, on_row - 1, color_idx);
                        graphs.push_diagonal(lane, to_lane, *on_row, color_idx);
                    } else {
                        graphs.push(row, (lane, 0.5), (to_lane, 0.5), color_idx);
                    }
                    lane = to_lane;
                    row = *on_row;
                }
            }
        }
    }
    graphs.rows
}

/// The colour that JetBrains IDEs give to a branch of the graph: the number picks a hue, and
/// the saturation and brightness are always the same.
fn lane_color(color_idx: usize) -> Hsla {
    let channel = |factor: usize, offset: usize| ((color_idx * factor + offset) % 100 + 70) as f32;
    let (red, green, blue) = (channel(200, 30), channel(130, 50), channel(90, 100));
    let max = red.max(green).max(blue);
    let delta = max - red.min(green).min(blue);
    let hue = if delta == 0. {
        0.
    } else if max == red {
        ((green - blue) / delta / 6.).rem_euclid(1.)
    } else if max == green {
        (2. + (blue - red) / delta) / 6.
    } else {
        (4. + (red - green) / delta) / 6.
    };
    // Saturation and brightness of 60% each, as lightness.
    gpui::hsla(hue, 3. / 7., 0.42, 1.)
}

fn paint_circle(center: Point<Pixels>, radius: Pixels, color: Hsla, window: &mut Window) {
    let bounds = Bounds::centered_at(center, size(radius * 2., radius * 2.));
    window.paint_quad(fill(bounds, color).corner_radii(radius));
}

fn render_row_graph(
    graph: RowGraph,
    lane: usize,
    color_idx: usize,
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
            let color = lane_color(piece.color_idx);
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
        let color = lane_color(color_idx);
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
        let remote_names = repository
            .as_ref()
            .filter(|_| {
                commits.iter().any(|(_, commit)| {
                    commit
                        .as_ref()
                        .is_some_and(|commit| !commit.data.ref_names.is_empty())
                })
            })
            .map(|repository| {
                repository
                    .read(cx)
                    .branch_list
                    .iter()
                    .filter(|branch| branch.is_remote())
                    .map(|branch| branch.name().to_string())
                    .collect::<HashSet<_>>()
            })
            .unwrap_or_default();
        let marks_current_branch = self.marks_current_branch(cx);
        let is_focused = self.is_list_focused(window, cx);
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
        let shown = options.shown_columns();
        let layout = column_layout(
            row_width / pixel,
            LogColumn::ALL.map(|column| {
                shown
                    .get(column.index())
                    .is_some_and(|shown| *shown)
                    .then(|| options.column_width(column) as f32)
            }),
        );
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
                    render_row_graph(graph, commit.lane, commit.color_idx, is_head, background)
                });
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
                        .child(self.render_column_divider(index, column, cx))
                };

                let message = h_flex()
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
                    .children(references_after);

                vec![
                    h_flex()
                        .h(row_height)
                        .w_full()
                        .px(spacing)
                        .gap(spacing)
                        .child(message)
                        .when(options.show_author, |row| {
                            row.child(column(
                                LogColumn::Author,
                                author,
                                is_mine.then_some(FontWeight::SEMIBOLD),
                            ))
                        })
                        .when(options.show_date, |row| {
                            row.child(column(LogColumn::Date, time.into(), None))
                        })
                        .when(options.show_hash, |row| {
                            row.child(column(
                                LogColumn::Hash,
                                commit.data.sha.display_short().into(),
                                None,
                            ))
                        })
                        .into_any_element(),
                ]
            })
            .collect()
    }

    /// The invisible strip on the left edge of a column, which resizes it.
    fn render_column_divider(
        &self,
        commit_index: usize,
        column: LogColumn,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .id(("git-log-column-divider", commit_index * 3 + column.index()))
            .debug_selector(|| format!("git-log-column-divider-{commit_index}-{column:?}"))
            .absolute()
            .top_0()
            .left(spec_rems(-4.))
            .w(spec_rems(8.))
            .h_full()
            .cursor_col_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if event.click_count == 2 {
                        this.reset_column_width(column, cx);
                        return;
                    }
                    let widths =
                        LogColumn::ALL.map(|column| this.view_options.column_width(column));
                    this.column_drag = Some(ColumnDrag {
                        column,
                        start_x: event.position.x,
                        widths,
                    });
                }),
            )
            .on_click(|_, _, cx| cx.stop_propagation())
            .on_drag(DraggedColumnDivider, |_, _, _, cx| cx.new(|_| gpui::Empty))
    }

    fn drag_column(&mut self, pointer_x: Pixels, window: &Window, cx: &mut Context<Self>) {
        let Some(drag) = self.column_drag else {
            return;
        };
        let distance = (pointer_x - drag.start_x) / spec_rems(1.).to_pixels(window.rem_size());
        let resized = resized_columns(
            drag.widths,
            self.view_options.shown_columns(),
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
                                ("Show", SHOW_OPTIONS),
                                ("Columns", COLUMN_OPTIONS),
                                ("Highlight", HIGHLIGHT_OPTIONS),
                            ] {
                                menu = menu.header(header);
                                for (label, option) in options {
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
        let all = [true; 3];
        // The message gives the first column its room, and takes it back.
        assert_eq!(
            resized_columns(widths, all, LogColumn::Author, -20.),
            [150, 140, 72]
        );
        assert_eq!(
            resized_columns(widths, all, LogColumn::Date, 20.),
            [150, 120, 72]
        );
        assert_eq!(
            resized_columns(widths, all, LogColumn::Date, -200.),
            [40, 230, 72]
        );
        assert_eq!(
            resized_columns(widths, [false, true, true], LogColumn::Date, 10.),
            [130, 130, 72]
        );
        assert_eq!(
            resized_columns(widths, [true, false, true], LogColumn::Hash, 10.),
            [140, 140, 62]
        );
        assert_eq!(
            resized_columns(widths, all, LogColumn::Author, -5000.),
            [800, 140, 72]
        );
        assert_eq!(
            resized_columns(widths, all, LogColumn::Author, 5000.),
            [40, 140, 72]
        );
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

    #[test]
    fn lanes_have_the_colours_of_the_reference() {
        // Calculated with `laneColor` of OpenIDEA.
        let expected_colors = [
            (0, [116., 153., 61.]),
            (1, [61., 138., 153.]),
            (2, [87., 61., 153.]),
            (3, [61., 84., 153.]),
            (4, [61., 153., 130.]),
            (5, [116., 61., 153.]),
            (6, [61., 61., 153.]),
            (7, [61., 153., 61.]),
            (8, [74., 153., 61.]),
        ];
        for (color_idx, expected) in expected_colors {
            let color = gpui::Rgba::from(lane_color(color_idx));
            let channels = [color.r, color.g, color.b].map(|channel| (channel * 255.).round());
            for (channel, expected) in channels.into_iter().zip(expected) {
                assert!(
                    (channel - expected).abs() <= 1.,
                    "{color_idx}: {channels:?}"
                );
            }
        }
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
        let mut data = GraphData::new(LANE_COLOR_COUNT).tracking_head_branch();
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

    /// Prints what the layout costs with a long history.
    #[test]
    #[ignore]
    fn measure_the_rows_of_a_long_history() {
        const COUNT: u32 = 100_000;
        let history = (0..COUNT)
            .map(|index| {
                let number = COUNT - index;
                let parents = match number {
                    0 | 1 => Vec::new(),
                    _ if number.is_multiple_of(5) => vec![number - 1, number - 4],
                    _ => vec![number - 1],
                };
                (number, parents)
            })
            .collect::<Vec<_>>();
        let edges = history
            .iter()
            .map(|(number, parents)| (*number, parents.as_slice(), ""))
            .collect::<Vec<_>>();
        let mut edges = edges;
        edges[0].2 = "HEAD -> main";
        let commits = commits(&edges);
        let load = |mut data: GraphData| {
            let started = Instant::now();
            data.add_commits(&commits);
            println!("adding {COUNT} commits: {:?}", started.elapsed());
            data
        };
        load(GraphData::new(8));
        let data = load(GraphData::new(LANE_COLOR_COUNT).tracking_head_branch());
        for start in [0, COUNT as usize / 2, COUNT as usize - 40] {
            let started = Instant::now();
            for _ in 0..100 {
                std::hint::black_box(row_graphs(&data, start..start + 40));
            }
            println!("40 rows from {start}: {:?}", started.elapsed() / 100);
        }
    }
}
