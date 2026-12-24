//! The requests of a project: what is being sent, the environments chosen for its files, and the
//! responses.

use crate::HttpClientSettings;
use anyhow::{Context as _, Result, anyhow, bail};
use collections::{HashMap, HashSet, VecDeque};
use db::kvp::KeyValueStore;
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, EventEmitter, Global, Task, TaskExt as _,
    WeakEntity,
};
use gpui_tokio::Tokio;
use http_requests::{
    CancellationToken, ErrorKind, Globals, History, HistoryEntry, HttpExchange, Launch, Progress,
    Source,
};
use language::Buffer;
use project::{Project, WorktreeId, trusted_worktrees::TrustedWorktrees};
use release_channel::AppVersion;
use settings::Settings as _;
use sha2::{Digest as _, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use util::{ResultExt as _, truncate_and_trailoff};

const ENVIRONMENTS_NAMESPACE: &str = "http_client_environments";
/// Responses that are shown again without reading them from the history.
const MAX_RECENT_EXCHANGES: usize = 4;
const MAX_RECENT_BYTES: usize = 32 << 20;
/// The message of a failed script includes what it logged.
const MAX_MESSAGE_CHARACTERS: usize = 2000;

/// Which requests of a file to send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    All,
    /// The one whose request line, or `run` line, is in this row.
    Line(u32),
    /// The one around this row, else the nearest one above it.
    Caret(u32),
}

pub enum HttpClientEvent {
    Started,
    /// Another response is selected, or none.
    SelectionChanged,
    /// Something to tell the user, who asked for it.
    Failed {
        title: &'static str,
        message: String,
    },
    /// The request was not sent because the user has not trusted the project.
    NotTrusted,
}

pub struct Running {
    id: usize,
    pub buffer: EntityId,
    /// The line that was run. `None` for all requests of a file, and until it is known.
    pub row: Option<u32>,
    /// The method and the URL as written, once a request is sent.
    pub sending: Option<(String, String)>,
    cancel: CancellationToken,
    _task: Task<()>,
}

enum Update {
    Row(u32),
    Progress(Progress),
}

#[derive(Default)]
struct HttpClients(HashMap<EntityId, Entity<HttpClient>>);

impl Global for HttpClients {}

pub struct HttpClient {
    project: WeakEntity<Project>,
    data_directory: PathBuf,
    history: Option<Arc<History>>,
    history_task: Task<()>,
    selection_task: Task<()>,
    entries: Vec<HistoryEntry>,
    /// The entries that are not in the history, and gone with their exchange.
    unsaved: HashSet<String>,
    recent: VecDeque<Arc<HttpExchange>>,
    selected: Option<String>,
    environments: HashMap<PathBuf, Option<String>>,
    running: Option<Running>,
    next_launch_id: usize,
    globals: Globals,
    client: Option<(Option<String>, reqwest::Client)>,
}

impl EventEmitter<HttpClientEvent> for HttpClient {}

impl HttpClient {
    pub fn for_project(project: &Entity<Project>, cx: &mut App) -> Entity<Self> {
        let project_id = project.entity_id();
        if let Some(client) = cx.default_global::<HttpClients>().0.get(&project_id) {
            return client.clone();
        }
        let client =
            cx.new(|_| Self::new(project.downgrade(), paths::data_dir().join("http_client")));
        cx.default_global::<HttpClients>()
            .0
            .insert(project_id, client.clone());
        cx.observe_release(project, move |_, cx| {
            cx.default_global::<HttpClients>().0.remove(&project_id);
        })
        .detach();
        client
    }

    fn new(project: WeakEntity<Project>, data_directory: PathBuf) -> Self {
        Self {
            project,
            data_directory,
            history: None,
            history_task: Task::ready(()),
            selection_task: Task::ready(()),
            entries: Vec::new(),
            unsaved: HashSet::default(),
            recent: VecDeque::new(),
            selected: None,
            environments: HashMap::default(),
            running: None,
            next_launch_id: 0,
            globals: Globals::default(),
            client: None,
        }
    }

    #[cfg(test)]
    pub fn set_data_directory(&mut self, data_directory: PathBuf) {
        self.data_directory = data_directory;
        self.history = None;
    }

    pub fn running(&self) -> Option<&Running> {
        self.running.as_ref()
    }

    /// The variables that scripts set for the requests after them, until the project is closed.
    pub fn globals(&self) -> &Globals {
        &self.globals
    }

    /// Newest first.
    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }

    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// The selected exchange, once it was read.
    pub fn selected_exchange(&self) -> Option<&Arc<HttpExchange>> {
        let selected = self.selected.as_deref()?;
        self.recent
            .iter()
            .find(|exchange| exchange.entry.id == selected)
    }

    /// Why requests cannot be sent from this project.
    pub fn unsupported_reason(&self, cx: &App) -> Option<&'static str> {
        let project = self.project.upgrade()?;
        let project = project.read(cx);
        if project.is_via_collab() {
            Some("The HTTP Client is not available in projects that others share with you")
        } else if !project.is_local() {
            Some("The HTTP Client is only available for projects on this computer")
        } else {
            None
        }
    }

    /// Where the text of `buffer` belongs, and the worktree whose trust it needs.
    pub fn source(
        &self,
        buffer: &Entity<Buffer>,
        cx: &App,
    ) -> Result<(Source, Option<WorktreeId>)> {
        if let Some(reason) = self.unsupported_reason(cx) {
            bail!(reason);
        }
        let project = self.project.upgrade().context("the project was closed")?;
        let project = project.read(cx);
        let buffer = buffer.read(cx);
        let text = buffer.text();
        let Some(file) = buffer.file() else {
            let worktree = project.visible_worktrees(cx).next();
            let worktree = worktree.as_ref().map(|worktree| worktree.read(cx));
            return Ok((
                Source {
                    file: None,
                    root: worktree.map(|worktree| folder_of(worktree)),
                    text,
                },
                worktree.map(|worktree| worktree.id()),
            ));
        };
        let worktree_id = file.worktree_id(cx);
        let path = file
            .as_local()
            .context("the file is not on this computer")?
            .abs_path(cx);
        let root = project
            .worktree_for_id(worktree_id, cx)
            .filter(|worktree| worktree.read(cx).is_visible())
            .map(|worktree| folder_of(worktree.read(cx)))
            .or_else(|| path.parent().map(Path::to_path_buf));
        Ok((
            Source {
                file: Some(path),
                root,
                text,
            },
            Some(worktree_id),
        ))
    }

    /// The environment that was chosen for a file. It may not exist any more.
    pub fn environment(&mut self, source: &Source, cx: &App) -> Option<String> {
        let key = source.file.as_ref().or(source.root.as_ref())?;
        if let Some(environment) = self.environments.get(key) {
            return environment.clone();
        }
        let environment = KeyValueStore::global(cx)
            .scoped(ENVIRONMENTS_NAMESPACE)
            .read(&key.to_string_lossy())
            .log_err()
            .flatten();
        self.environments.insert(key.clone(), environment.clone());
        environment
    }

    pub fn set_environment(
        &mut self,
        source: &Source,
        environment: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = source.file.as_ref().or(source.root.as_ref()) else {
            return;
        };
        self.environments.insert(key.clone(), environment.clone());
        let store = KeyValueStore::global(cx);
        let key = key.to_string_lossy().into_owned();
        cx.background_spawn(async move {
            let store = store.scoped(ENVIRONMENTS_NAMESPACE);
            match environment {
                Some(environment) => store.write(key, environment).await,
                None => store.delete(key).await,
            }
        })
        .detach_and_log_err(cx);
        cx.notify();
    }

    fn is_trusted(&self, worktree_id: Option<WorktreeId>, cx: &mut App) -> bool {
        let Some(worktree_id) = worktree_id else {
            // An unsaved text in a window without a folder: the user wrote all of it.
            return true;
        };
        let (Some(trusted_worktrees), Some(project)) =
            (TrustedWorktrees::try_get_global(cx), self.project.upgrade())
        else {
            return false;
        };
        let worktree_store = project.read(cx).worktree_store();
        trusted_worktrees.update(cx, |trusted_worktrees, cx| {
            trusted_worktrees.require_trust(&worktree_store, worktree_id, cx)
        })
    }

    fn client(&mut self, cx: &App) -> Result<reqwest::Client> {
        let proxy = cx.http_client().proxy().map(ToString::to_string);
        if let Some((built_with, client)) = &self.client
            && *built_with == proxy
        {
            return Ok(client.clone());
        }
        let user_agent = format!("OneIDE/{}", AppVersion::global(cx));
        let client = http_requests::client::build(proxy.as_deref(), &user_agent)?;
        self.client = Some((proxy, client.clone()));
        Ok(client)
    }

    /// Where the exchanges of this project are saved. `None` when no folder is open.
    fn history(&mut self, cx: &App) -> Option<Arc<History>> {
        if self.history.is_none() {
            let project = self.project.upgrade()?;
            let worktree = project.read(cx).visible_worktrees(cx).next()?;
            let root = worktree.read(cx).abs_path();
            let name = hex::encode(Sha256::digest(root.to_string_lossy().as_bytes()));
            self.history = Some(Arc::new(History::new(self.data_directory.join(name))));
        }
        self.history.clone()
    }

    /// Sends requests of `buffer` as it is now, in place of the ones being sent.
    pub fn run(&mut self, buffer: &Entity<Buffer>, target: Target, cx: &mut Context<Self>) {
        self.stop(cx);
        if let Err(error) = self.start(buffer, target, cx) {
            self.fail("Cannot send the request", error, cx);
        }
    }

    fn start(
        &mut self,
        buffer: &Entity<Buffer>,
        target: Target,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let (source, worktree_id) = self.source(buffer, cx)?;
        if !self.is_trusted(worktree_id, cx) {
            cx.emit(HttpClientEvent::NotTrusted);
            return Ok(());
        }
        let environment = self.environment(&source, cx);
        let client = self.client(cx)?;
        let history = HttpClientSettings::get_global(cx)
            .save_history
            .then(|| self.history(cx))
            .flatten();
        let globals = self.globals.clone();
        let cancel = CancellationToken::new();
        let id = self.next_launch_id;
        self.next_launch_id += 1;

        let (sender, mut updates) = mpsc::unbounded();
        let launch = Tokio::spawn_result(cx, {
            let cancel = cancel.clone();
            async move {
                // The receiver is gone when the launch was stopped, and this future with it.
                let send = |update| {
                    sender.unbounded_send(update).ok();
                };
                let index = if target == Target::All {
                    None
                } else {
                    let text = source.text.clone();
                    let (index, row) =
                        tokio::task::spawn_blocking(move || find_request(&text, target)).await??;
                    send(Update::Row(row));
                    Some(index)
                };
                Launch {
                    client: &client,
                    source,
                    index,
                    environment,
                    history,
                    globals,
                    cancel: &cancel,
                }
                .run(|progress| send(Update::Progress(progress)))
                .await?;
                Ok(())
            }
        });
        let task = cx.spawn(async move |this, cx| {
            while let Some(update) = updates.next().await {
                if this
                    .update(cx, |this, cx| this.apply(id, update, cx))
                    .is_err()
                {
                    return;
                }
            }
            let result = launch.await;
            this.update(cx, |this, cx| this.finish(id, result, cx)).ok();
        });
        self.running = Some(Running {
            id,
            buffer: buffer.entity_id(),
            row: None,
            sending: None,
            cancel,
            _task: task,
        });
        cx.notify();
        Ok(())
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(running) = self.running.take() {
            running.cancel.cancel();
            cx.notify();
        }
    }

    fn apply(&mut self, id: usize, update: Update, cx: &mut Context<Self>) {
        let Some(running) = self.running.as_mut().filter(|running| running.id == id) else {
            return;
        };
        match update {
            Update::Row(row) => running.row = Some(row),
            Update::Progress(Progress::Sending { method, url }) => {
                running.sending = Some((method, url));
                cx.emit(HttpClientEvent::Started);
            }
            Update::Progress(Progress::Finished { exchange, saved }) => {
                self.add(Arc::new(*exchange), saved, cx);
            }
        }
        cx.notify();
    }

    fn finish(&mut self, id: usize, result: Result<()>, cx: &mut Context<Self>) {
        if self.running.as_ref().is_none_or(|running| running.id != id) {
            return;
        }
        self.running = None;
        if let Err(error) = result {
            self.fail("Cannot send the request", error, cx);
        }
        cx.notify();
    }

    fn fail(&mut self, title: &'static str, error: anyhow::Error, cx: &mut Context<Self>) {
        if error
            .downcast_ref::<http_requests::Error>()
            .is_some_and(|error| error.kind == ErrorKind::Cancelled)
        {
            return;
        }
        cx.emit(HttpClientEvent::Failed {
            title,
            message: truncate_and_trailoff(&format!("{error:#}"), MAX_MESSAGE_CHARACTERS),
        });
    }

    fn add(
        &mut self,
        exchange: Arc<HttpExchange>,
        saved: Option<http_requests::Result<Vec<HistoryEntry>>>,
        cx: &mut Context<Self>,
    ) {
        self.selected = Some(exchange.entry.id.clone());
        self.selection_task = Task::ready(());
        let entry = exchange.entry.clone();
        self.remember(exchange);
        match saved {
            Some(Ok(entries)) => {
                let unsaved = std::mem::take(&mut self.entries)
                    .into_iter()
                    .filter(|entry| self.unsaved.contains(&entry.id));
                self.entries = entries.into_iter().chain(unsaved).collect();
                self.entries
                    .sort_by(|left, right| right.time_ms.total_cmp(&left.time_ms));
            }
            saved => {
                self.unsaved.insert(entry.id.clone());
                self.entries.insert(0, entry);
                if let Some(Err(error)) = saved {
                    self.fail("Cannot save the response in the history", error.into(), cx);
                }
            }
        }
        cx.emit(HttpClientEvent::SelectionChanged);
    }

    fn remember(&mut self, exchange: Arc<HttpExchange>) {
        self.recent
            .retain(|recent| recent.entry.id != exchange.entry.id);
        self.recent.push_front(exchange);
        self.recent.truncate(MAX_RECENT_EXCHANGES);
        while self.recent.len() > 1
            && self
                .recent
                .iter()
                .map(|recent| size_of(recent))
                .sum::<usize>()
                > MAX_RECENT_BYTES
        {
            self.recent.pop_back();
        }
        let recent = &self.recent;
        self.unsaved.retain(|id| {
            recent.iter().any(|recent| recent.entry.id == *id) || {
                self.entries.retain(|entry| entry.id != *id);
                false
            }
        });
    }

    pub fn select(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.selected.as_deref() == Some(id) {
            return;
        }
        self.selected = Some(id.to_owned());
        cx.emit(HttpClientEvent::SelectionChanged);
        cx.notify();
        if let Some(exchange) = self.selected_exchange().cloned() {
            self.selection_task = Task::ready(());
            self.remember(exchange);
            return;
        }
        let Some(history) = self.history(cx) else {
            return;
        };
        let read = cx.background_spawn({
            let id = id.to_owned();
            async move { history.get(&id) }
        });
        self.selection_task = cx.spawn(async move |this, cx| {
            let result = read.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(exchange) => this.remember(Arc::new(exchange)),
                    Err(error) => {
                        this.selected = None;
                        this.fail("Cannot open the response", error.into(), cx);
                    }
                }
                cx.emit(HttpClientEvent::SelectionChanged);
                cx.notify();
            })
            .ok();
        });
    }

    pub fn reload_history(&mut self, cx: &mut Context<Self>) {
        let Some(history) = self.history(cx) else {
            return;
        };
        let list = cx.background_spawn(async move { history.list() });
        self.history_task = cx.spawn(async move |this, cx| {
            let result = list.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(mut entries) => {
                        // What was sent while the list was read is not in it.
                        for entry in std::mem::take(&mut this.entries) {
                            let is_recent =
                                this.recent.iter().any(|recent| recent.entry.id == entry.id);
                            if is_recent && !entries.iter().any(|saved| saved.id == entry.id) {
                                entries.push(entry);
                            }
                        }
                        entries.sort_by(|left, right| right.time_ms.total_cmp(&left.time_ms));
                        this.entries = entries;
                    }
                    Err(error) => this.fail("Cannot read the history", error.into(), cx),
                }
                cx.notify();
            })
            .ok();
        });
    }

    pub fn clear_history(&mut self, cx: &mut Context<Self>) {
        self.entries.clear();
        self.unsaved.clear();
        self.recent.clear();
        self.selected = None;
        self.selection_task = Task::ready(());
        cx.emit(HttpClientEvent::SelectionChanged);
        cx.notify();
        let Some(history) = self.history(cx) else {
            return;
        };
        let clear = cx.background_spawn(async move { history.clear() });
        self.history_task = cx.spawn(async move |this, cx| {
            if let Err(error) = clear.await {
                this.update(cx, |this, cx| {
                    this.fail("Cannot clear the history", error.into(), cx);
                    this.reload_history(cx);
                })
                .ok();
            }
        });
    }
}

fn folder_of(worktree: &project::Worktree) -> PathBuf {
    let path = worktree.abs_path();
    if worktree.is_single_file()
        && let Some(parent) = path.parent()
    {
        return parent.to_path_buf();
    }
    path.to_path_buf()
}

fn size_of(exchange: &HttpExchange) -> usize {
    let response = exchange.response.as_ref().map_or(0, |response| {
        response.body.as_ref().map_or(0, String::len)
            + response.bytes.as_ref().map_or(0, |bytes| bytes.len())
    });
    let logs = exchange.pre_script.iter().flat_map(|script| &script.logs);
    let logs = logs.chain(exchange.script.iter().flat_map(|script| &script.logs));
    response + logs.map(String::len).sum::<usize>()
}

/// The index and the row of the request that `target` means.
pub fn find_request(text: &str, target: Target) -> Result<(u32, u32)> {
    let blocks = http_requests::parse::requests(text)?;
    let block = match target {
        Target::All => None,
        Target::Line(row) => blocks.iter().find(|block| block.line == row),
        Target::Caret(row) => {
            let line = text.lines().nth(row as usize).unwrap_or_default().trim();
            let is_import = line
                .strip_prefix("import")
                .filter(|path| path.starts_with(char::is_whitespace))
                .map(str::trim)
                .is_some_and(|path| {
                    !path.contains(char::is_whitespace)
                        && (path.ends_with(".http") || path.ends_with(".rest"))
                });
            // The line that separates two requests names the one below it.
            let row = if line.starts_with("###") {
                row + 1
            } else {
                row
            };
            let around = blocks
                .iter()
                .find(|block| (block.start_line..=block.end_line.max(block.line)).contains(&row));
            if is_import && around.is_none_or(|block| row < block.line) {
                bail!("place the caret on a request or a run line");
            }
            around
                .or_else(|| blocks.iter().rev().find(|block| block.line <= row))
                .or_else(|| blocks.first())
        }
    };
    block
        .map(|block| (block.index, block.line))
        .ok_or_else(|| anyhow!("no HTTP request at the caret"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_at_the_caret() {
        let text = "import ./auth.http\n\n### One\nGET http://a\nAccept: */*\n\n###\n\n### Two\nPOST http://b\n\nimport ./body.http\n";
        let at = |row| find_request(text, Target::Caret(row)).map(|(index, _)| index);
        for (row, index) in [(1, 0), (3, 0), (4, 0), (7, 0), (8, 1), (11, 1)] {
            assert_eq!(at(row).unwrap(), index, "row {row}");
        }
        assert!(at(0).unwrap_err().to_string().contains("place the caret"));
        assert_eq!(find_request(text, Target::Line(9)).unwrap(), (1, 9));
        assert!(find_request(text, Target::Line(4)).is_err());
        assert!(find_request("# nothing\n", Target::Caret(0)).is_err());
    }
}
