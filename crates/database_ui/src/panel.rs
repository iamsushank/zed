//! The Database tool window: the tree of the data sources.

use crate::{
    Disconnect, NewDataSource, OpenConsole, Refresh, ToggleFocus, confirm,
    console::Console,
    operations::Operations,
    show_error, show_not_trusted,
    source_dialog::SourceDialog,
    store::{DatabaseStore, DatabaseStoreEvent, Load, SourceEntry, SourceKey, can_rename},
};
use collections::HashSet;
use database::{
    ColumnInfo, DbDriver, DbKeyKind, DbObject, DbObjectKind, DbTableKind, ForeignKey, IndexInfo,
    TableDetails,
};
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, ClipboardItem, DismissEvent, Entity, EventEmitter,
    FocusHandle, Focusable, MouseDownEvent, Pixels, Point, ScrollStrategy, Subscription,
    UniformListScrollHandle, WeakEntity, Window, anchored, deferred, uniform_list,
};
use std::ops::Range;
use ui::{
    ContextMenu, ContextMenuEntry, Disclosure, ListItem, ListItemSpacing, Tooltip, prelude::*,
};
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{
        DockPosition, Panel, PanelEvent, tool_window_actions, tool_window_empty_link,
        tool_window_empty_links, tool_window_empty_state, tool_window_header, tool_window_title,
    },
};

const DEFAULT_WIDTH: f32 = 300.;
const INDENT_STEP: f32 = 12.;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Folder {
    Tables,
    Views,
    Routines,
    Sequences,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Part {
    Columns,
    Keys,
    ForeignKeys,
    Indexes,
    Triggers,
}

/// What a row of the tree stands for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Node {
    Source,
    Schema(String),
    Folder(String, Folder),
    Table(String, String),
    Part(String, String, Part),
    /// Something without children, by its place and name.
    Leaf(Box<Node>, String),
    /// A line that says what happened below another row.
    Message(Box<Node>),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct NodeId {
    pub source: SourceKey,
    pub node: Node,
}

#[derive(Clone, Debug)]
pub(crate) struct Row {
    pub id: NodeId,
    pub depth: usize,
    pub icon: IconName,
    pub icon_color: Color,
    pub label: SharedString,
    pub detail: SharedString,
    pub label_color: Color,
    /// `None` for what cannot be opened.
    pub is_expanded: Option<bool>,
    /// The schema and the object, for the menus.
    pub object: Option<(String, DbObject)>,
}

pub struct DatabasePanel {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    store: Entity<DatabaseStore>,
    is_active: bool,
    expanded: HashSet<NodeId>,
    selection: Option<NodeId>,
    rows: Vec<Row>,
    scroll_handle: UniformListScrollHandle,
    context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    _subscriptions: Vec<Subscription>,
}

/// Adds the rows of one data source.
struct RowBuilder<'a> {
    entry: &'a SourceEntry,
    expanded: &'a HashSet<NodeId>,
    rows: &'a mut Vec<Row>,
}

impl RowBuilder<'_> {
    fn id(&self, node: Node) -> NodeId {
        NodeId {
            source: self.entry.key.clone(),
            node,
        }
    }

    /// Adds a row that can be opened, and gives whether it is.
    fn branch(
        &mut self,
        node: Node,
        depth: usize,
        icon: IconName,
        label: impl Into<SharedString>,
        detail: impl Into<SharedString>,
        object: Option<(String, DbObject)>,
    ) -> bool {
        let id = self.id(node);
        let is_expanded = self.expanded.contains(&id);
        self.rows.push(Row {
            id,
            depth,
            icon,
            icon_color: Color::Muted,
            label: label.into(),
            detail: detail.into(),
            label_color: Color::Default,
            is_expanded: Some(is_expanded),
            object,
        });
        is_expanded
    }

    fn leaf(
        &mut self,
        parent: &Node,
        depth: usize,
        icon: IconName,
        label: &str,
        detail: String,
        object: Option<(String, DbObject)>,
    ) {
        let id = self.id(Node::Leaf(
            Box::new(parent.clone()),
            // Overloads of a routine have the same name.
            format!("{label}{detail}"),
        ));
        self.rows.push(Row {
            id,
            depth,
            icon,
            icon_color: Color::Muted,
            label: label.to_owned().into(),
            detail: detail.into(),
            label_color: Color::Default,
            is_expanded: None,
            object,
        });
    }

    fn message(&mut self, parent: &Node, depth: usize, text: &str, is_error: bool) {
        let id = self.id(Node::Message(Box::new(parent.clone())));
        let color = if is_error { Color::Error } else { Color::Muted };
        self.rows.push(Row {
            id,
            depth,
            icon: if is_error {
                IconName::Warning
            } else {
                IconName::LoadCircle
            },
            icon_color: color,
            // A row has one line; the tooltip shows the rest.
            label: text.to_owned().into(),
            detail: SharedString::default(),
            label_color: color,
            is_expanded: None,
            object: None,
        });
    }

    /// The value, or `None` after a line that says why it is not there.
    fn loaded<'a, T>(
        &mut self,
        parent: &Node,
        depth: usize,
        load: Option<&'a Load<T>>,
    ) -> Option<&'a T> {
        match load {
            Some(Load::Loaded(value)) => return Some(value),
            Some(Load::Failed(error)) => self.message(parent, depth, error, true),
            Some(Load::Loading) | None => self.message(parent, depth, "Loading…", false),
        }
        None
    }

    fn add_source(&mut self, cx: &App) {
        let entry = self.entry;
        let connection = entry.connection.read(cx);
        let list = entry.schemas.as_ref().and_then(Load::loaded);
        let mut detail = match list {
            Some(list) => list.server.version.clone(),
            None => entry.source.address(),
        };
        if entry.source.read_only {
            detail = format!("read-only · {detail}");
        }
        if entry.key.folder.is_some() {
            detail = format!("project · {detail}");
        }
        let is_expanded = self.branch(
            Node::Source,
            0,
            IconName::Database,
            entry.source.name.clone(),
            detail,
            None,
        );
        if connection.is_open()
            && let Some(row) = self.rows.last_mut()
        {
            row.icon_color = Color::Success;
        }
        if !is_expanded {
            return;
        }
        let Some(list) = self.loaded(&Node::Source, 1, entry.schemas.as_ref()) else {
            return;
        };
        if list.names.is_empty() {
            self.message(&Node::Source, 1, "No schemas", false);
        }
        for schema in &list.names {
            self.add_schema(schema, list.current.as_ref() == Some(schema));
        }
    }

    fn add_schema(&mut self, schema: &str, is_current: bool) {
        let entry = self.entry;
        let node = Node::Schema(schema.to_owned());
        let detail = if is_current { "default" } else { "" };
        if !self.branch(
            node.clone(),
            1,
            IconName::Folder,
            schema.to_owned(),
            detail,
            None,
        ) {
            return;
        }
        let Some(contents) = self.loaded(&node, 2, entry.contents.get(schema)) else {
            return;
        };
        let is_view = |kind: DbTableKind| kind != DbTableKind::Table;
        for (folder, label, wants_views) in [
            (Folder::Tables, "Tables", false),
            (Folder::Views, "Views", true),
        ] {
            let tables: Vec<_> = contents
                .tables
                .iter()
                .filter(|table| is_view(table.kind) == wants_views)
                .collect();
            if (tables.is_empty() && wants_views)
                || !self.add_folder(schema, folder, label, tables.len())
            {
                continue;
            }
            for table in tables {
                let object = DbObject::Table {
                    name: table.name.clone(),
                    kind: table.kind,
                };
                let icon = if wants_views {
                    IconName::Eye
                } else {
                    IconName::Table
                };
                let table_node = Node::Table(schema.to_owned(), table.name.clone());
                if self.branch(
                    table_node.clone(),
                    3,
                    icon,
                    table.name.clone(),
                    table.comment.clone().unwrap_or_default(),
                    Some((schema.to_owned(), object)),
                ) {
                    let details = entry.details.get(&(schema.to_owned(), table.name.clone()));
                    if let Some(details) = self.loaded(&table_node, 4, details) {
                        self.add_table(schema, &table.name, details);
                    }
                }
            }
        }
        let routines = &contents.objects.routines;
        if !routines.is_empty()
            && self.add_folder(schema, Folder::Routines, "Routines", routines.len())
        {
            let parent = Node::Folder(schema.to_owned(), Folder::Routines);
            for routine in routines {
                let returns = routine
                    .returns
                    .as_ref()
                    .map(|returns| format!(": {returns}"))
                    .unwrap_or_default();
                let object = DbObject::Other {
                    name: routine.name.clone(),
                    kind: routine.kind,
                    arguments: routine.arguments.clone(),
                };
                self.leaf(
                    &parent,
                    3,
                    IconName::Code,
                    &routine.name,
                    format!("({}){returns}", routine.arguments),
                    Some((schema.to_owned(), object)),
                );
            }
        }
        let sequences = &contents.objects.sequences;
        if !sequences.is_empty()
            && self.add_folder(schema, Folder::Sequences, "Sequences", sequences.len())
        {
            let parent = Node::Folder(schema.to_owned(), Folder::Sequences);
            for sequence in sequences {
                let object = DbObject::Other {
                    name: sequence.name.clone(),
                    kind: DbObjectKind::Sequence,
                    arguments: String::new(),
                };
                self.leaf(
                    &parent,
                    3,
                    IconName::Hash,
                    &sequence.name,
                    sequence.data_type.clone(),
                    Some((schema.to_owned(), object)),
                );
            }
        }
    }

    fn add_folder(
        &mut self,
        schema: &str,
        folder: Folder,
        label: &'static str,
        count: usize,
    ) -> bool {
        self.branch(
            Node::Folder(schema.to_owned(), folder),
            2,
            IconName::Folder,
            label,
            count.to_string(),
            None,
        )
    }

    fn add_part(
        &mut self,
        schema: &str,
        table: &str,
        part: Part,
        label: &'static str,
        count: usize,
    ) -> Option<Node> {
        if count == 0 {
            return None;
        }
        let node = Node::Part(schema.to_owned(), table.to_owned(), part);
        self.branch(
            node.clone(),
            4,
            IconName::Folder,
            label,
            count.to_string(),
            None,
        )
        .then_some(node)
    }

    fn add_table(&mut self, schema: &str, table: &str, details: &TableDetails) {
        if let Some(parent) = self.add_part(
            schema,
            table,
            Part::Columns,
            "Columns",
            details.columns.len(),
        ) {
            for column in &details.columns {
                let icon = if column.primary_key {
                    IconName::Lock
                } else {
                    IconName::Dash
                };
                self.leaf(&parent, 5, icon, &column.name, column_detail(column), None);
            }
        }
        let (keys, indexes): (Vec<_>, Vec<_>) = details
            .indexes
            .iter()
            .partition(|index| index.key.is_some());
        if let Some(parent) = self.add_part(schema, table, Part::Keys, "Keys", keys.len()) {
            for key in keys {
                self.leaf(
                    &parent,
                    5,
                    IconName::Lock,
                    &key.name,
                    index_detail(key),
                    None,
                );
            }
        }
        if let Some(parent) = self.add_part(
            schema,
            table,
            Part::ForeignKeys,
            "Foreign Keys",
            details.foreign_keys.len(),
        ) {
            for key in &details.foreign_keys {
                let (label, detail) = foreign_key_texts(key);
                self.leaf(&parent, 5, IconName::Link, &label, detail, None);
            }
        }
        if let Some(parent) = self.add_part(schema, table, Part::Indexes, "Indexes", indexes.len())
        {
            for index in indexes {
                let object = DbObject::Index {
                    table: table.to_owned(),
                    name: index.name.clone(),
                };
                self.leaf(
                    &parent,
                    5,
                    IconName::ListTree,
                    &index.name,
                    index_detail(index),
                    Some((schema.to_owned(), object)),
                );
            }
        }
        if let Some(parent) = self.add_part(
            schema,
            table,
            Part::Triggers,
            "Triggers",
            details.triggers.len(),
        ) {
            for trigger in &details.triggers {
                let object = DbObject::Trigger {
                    table: table.to_owned(),
                    name: trigger.name.clone(),
                };
                self.leaf(
                    &parent,
                    5,
                    IconName::Code,
                    &trigger.name,
                    format!("{} {}", trigger.timing, trigger.events),
                    Some((schema.to_owned(), object)),
                );
            }
        }
    }
}

fn column_detail(column: &ColumnInfo) -> String {
    let mut detail = column.data_type.clone();
    if !column.nullable {
        detail.push_str(" not null");
    }
    if let Some(default) = &column.default {
        detail.push_str(&format!(" = {default}"));
    }
    if let Some(comment) = &column.comment {
        detail.push_str(&format!(" · {comment}"));
    }
    detail
}

fn index_detail(index: &IndexInfo) -> String {
    let columns = index.columns.join(", ");
    match index.key {
        Some(DbKeyKind::Primary) => format!("({columns}) primary key"),
        _ if index.unique => format!("({columns}) unique"),
        _ => format!("({columns})"),
    }
}

fn foreign_key_texts(key: &ForeignKey) -> (String, String) {
    let table = if key.ref_schema == key.schema {
        key.ref_table.clone()
    } else {
        format!("{}.{}", key.ref_schema, key.ref_table)
    };
    let columns = key.ref_columns.join(", ");
    (
        format!("({})", key.columns.join(", ")),
        format!("→ {table} ({columns})"),
    )
}

struct ObjectMenuState {
    driver: DbDriver,
    is_read_only: bool,
}

fn object_menu(
    mut menu: ContextMenu,
    operations: Operations,
    schema: String,
    object: DbObject,
    state: ObjectMenuState,
) -> ContextMenu {
    let entry =
        |label: &'static str,
         is_enabled: bool,
         handler: fn(&Operations, String, DbObject, &mut Window, &mut App)| {
            let operations = operations.clone();
            let schema = schema.clone();
            let object = object.clone();
            ContextMenuEntry::new(label)
                .disabled(!is_enabled)
                .handler(move |window, cx| {
                    handler(&operations, schema.clone(), object.clone(), window, cx)
                })
        };
    let can_change = !state.is_read_only;
    let table_kind = match &object {
        DbObject::Table { kind, .. } => Some(*kind),
        _ => None,
    };
    if table_kind.is_some() {
        menu = menu.item(entry(
            "Open Data",
            true,
            |operations, schema, object, window, cx| {
                if let DbObject::Table { name, kind } = object {
                    operations.open_table(&schema, &name, kind, window, cx);
                }
            },
        ));
    }
    menu = menu
        .item(entry(
            "Show DDL",
            true,
            |operations, schema, object, window, cx| {
                operations.show_ddl(schema, object, window, cx)
            },
        ))
        .separator();
    if table_kind.is_some() {
        menu = menu.item(entry(
            "Rename…",
            can_change && can_rename(state.driver, &object),
            |operations, schema, object, window, cx| {
                operations.rename_dialog(schema, object, window, cx)
            },
        ));
    }
    if table_kind == Some(DbTableKind::Table) {
        menu = menu.item(entry(
            "Truncate…",
            can_change,
            |operations, schema, object, window, cx| {
                operations.truncate(schema, object.name().to_owned(), window, cx)
            },
        ));
    }
    menu.item(entry(
        "Drop…",
        can_change,
        |operations, schema, object, window, cx| operations.drop_object(schema, object, window, cx),
    ))
    .separator()
}

impl DatabasePanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> anyhow::Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, window, cx| {
            Self::new(workspace, window, cx)
        })
    }

    pub fn new(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let store = DatabaseStore::for_project(&workspace.project().clone(), cx);
        let workspace = cx.weak_entity();
        cx.new(|cx| Self {
            focus_handle: cx.focus_handle(),
            workspace,
            _subscriptions: vec![
                cx.observe(&store, |this: &mut Self, _, cx| this.update_rows(cx)),
                cx.subscribe_in(&store, window, Self::on_store_event),
            ],
            store,
            is_active: false,
            expanded: HashSet::default(),
            selection: None,
            rows: Vec::new(),
            scroll_handle: UniformListScrollHandle::new(),
            context_menu: None,
        })
    }

    fn on_store_event(
        &mut self,
        _: &Entity<DatabaseStore>,
        event: &DatabaseStoreEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            DatabaseStoreEvent::Closed(source) => {
                self.expanded.retain(|id| id.source != *source);
                self.update_rows(cx);
            }
            DatabaseStoreEvent::NotTrusted => show_not_trusted(&self.workspace, cx),
        }
    }

    fn update_rows(&mut self, cx: &mut Context<Self>) {
        let mut rows = Vec::new();
        for entry in self.store.read(cx).entries() {
            RowBuilder {
                entry,
                expanded: &self.expanded,
                rows: &mut rows,
            }
            .add_source(cx);
        }
        self.rows = rows;
        if self.selected_index().is_none() {
            self.selection = None;
        }
        cx.notify();
    }

    fn selected_index(&self) -> Option<usize> {
        let selection = self.selection.as_ref()?;
        self.rows.iter().position(|row| row.id == *selection)
    }

    fn selected_row(&self) -> Option<&Row> {
        self.rows.get(self.selected_index()?)
    }

    fn selected_source(&self) -> Option<SourceKey> {
        self.selection.as_ref().map(|id| id.source.clone())
    }

    pub(crate) fn set_expanded(&mut self, id: NodeId, is_expanded: bool, cx: &mut Context<Self>) {
        if !is_expanded {
            self.expanded.remove(&id);
            self.update_rows(cx);
            return;
        }
        let NodeId { source, node } = id.clone();
        self.expanded.insert(id);
        // The first folder has what one looks for most of the time.
        match &node {
            Node::Schema(schema) => {
                self.expanded.insert(NodeId {
                    source: source.clone(),
                    node: Node::Folder(schema.clone(), Folder::Tables),
                });
            }
            Node::Table(schema, table) => {
                self.expanded.insert(NodeId {
                    source: source.clone(),
                    node: Node::Part(schema.clone(), table.clone(), Part::Columns),
                });
            }
            _ => {}
        }
        self.store.update(cx, |store, cx| match &node {
            Node::Source => store.open(&source, cx),
            Node::Schema(schema) => store.open_schema(&source, schema, cx),
            Node::Table(schema, table) => store.open_table(&source, schema, table, cx),
            _ => {}
        });
        self.update_rows(cx);
    }

    fn toggle(&mut self, id: NodeId, cx: &mut Context<Self>) {
        let is_expanded = self.expanded.contains(&id);
        self.set_expanded(id, !is_expanded, cx);
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.get(index) {
            self.selection = Some(row.id.clone());
            self.scroll_handle
                .scroll_to_item(index, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn select_next(&mut self, _: &menu::SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        let index = self.selected_index().map_or(0, |index| index + 1);
        self.select(index, cx);
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = self.selected_index().unwrap_or(1).saturating_sub(1);
        self.select(index, cx);
    }

    fn select_first(&mut self, _: &menu::SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.select(0, cx);
    }

    fn select_last(&mut self, _: &menu::SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        self.select(self.rows.len().saturating_sub(1), cx);
    }

    fn select_child(&mut self, _: &menu::SelectChild, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.selected_row() else {
            return;
        };
        match row.is_expanded {
            Some(false) => self.set_expanded(row.id.clone(), true, cx),
            Some(true) => self.select_next(&menu::SelectNext, window, cx),
            None => {}
        }
    }

    fn select_parent(&mut self, _: &menu::SelectParent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.selected_index() else {
            return;
        };
        let Some(row) = self.rows.get(index) else {
            return;
        };
        if row.is_expanded == Some(true) {
            self.set_expanded(row.id.clone(), false, cx);
            return;
        }
        let depth = row.depth;
        let parent = self
            .rows
            .iter()
            .take(index)
            .rposition(|other| other.depth < depth);
        if let Some(parent) = parent {
            self.select(parent, cx);
        }
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.selected_row() {
            self.open(row.clone(), window, cx);
        }
    }

    fn operations(&self, source: SourceKey) -> Operations {
        Operations {
            workspace: self.workspace.clone(),
            store: self.store.clone(),
            source,
        }
    }

    /// Opens the rows of a table or view, the definition of another object, or the row itself.
    fn open(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let operations = self.operations(row.id.source.clone());
        match row.object {
            Some((schema, DbObject::Table { name, kind })) => {
                operations.open_table(&schema, &name, kind, window, cx)
            }
            Some((schema, object)) => operations.show_ddl(schema, object, window, cx),
            None if row.is_expanded.is_some() => self.toggle(row.id, cx),
            None => {}
        }
    }

    fn open_console(&mut self, _: &OpenConsole, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(source) = self.selected_source() {
            self.operations(source).open_console(window, cx);
        }
    }

    fn refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        let source = self.selected_source();
        self.store.update(cx, |store, cx| {
            store.reload(cx).detach();
            // A source that is not open has nothing to read again, and must not connect.
            if let Some(source) = source
                && store
                    .entry(&source)
                    .is_some_and(|entry| entry.schemas.is_some())
            {
                store.refresh(&source, None, cx);
            }
        });
    }

    fn disconnect(&mut self, _: &Disconnect, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.selected_source() else {
            return;
        };
        if !self.has_open_transaction(&source, cx) {
            self.store
                .update(cx, |store, cx| store.disconnect(&source, cx));
            return;
        }
        let name = self
            .store
            .read(cx)
            .entry(&source)
            .map(|entry| entry.source.name.clone())
            .unwrap_or_default();
        let store = self.store.clone();
        cx.spawn_in(window, async move |_, cx| {
            let is_confirmed = confirm(
                &format!("Disconnect from “{name}”?"),
                "A console has an open transaction. Its changes that were not committed are lost.",
                "Disconnect",
                cx,
            )
            .await;
            if is_confirmed {
                store.update(cx, |store, cx| store.disconnect(&source, cx));
            }
        })
        .detach();
    }

    fn has_open_transaction(&self, source: &SourceKey, cx: &App) -> bool {
        self.workspace.upgrade().is_some_and(|workspace| {
            workspace
                .read(cx)
                .items_of_type::<Console>(cx)
                .any(|console| {
                    let connection = console.read(cx).connection().read(cx);
                    connection.source() == source && connection.is_in_transaction()
                })
        })
    }

    fn new_source(&mut self, _: &NewDataSource, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_source(None, window, cx);
    }

    fn edit_source(
        &mut self,
        source: Option<SourceKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace
            .update(cx, |workspace, cx| {
                SourceDialog::open(workspace, source, window, cx);
            })
            .log_err();
    }

    pub(crate) fn remove_source(
        &mut self,
        source: SourceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self
            .store
            .read(cx)
            .entry(&source)
            .map(|entry| entry.source.name.clone())
        else {
            return;
        };
        let store = self.store.clone();
        let workspace = self.workspace.clone();
        let detail = if self.has_open_transaction(&source, cx) {
            "Its settings, its saved password and its history are removed. A console has an open transaction, whose changes are lost."
        } else {
            "Its settings, its saved password and its history are removed. Nothing changes in the database."
        };
        cx.spawn_in(window, async move |_, cx| {
            let is_confirmed = confirm(
                &format!("Remove the data source “{name}”?"),
                detail,
                "Remove",
                cx,
            )
            .await;
            if is_confirmed {
                let result = store
                    .update(cx, |store, cx| store.remove(&source, cx))
                    .await;
                show_error(&workspace, "Cannot remove the data source", result, cx);
            }
        })
        .detach();
    }

    fn deploy_context_menu(
        &mut self,
        index: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select(index, cx);
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        let menu = self.context_menu_for(row, window, cx);
        window.focus(&menu.focus_handle(cx), cx);
        let subscription = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.context_menu = None;
            cx.notify();
        });
        self.context_menu = Some((menu, position, subscription));
        cx.notify();
    }

    fn context_menu_for(
        &self,
        row: Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ContextMenu> {
        let panel = cx.weak_entity();
        let source = row.id.source.clone();
        let is_open =
            self.store.read(cx).entry(&source).is_some_and(|entry| {
                entry.schemas.is_some() || entry.connection.read(cx).is_open()
            });
        let operations = self.operations(source.clone());
        let known = self
            .store
            .read(cx)
            .entry(&source)
            .map(|entry| &entry.source);
        let driver = known.map(|source| source.driver);
        let is_read_only = known.is_none_or(|source| source.read_only);
        let entry = move |label: &'static str,
                          is_enabled: bool,
                          handler: Box<
            dyn Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        >| {
            let panel = panel.clone();
            ContextMenuEntry::new(label)
                .disabled(!is_enabled)
                .handler(move |window, cx| {
                    panel
                        .update(cx, |panel, cx| handler(panel, window, cx))
                        .log_err();
                })
        };
        let focus_handle = self.focus_handle.clone();
        ContextMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu.context(focus_handle);
            match &row.id.node {
                Node::Source => {
                    menu = menu
                        .item(entry(
                            "Open Console",
                            true,
                            Box::new(|this, window, cx| {
                                this.open_console(&OpenConsole, window, cx)
                            }),
                        ))
                        .separator()
                        .item(entry(
                            "Refresh",
                            is_open,
                            Box::new(|this, window, cx| this.refresh(&Refresh, window, cx)),
                        ))
                        .item(entry(
                            "Disconnect",
                            is_open,
                            Box::new(|this, window, cx| this.disconnect(&Disconnect, window, cx)),
                        ))
                        .separator()
                        .item(entry(
                            "Edit Data Source…",
                            true,
                            Box::new({
                                let source = source.clone();
                                move |this, window, cx| {
                                    this.edit_source(Some(source.clone()), window, cx)
                                }
                            }),
                        ))
                        .item(entry(
                            "New Data Source…",
                            true,
                            Box::new(|this, window, cx| this.edit_source(None, window, cx)),
                        ))
                        .separator()
                        .item(entry(
                            "Remove Data Source…",
                            true,
                            Box::new(move |this, window, cx| {
                                this.remove_source(source.clone(), window, cx)
                            }),
                        ));
                }
                Node::Schema(schema) => {
                    let schema = schema.clone();
                    menu = menu.item(entry(
                        "Refresh",
                        true,
                        Box::new(move |this, _, cx| {
                            this.store.update(cx, |store, cx| {
                                store.refresh(&source, Some(&schema), cx);
                            });
                        }),
                    ));
                }
                Node::Folder(..)
                | Node::Table(..)
                | Node::Part(..)
                | Node::Leaf(..)
                | Node::Message(_) => {}
            }
            if let (Some((schema, object)), Some(driver)) = (row.object.clone(), driver) {
                menu = object_menu(
                    menu,
                    operations,
                    schema,
                    object,
                    ObjectMenuState {
                        driver,
                        is_read_only,
                    },
                );
            }
            let label = row.label.to_string();
            menu.entry("Copy Name", None, move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(label.clone()))
            })
        })
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let row = self.rows.get(index)?.clone();
        let is_selected = self.selection.as_ref() == Some(&row.id);
        let selector = format!("database-row-{}", row.label);
        let id = row.id.clone();
        let is_message = matches!(id.node, Node::Message(_));
        let tooltip = if row.detail.is_empty() {
            row.label.clone()
        } else {
            format!("{} {}", row.label, row.detail).into()
        };
        let item = ListItem::new(("database-row", index))
            .inset(true)
            .spacing(ListItemSpacing::Dense)
            .height(spec_rems(24.))
            .toggle_state(is_selected)
            .start_slot(
                h_flex()
                    .gap_1()
                    .map(|this| match row.is_expanded {
                        Some(is_expanded) => this.child(
                            Disclosure::new(("database-toggle", index), is_expanded).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle(id.clone(), cx);
                                }),
                            ),
                        ),
                        None => this.child(div().w(px(16.))),
                    })
                    .child(
                        Icon::new(row.icon)
                            .size(IconSize::Medium)
                            .color(row.icon_color),
                    ),
            )
            .child(
                h_flex()
                    .min_w_0()
                    .gap_1p5()
                    .child(
                        Label::new(row.label.clone())
                            .single_line()
                            .color(row.label_color)
                            .when(is_message, |label| label.size(LabelSize::Small)),
                    )
                    .child(
                        Label::new(row.detail.clone())
                            .color(Color::Muted)
                            .single_line()
                            .truncate(),
                    ),
            )
            .tooltip(Tooltip::text(tooltip))
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    this.focus_handle.focus(window, cx);
                    this.select(index, cx);
                    if event.click_count() == 2 {
                        this.open(row.clone(), window, cx);
                    }
                }),
            )
            .on_secondary_mouse_down(cx.listener(
                move |this, event: &MouseDownEvent, window, cx| {
                    this.deploy_context_menu(index, event.position, window, cx);
                    cx.stop_propagation();
                },
            ));
        let depth = self.rows.get(index).map_or(0, |row| row.depth);
        Some(
            div()
                .debug_selector(move || selector)
                .w_full()
                .min_w_0()
                .pl(px(INDENT_STEP * depth as f32))
                .child(item)
                .into_any_element(),
        )
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        range
            .filter_map(|index| self.render_row(index, cx))
            .collect()
    }

    fn render_header(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_source = self.selection.is_some();
        tool_window_header()
            .child(tool_window_title("Data Sources"))
            .child(
                tool_window_actions(self.focus_handle.contains_focused(window, cx))
                    .child(
                        IconButton::new("database-new", IconName::Plus)
                            .icon_size(IconSize::Medium)
                            .aria_label("New Data Source")
                            .tooltip(Tooltip::text("New Data Source"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.edit_source(None, window, cx)
                            })),
                    )
                    .child(
                        IconButton::new("database-console", IconName::Terminal)
                            .icon_size(IconSize::Medium)
                            .aria_label("Open Console")
                            .disabled(!has_source)
                            .tooltip(Tooltip::text("Open Console"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_console(&OpenConsole, window, cx)
                            })),
                    )
                    .child(
                        IconButton::new("database-refresh", IconName::RotateCw)
                            .icon_size(IconSize::Medium)
                            .aria_label("Refresh")
                            .tooltip(Tooltip::text("Refresh"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.refresh(&Refresh, window, cx)
                            })),
                    )
                    .child(
                        IconButton::new("database-disconnect", IconName::Disconnected)
                            .icon_size(IconSize::Medium)
                            .aria_label("Disconnect")
                            .disabled(!has_source)
                            .tooltip(Tooltip::text("Disconnect"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.disconnect(&Disconnect, window, cx)
                            })),
                    ),
            )
    }

    fn render_empty(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.read(cx);
        let unsupported = store.unsupported_reason(cx);
        let is_loaded = store.is_loaded();
        match unsupported {
            Some(reason) => tool_window_empty_state(reason),
            None if is_loaded => tool_window_empty_state("No data sources").child(
                tool_window_empty_links().child(
                    tool_window_empty_link("database-add-first", "New Data Source…", None, cx)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.edit_source(None, window, cx)),
                        ),
                ),
            ),
            None => div(),
        }
    }

    #[cfg(test)]
    pub(crate) fn rows_for_test(&self) -> Vec<String> {
        self.rows
            .iter()
            .map(|row| {
                format!("{}{} {}", "  ".repeat(row.depth), row.label, row.detail)
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn row_for_test(&self, label: &str) -> Row {
        self.rows
            .iter()
            .find(|row| row.label == label)
            .unwrap_or_else(|| panic!("no row {label}: {:?}", self.rows_for_test()))
            .clone()
    }

    #[cfg(test)]
    pub(crate) fn connection_for_test(&self, cx: &App) -> Entity<crate::connection::Connection> {
        self.store.read(cx).entries()[0].connection.clone()
    }
}

impl EventEmitter<PanelEvent> for DatabasePanel {}

impl Focusable for DatabasePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for DatabasePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let error = self.store.read(cx).error().map(str::to_owned);
        let count = self.rows.len();
        v_flex()
            .id("database-panel")
            .debug_selector(|| "database-panel".into())
            .key_context("DatabasePanel menu")
            .track_focus(&self.focus_handle)
            .size_full()
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::select_child))
            .on_action(cx.listener(Self::select_parent))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::refresh))
            .on_action(cx.listener(Self::disconnect))
            .on_action(cx.listener(Self::new_source))
            .on_action(cx.listener(Self::open_console))
            .child(self.render_header(window, cx))
            .children(error.map(|error| {
                div()
                    .px_2()
                    .child(Label::new(error).size(LabelSize::Small).color(Color::Error))
            }))
            .map(|this| {
                if count == 0 {
                    this.child(self.render_empty(cx))
                } else {
                    this.child(
                        uniform_list("database-tree", count, cx.processor(Self::render_rows))
                            .track_scroll(&self.scroll_handle)
                            .size_full(),
                    )
                }
            })
            .children(self.context_menu.as_ref().map(|(menu, position, _)| {
                deferred(
                    anchored()
                        .position(*position)
                        .anchor(gpui::Anchor::TopLeft)
                        .child(menu.clone()),
                )
                .with_priority(1)
            }))
    }
}

impl Panel for DatabasePanel {
    fn persistent_name() -> &'static str {
        "DatabasePanel"
    }

    fn panel_key() -> &'static str {
        "database_panel"
    }

    fn tool_window() -> workspace::dock::ToolWindow {
        workspace::dock::ToolWindow::new("Database", IconName::Database, 20.).on_use()
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Right
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position == DockPosition::Right
    }

    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(DEFAULT_WIDTH)
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if active && !self.is_active {
            // Reads two small files; nothing connects.
            self.store.update(cx, |store, cx| store.load_once(cx));
        }
        self.is_active = active;
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::Database)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Database")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        19
    }
}
