//! The data sources of a project, and what was read of them for the tree.

use crate::connection::{Connection, Target, Work, run_apart};
use anyhow::{Context as _, Result, anyhow, bail};
use collections::HashMap;
use credentials_provider::CredentialsProvider;
use database::{
    CancellationToken, DataSource, DbDriver, DbObject, DbObjectKind, DbTableKind, Limits,
    SchemaObjects, ServerInfo, Session, TableDetails, TableInfo,
    completion::{KnownNames, KnownSchema, KnownTable},
    history::{HistoryEntry, HistoryStore},
    source::{self, SOURCES_FILE},
    sql,
};
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, EventEmitter, Global, Task, WeakEntity,
};
use gpui_tokio::Tokio;
use project::{Project, WorktreeId, trusted_worktrees::TrustedWorktrees};
use sha2::{Digest as _, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use util::ResultExt as _;

/// A data source: its id, and where it is stored.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SourceKey {
    /// The folder of the project that has it in its files; `None` for the sources of the user.
    pub folder: Option<PathBuf>,
    pub id: String,
}

#[derive(Clone, Debug)]
pub enum DatabaseStoreEvent {
    /// The connections of this source have to be closed: the user said so, or it was changed.
    Closed(SourceKey),
    /// The user has not trusted the project.
    NotTrusted,
}

/// Something of the tree that is read when it is opened.
pub enum Load<T> {
    Loading,
    Loaded(T),
    Failed(String),
}

impl<T> Load<T> {
    pub fn loaded(&self) -> Option<&T> {
        match self {
            Self::Loaded(value) => Some(value),
            Self::Loading | Self::Failed(_) => None,
        }
    }
}

pub struct SchemaContents {
    pub tables: Vec<TableInfo>,
    pub objects: SchemaObjects,
}

pub struct SchemaList {
    pub names: Vec<String>,
    /// Where names without a schema resolve.
    pub current: Option<String>,
    pub server: ServerInfo,
}

pub struct SourceEntry {
    pub key: SourceKey,
    pub source: DataSource,
    /// For the tree and the menus; every console and table has its own.
    pub connection: Entity<Connection>,
    pub schemas: Option<Load<SchemaList>>,
    pub contents: HashMap<String, Load<SchemaContents>>,
    pub details: HashMap<(String, String), Load<Arc<TableDetails>>>,
    /// What was asked before this number changed is out of date.
    generation: usize,
    /// A password that the user did not want to save.
    password: Option<String>,
}

#[derive(Default)]
struct DatabaseStores(HashMap<EntityId, Entity<DatabaseStore>>);

impl Global for DatabaseStores {}

pub struct DatabaseStore {
    project: WeakEntity<Project>,
    data_directory: PathBuf,
    credentials: Arc<dyn CredentialsProvider>,
    entries: Vec<SourceEntry>,
    is_loaded: bool,
    error: Option<String>,
    is_requested: bool,
}

impl EventEmitter<DatabaseStoreEvent> for DatabaseStore {}

impl DatabaseStore {
    pub fn for_project(project: &Entity<Project>, cx: &mut App) -> Entity<Self> {
        let project_id = project.entity_id();
        if let Some(store) = cx.default_global::<DatabaseStores>().0.get(&project_id) {
            return store.clone();
        }
        let credentials = zed_credentials_provider::global(cx);
        let store = cx.new(|_| Self {
            project: project.downgrade(),
            data_directory: paths::data_dir().join("database"),
            credentials,
            entries: Vec::new(),
            is_loaded: false,
            error: None,
            is_requested: false,
        });
        cx.default_global::<DatabaseStores>()
            .0
            .insert(project_id, store.clone());
        cx.observe_release(project, move |_, cx| {
            cx.default_global::<DatabaseStores>().0.remove(&project_id);
        })
        .detach();
        store
    }

    #[cfg(test)]
    pub fn set_data_directory(&mut self, data_directory: PathBuf) {
        self.data_directory = data_directory;
    }

    pub fn entries(&self) -> &[SourceEntry] {
        &self.entries
    }

    pub fn entry(&self, key: &SourceKey) -> Option<&SourceEntry> {
        self.entries.iter().find(|entry| entry.key == *key)
    }

    fn entry_mut(&mut self, key: &SourceKey) -> Option<&mut SourceEntry> {
        self.entries.iter_mut().find(|entry| entry.key == *key)
    }

    pub fn is_loaded(&self) -> bool {
        self.is_loaded
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Why databases cannot be used in this project.
    pub fn unsupported_reason(&self, cx: &App) -> Option<&'static str> {
        let project = self.project.upgrade()?;
        let project = project.read(cx);
        if project.is_via_collab() {
            Some("Databases are not available in projects that others share with you")
        } else if !project.is_local() {
            Some("Databases are only available for projects on this computer")
        } else {
            None
        }
    }

    fn worktrees(&self, cx: &App) -> Vec<(WorktreeId, PathBuf)> {
        let Some(project) = self.project.upgrade() else {
            return Vec::new();
        };
        let project = project.read(cx);
        project
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx))
            .filter(|worktree| !worktree.is_single_file())
            .map(|worktree| (worktree.id(), worktree.abs_path().to_path_buf()))
            .collect()
    }

    /// The folder whose files can hold data sources.
    pub fn project_folder(&self, cx: &App) -> Option<PathBuf> {
        self.worktrees(cx).into_iter().next().map(|(_, path)| path)
    }

    /// Whether the user trusts all folders of the project. Nothing connects before that.
    fn require_trust(&self, cx: &mut Context<Self>) -> bool {
        let Some(project) = self.project.upgrade() else {
            return false;
        };
        let worktrees = self.worktrees(cx);
        if worktrees.is_empty() {
            return true;
        }
        let Some(trusted_worktrees) = TrustedWorktrees::try_get_global(cx) else {
            return false;
        };
        let worktree_store = project.read(cx).worktree_store();
        let is_trusted = trusted_worktrees.update(cx, |trusted_worktrees, cx| {
            worktrees
                .iter()
                .all(|(id, _)| trusted_worktrees.require_trust(&worktree_store, *id, cx))
        });
        if !is_trusted {
            cx.emit(DatabaseStoreEvent::NotTrusted);
        }
        is_trusted
    }

    fn sources_path(&self, folder: Option<&Path>) -> PathBuf {
        match folder {
            Some(folder) => project_sources_path(folder),
            None => self.data_directory.join(SOURCES_FILE),
        }
    }

    /// Reads the files with the data sources again. It does not connect.
    pub fn reload(&mut self, cx: &mut Context<Self>) -> Task<()> {
        if self.unsupported_reason(cx).is_some() {
            return Task::ready(());
        }
        let mut files = vec![(None, self.sources_path(None))];
        for (_, folder) in self.worktrees(cx) {
            let path = self.sources_path(Some(&folder));
            files.push((Some(folder), path));
        }
        let reading = cx.background_spawn(async move {
            let mut sources = Vec::new();
            let mut errors = Vec::new();
            for (folder, path) in files {
                match source::load(&path) {
                    Ok(found) => sources.extend(found.into_iter().map(|source| {
                        let key = SourceKey {
                            folder: folder.clone(),
                            id: source.id.clone(),
                        };
                        (key, source)
                    })),
                    Err(error) => errors.push(error.to_string()),
                }
            }
            (sources, errors)
        });
        self.is_requested = true;
        cx.spawn(async move |this, cx| {
            let (sources, errors) = reading.await;
            this.update(cx, |this, cx| {
                this.is_loaded = true;
                this.error = (!errors.is_empty()).then(|| errors.join("\n"));
                this.set_sources(sources, cx);
            })
            .log_err();
        })
    }

    pub fn load_once(&mut self, cx: &mut Context<Self>) {
        if !self.is_requested {
            self.reload(cx).detach();
        }
    }

    fn set_sources(&mut self, sources: Vec<(SourceKey, DataSource)>, cx: &mut Context<Self>) {
        let mut previous = std::mem::take(&mut self.entries);
        for (key, source) in sources {
            let known = previous.iter().position(|entry| entry.key == key);
            match known.map(|index| previous.remove(index)) {
                Some(mut entry) => {
                    let is_same_connection = DataSource {
                        name: source.name.clone(),
                        ..entry.source.clone()
                    } == source;
                    entry.source = source;
                    if !is_same_connection {
                        entry.password = None;
                        close_entry(&mut entry, cx);
                    }
                    self.entries.push(entry);
                }
                None => {
                    let store = cx.weak_entity();
                    let connection = cx.new(|cx| {
                        // The store is being updated, so the connection cannot subscribe to it.
                        Connection::owned_by_store(store, key.clone(), cx)
                    });
                    cx.observe(&connection, |_, _, cx| cx.notify()).detach();
                    self.entries.push(SourceEntry {
                        key,
                        source,
                        connection,
                        schemas: None,
                        contents: HashMap::default(),
                        details: HashMap::default(),
                        generation: 0,
                        password: None,
                    });
                }
            }
        }
        for mut entry in previous {
            close_entry(&mut entry, cx);
        }
        cx.notify();
    }

    /// Where to connect for `key`. This is the only place that gives out a password, and it does
    /// so only for a project that the user trusts.
    pub fn target(&mut self, key: &SourceKey, cx: &mut Context<Self>) -> Task<Result<Target>> {
        if let Some(reason) = self.unsupported_reason(cx) {
            return Task::ready(Err(anyhow!(reason)));
        }
        let Some(entry) = self.entry(key) else {
            return Task::ready(Err(anyhow!("The data source was removed")));
        };
        let source = entry.source.clone();
        let password = entry.password.clone();
        if !self.require_trust(cx) {
            return Task::ready(Err(anyhow!(
                "Trust this project first to connect to databases"
            )));
        }
        let root = key.folder.clone().or_else(|| self.project_folder(cx));
        if password.is_some() || !source.needs_password() {
            return Task::ready(Ok(Target {
                source,
                password,
                root,
            }));
        }
        let password = self.saved_password(&source, cx);
        cx.spawn(async move |_, _| {
            Ok(Target {
                source,
                password: password.await?,
                root,
            })
        })
    }

    fn saved_password(
        &self,
        source: &DataSource,
        cx: &Context<Self>,
    ) -> Task<Result<Option<String>>> {
        let credentials = self.credentials.clone();
        let url = source.credentials_url();
        cx.spawn(async move |_, cx| {
            let saved = credentials
                .read_credentials(&url, cx)
                .await
                .context("The password could not be read from the keychain")?;
            saved
                .map(|(_, password)| String::from_utf8(password))
                .transpose()
                // The error of `from_utf8` would hold the password.
                .map_err(|_| anyhow!("The saved password is not text"))
        })
    }

    /// Whether a password is known for `source`, which a dialog shows without the password.
    pub fn has_password(
        &self,
        key: &SourceKey,
        source: &DataSource,
        cx: &Context<Self>,
    ) -> Task<bool> {
        let is_kept = self.entry(key).is_some_and(|entry| {
            entry.password.is_some() && entry.source.credentials_url() == source.credentials_url()
        });
        if is_kept || !source.needs_password() {
            return Task::ready(is_kept);
        }
        let saved = self.saved_password(source, cx);
        cx.spawn(async move |_, _| saved.await.log_err().flatten().is_some())
    }

    /// Connects once with settings that may not be saved, and closes the connection again.
    pub fn test(
        &mut self,
        key: Option<SourceKey>,
        folder: Option<PathBuf>,
        source: DataSource,
        password: Option<String>,
        cx: &mut Context<Self>,
    ) -> Task<Result<ServerInfo>> {
        if let Some(reason) = self.unsupported_reason(cx) {
            return Task::ready(Err(anyhow!(reason)));
        }
        if !self.require_trust(cx) {
            return Task::ready(Err(anyhow!(
                "Trust this project first to connect to databases"
            )));
        }
        let kept = key
            .and_then(|key| self.entry(&key))
            .filter(|entry| entry.source.credentials_url() == source.credentials_url())
            .and_then(|entry| entry.password.clone());
        let password = match password.or(kept) {
            Some(password) => Task::ready(Ok(Some(password))),
            None if source.needs_password() => self.saved_password(&source, cx),
            None => Task::ready(Ok(None)),
        };
        let root = folder.or_else(|| self.project_folder(cx));
        let runtime = Tokio::handle(cx);
        cx.spawn(async move |_, _| {
            let password = password.await?;
            let info = run_apart(&runtime, move || async move {
                let mut session =
                    Session::open(&source, password.as_deref(), root.as_deref()).await?;
                let info = session.server_info().await;
                session.close().await;
                info
            })
            .await??;
            Ok(info)
        })
    }

    /// Saves `source`, in place of `previous` when it is given. `password` is `None` when the user
    /// typed none, which keeps the one that belongs to the same server and user.
    pub fn save(
        &mut self,
        previous: Option<SourceKey>,
        folder: Option<PathBuf>,
        source: DataSource,
        password: Option<String>,
        saves_password: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<SourceKey>> {
        if let Err(error) = source.validate() {
            return Task::ready(Err(error.into()));
        }
        let key = SourceKey {
            folder,
            id: source.id.clone(),
        };
        let previous_url = previous
            .as_ref()
            .and_then(|key| self.entry(key))
            .map(|entry| entry.source.credentials_url());
        let mut files = Vec::new();
        if let Some(previous) = previous.filter(|previous| *previous != key) {
            files.push((
                self.sources_path(previous.folder.as_deref()),
                previous.id,
                None,
            ));
        }
        files.insert(
            0,
            (
                self.sources_path(key.folder.as_deref()),
                key.id.clone(),
                Some(source.clone()),
            ),
        );
        let writing = cx.background_spawn(async move {
            for (path, id, source) in files {
                // The file may have changed since it was read.
                let mut sources = source::load(&path)?;
                match (sources.iter().position(|known| known.id == id), source) {
                    (Some(index), Some(source)) => {
                        if let Some(known) = sources.get_mut(index) {
                            *known = source;
                        }
                    }
                    (Some(index), None) => {
                        sources.remove(index);
                    }
                    (None, Some(source)) => sources.push(source),
                    (None, None) => {}
                }
                source::save(&path, &sources)?;
            }
            anyhow::Ok(())
        });
        let credentials = self.credentials.clone();
        cx.spawn(async move |this, cx| {
            writing.await?;
            let url = source.credentials_url();
            if let Some(previous_url) = previous_url.filter(|previous| *previous != url) {
                credentials
                    .delete_credentials(&previous_url, cx)
                    .await
                    .log_err();
            }
            if let Some(password) = password.as_ref().filter(|_| source.needs_password()) {
                if saves_password {
                    credentials
                        .write_credentials(&url, &source.user, password.as_bytes(), cx)
                        .await
                        .context(
                            "The data source was saved, but not its password: the keychain refused it",
                        )?;
                } else {
                    credentials.delete_credentials(&url, cx).await.log_err();
                }
            }
            this.update(cx, |this, cx| this.reload(cx))?.await;
            this.update(cx, |this, cx| {
                if let Some(entry) = this.entry_mut(&key)
                    && password.is_some()
                {
                    entry.password = password.filter(|_| !saves_password);
                    close_entry(entry, cx);
                }
            })?;
            Ok(key)
        })
    }

    /// Removes a data source and its password. The database stays as it is.
    pub fn remove(&mut self, key: &SourceKey, cx: &mut Context<Self>) -> Task<Result<()>> {
        let Some(entry) = self.entry(key) else {
            return Task::ready(Ok(()));
        };
        let url = entry
            .source
            .needs_password()
            .then(|| entry.source.credentials_url());
        let path = self.sources_path(key.folder.as_deref());
        let id = key.id.clone();
        let history = self.history_store(cx);
        let is_shared = key.folder.is_none();
        let writing = cx.background_spawn(async move {
            let mut sources = source::load(&path)?;
            sources.retain(|source| source.id != id);
            source::save(&path, &sources)?;
            if is_shared {
                history.clear_in_all_projects(&id)?;
            } else {
                history.clear(&id)?;
            }
            anyhow::Ok(())
        });
        let credentials = self.credentials.clone();
        cx.spawn(async move |this, cx| {
            writing.await?;
            if let Some(url) = url {
                credentials.delete_credentials(&url, cx).await?;
            }
            this.update(cx, |this, cx| this.reload(cx))?.await;
            Ok(())
        })
    }

    fn history_store(&self, cx: &App) -> HistoryStore {
        let project = self
            .project_folder(cx)
            .map(|folder| folder.to_string_lossy().into_owned())
            .unwrap_or_default();
        HistoryStore::new(self.data_directory.join("history.json"), project)
    }

    pub fn add_to_history(&self, key: &SourceKey, text: String, cx: &mut Context<Self>) {
        let Some(driver) = self.driver(key) else {
            return;
        };
        let history = self.history_store(cx);
        let id = key.id.clone();
        let time = chrono::Utc::now().timestamp_millis();
        cx.background_spawn(async move {
            history.add(&id, driver, &text, time).log_err();
        })
        .detach();
    }

    /// Newest first.
    pub fn read_history(
        &self,
        key: &SourceKey,
        cx: &Context<Self>,
    ) -> Task<Result<Vec<HistoryEntry>>> {
        let history = self.history_store(cx);
        let id = key.id.clone();
        cx.background_spawn(async move { Ok(history.list(&id)?) })
    }

    pub fn clear_history(&self, key: &SourceKey, cx: &Context<Self>) -> Task<Result<()>> {
        let history = self.history_store(cx);
        let id = key.id.clone();
        cx.background_spawn(async move { Ok(history.clear(&id)?) })
    }

    /// Where the text of the console of `key` is kept.
    pub fn console_path(&self, key: &SourceKey, cx: &App) -> PathBuf {
        let project = self
            .project_folder(cx)
            .map(|folder| folder.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name = Sha256::digest(format!("{project}\0{:?}\0{}", key.folder, key.id));
        self.data_directory
            .join("consoles")
            .join(format!("{}.sql", hex::encode(name)))
    }

    pub fn driver(&self, key: &SourceKey) -> Option<DbDriver> {
        self.entry(key).map(|entry| entry.source.driver)
    }

    pub fn disconnect(&mut self, key: &SourceKey, cx: &mut Context<Self>) {
        if let Some(entry) = self.entry_mut(key) {
            close_entry(entry, cx);
            cx.notify();
        }
    }

    /// Runs `work` on the connection of the tree. The outcome is dropped when the source was
    /// disconnected or refreshed meanwhile.
    fn read<T: Send + 'static>(
        &mut self,
        key: &SourceKey,
        work: Work<T>,
        apply: impl FnOnce(&mut SourceEntry, Load<T>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.entry(key) else {
            return;
        };
        let generation = entry.generation;
        let connection = entry.connection.clone();
        let key = key.clone();
        // The connection asks this store for the password, which has to wait for this update.
        cx.spawn(async move |this, cx| {
            let task = connection.update(cx, |connection, cx| {
                connection.run(CancellationToken::new(), work, cx)
            });
            let load = match task.await {
                Ok(value) => Load::Loaded(value),
                Err(error) => Load::Failed(format!("{error:#}")),
            };
            this.update(cx, |this, cx| {
                if let Some(entry) = this.entry_mut(&key)
                    && entry.generation == generation
                {
                    apply(entry, load);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Connects and reads the schemas, unless they are known.
    pub fn open(&mut self, key: &SourceKey, cx: &mut Context<Self>) {
        let Some(entry) = self.entry_mut(key) else {
            return;
        };
        if matches!(entry.schemas, Some(Load::Loading | Load::Loaded(_))) {
            return;
        }
        entry.schemas = Some(Load::Loading);
        let work: Work<SchemaList> = Box::new(|session, _| {
            Box::pin(async move {
                Ok(SchemaList {
                    names: session.schemas(false).await?,
                    current: session.current_schema().await?,
                    server: session.server_info().await?,
                })
            })
        });
        self.read(key, work, |entry, load| entry.schemas = Some(load), cx);
    }

    pub fn open_schema(&mut self, key: &SourceKey, schema: &str, cx: &mut Context<Self>) {
        let Some(entry) = self.entry_mut(key) else {
            return;
        };
        if matches!(
            entry.contents.get(schema),
            Some(Load::Loading | Load::Loaded(_))
        ) {
            return;
        }
        entry.contents.insert(schema.to_owned(), Load::Loading);
        let schema = schema.to_owned();
        let work: Work<SchemaContents> = Box::new({
            let schema = schema.clone();
            move |session, _| {
                Box::pin(async move {
                    Ok(SchemaContents {
                        tables: session.tables(&schema).await?,
                        objects: session.schema_objects(&schema).await?,
                    })
                })
            }
        });
        self.read(
            key,
            work,
            |entry, load| {
                entry.contents.insert(schema, load);
            },
            cx,
        );
    }

    pub fn open_table(
        &mut self,
        key: &SourceKey,
        schema: &str,
        table: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.entry_mut(key) else {
            return;
        };
        let name = (schema.to_owned(), table.to_owned());
        if matches!(
            entry.details.get(&name),
            Some(Load::Loading | Load::Loaded(_))
        ) {
            return;
        }
        entry.details.insert(name.clone(), Load::Loading);
        let work: Work<Arc<TableDetails>> = Box::new({
            let (schema, table) = name.clone();
            move |session, _| {
                Box::pin(async move { Ok(Arc::new(session.table_details(&schema, &table).await?)) })
            }
        });
        self.read(
            key,
            work,
            |entry, load| {
                entry.details.insert(name, load);
            },
            cx,
        );
    }

    /// Keeps what a table view read, for the tree and the completion.
    pub fn set_details(
        &mut self,
        key: &SourceKey,
        schema: &str,
        table: &str,
        details: Arc<TableDetails>,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.entry_mut(key) {
            entry
                .details
                .insert((schema.to_owned(), table.to_owned()), Load::Loaded(details));
            cx.notify();
        }
    }

    /// Reads again what was read: all of the source, or one schema.
    pub fn refresh(&mut self, key: &SourceKey, schema: Option<&str>, cx: &mut Context<Self>) {
        let Some(entry) = self.entry_mut(key) else {
            return;
        };
        entry.generation += 1;
        let schemas: Vec<String> = match schema {
            Some(schema) => vec![schema.to_owned()],
            None => entry.contents.keys().cloned().collect(),
        };
        entry
            .details
            .retain(|(known, _), _| !schemas.contains(known));
        for schema in &schemas {
            entry.contents.remove(schema);
        }
        // What was still being read is dropped with the old generation.
        let is_list_stale = schema.is_none() || !matches!(entry.schemas, Some(Load::Loaded(_)));
        if is_list_stale {
            entry.schemas = None;
        }
        entry
            .contents
            .retain(|_, load| !matches!(load, Load::Loading));
        entry
            .details
            .retain(|_, load| !matches!(load, Load::Loading));
        if is_list_stale {
            self.open(key, cx);
        }
        for schema in schemas {
            self.open_schema(key, &schema, cx);
        }
    }

    pub fn ddl(
        &mut self,
        key: &SourceKey,
        schema: String,
        object: DbObject,
        cx: &mut Context<Self>,
    ) -> Task<Result<String>> {
        let work: Work<String> = Box::new(move |session, _| {
            Box::pin(async move {
                match &object {
                    DbObject::Table { name, .. } => session.table_ddl(&schema, name).await,
                    DbObject::Other { name, kind, .. } => {
                        session.object_ddl(&schema, *kind, name).await
                    }
                    DbObject::Trigger { name, .. } => {
                        session
                            .object_ddl(&schema, DbObjectKind::Trigger, name)
                            .await
                    }
                    DbObject::Index { table, .. } => session.table_ddl(&schema, table).await,
                }
            })
        });
        self.run_on_tree_connection(key, work, cx)
    }

    fn run_on_tree_connection<T: Send + 'static>(
        &mut self,
        key: &SourceKey,
        work: Work<T>,
        cx: &mut Context<Self>,
    ) -> Task<Result<T>> {
        let Some(entry) = self.entry(key) else {
            return Task::ready(Err(anyhow!("The data source was removed")));
        };
        let connection = entry.connection.clone();
        cx.spawn(async move |_, cx| {
            connection
                .update(cx, |connection, cx| {
                    connection.run(CancellationToken::new(), work, cx)
                })
                .await
        })
    }

    /// Runs a statement of the menus, which the user confirmed, and reads the schema again.
    pub fn change_schema(
        &mut self,
        key: &SourceKey,
        schema: String,
        statement: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        if self.entry(key).is_some_and(|entry| entry.source.read_only) {
            return Task::ready(Err(database::Error::read_only().into()));
        }
        self.add_to_history(key, statement.clone(), cx);
        let work: Work<()> = Box::new(move |session, cancel| {
            Box::pin(async move {
                let limits = Limits { rows: 0, bytes: 0 };
                session.execute(&statement, limits, &cancel).await?;
                Ok(())
            })
        });
        let task = self.run_on_tree_connection(key, work, cx);
        let key = key.clone();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| this.refresh(&key, Some(&schema), cx))?;
            result
        })
    }

    /// The names that were read so far, for completion. `schema` is the one of the console.
    pub fn known_names(&self, key: &SourceKey, schema: Option<&str>) -> KnownNames {
        let Some(entry) = self.entry(key) else {
            return KnownNames::default();
        };
        let list = entry.schemas.as_ref().and_then(Load::loaded);
        let schemas = list.map(|list| list.names.as_slice()).unwrap_or_default();
        let tables = |schema: &String| {
            let contents = entry.contents.get(schema).and_then(Load::loaded);
            let columns = |table: &str| {
                let details = entry.details.get(&(schema.clone(), table.to_owned()));
                details
                    .and_then(Load::loaded)
                    .map(|details| {
                        details
                            .columns
                            .iter()
                            .map(|column| (column.name.clone(), column.data_type.clone()))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            contents
                .map(|contents| {
                    contents
                        .tables
                        .iter()
                        .map(|table| KnownTable {
                            name: table.name.clone(),
                            columns: columns(&table.name),
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        KnownNames {
            default_schema: schema
                .map(str::to_owned)
                .or_else(|| list.and_then(|list| list.current.clone())),
            schemas: schemas
                .iter()
                .map(|schema| KnownSchema {
                    name: schema.clone(),
                    tables: tables(schema),
                })
                .collect(),
        }
    }

    /// The statement that renames `object`, when the database has one.
    pub fn rename_statement(
        &self,
        key: &SourceKey,
        schema: &str,
        object: &DbObject,
        name: &str,
    ) -> Result<String> {
        let driver = self.driver(key).context("The data source was removed")?;
        if name.trim().is_empty() {
            bail!("Enter a name");
        }
        sql::rename_statement(driver, schema, object, name.trim())
            .context("This database cannot rename it")
    }
}

/// The file of the project in `folder` that holds its data sources: the one in `.oneide`, else
/// the one in `.zed`, else the `.oneide` one where a new file belongs.
fn project_sources_path(folder: &Path) -> PathBuf {
    let [preferred, fallback] = paths::local_settings_folder_names()
        .map(|settings_folder| folder.join(settings_folder).join(SOURCES_FILE));
    if !preferred.is_file() && fallback.is_file() {
        fallback
    } else {
        preferred
    }
}

pub fn can_rename(driver: DbDriver, object: &DbObject) -> bool {
    matches!(object, DbObject::Table { kind, .. }
        if driver != DbDriver::Sqlite || *kind == DbTableKind::Table)
}

/// Closes the connections of `entry` and forgets what was read.
fn close_entry(entry: &mut SourceEntry, cx: &mut Context<DatabaseStore>) {
    entry.generation += 1;
    entry.schemas = None;
    entry.contents.clear();
    entry.details.clear();
    entry
        .connection
        .update(cx, |connection, cx| connection.close(cx));
    cx.emit(DatabaseStoreEvent::Closed(entry.key.clone()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_data_sources_file_of_a_project() -> std::io::Result<()> {
        let folder = tempfile::tempdir()?;
        let new_file = folder.path().join(".oneide").join(SOURCES_FILE);
        let old_file = folder.path().join(".zed").join(SOURCES_FILE);
        assert_eq!(project_sources_path(folder.path()), new_file);

        std::fs::create_dir(folder.path().join(".zed"))?;
        std::fs::write(&old_file, "{}")?;
        assert_eq!(project_sources_path(folder.path()), old_file);

        std::fs::create_dir(folder.path().join(".oneide"))?;
        assert_eq!(project_sources_path(folder.path()), old_file);
        std::fs::write(&new_file, "{}")?;
        assert_eq!(project_sources_path(folder.path()), new_file);
        Ok(())
    }
}
