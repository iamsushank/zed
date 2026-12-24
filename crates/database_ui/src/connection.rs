//! A connection as the views use it: opened by the first thing it runs, closed when it was not
//! used for a while, and gone with its view.

use crate::store::{DatabaseStore, DatabaseStoreEvent, SourceKey};
use anyhow::{Result, anyhow};
use database::{CancellationToken, DataSource, ErrorKind, Session, TransactionMode};
use futures::{channel::oneshot, future::LocalBoxFuture};
use gpui::{Context, Subscription, Task, WeakEntity};
use gpui_tokio::Tokio;
use std::{path::PathBuf, pin::pin, sync::Arc, time::Duration};

/// A connection that nobody used for this long is closed. This is one timer that starts when the
/// last statement ends; nothing is sent to the server meanwhile.
pub const IDLE_TIME: Duration = Duration::from_secs(5 * 60);

/// Where to connect, and the password.
pub struct Target {
    pub source: DataSource,
    pub password: Option<String>,
    /// Relative files are in this folder.
    pub root: Option<PathBuf>,
}

/// What runs on a session. The token is cancelled when the user stops it or the view is gone.
pub type Work<T> = Box<
    dyn for<'a> FnOnce(
            &'a mut Session,
            CancellationToken,
        ) -> LocalBoxFuture<'a, database::Result<T>>
        + Send,
>;

/// Runs the future that `start` makes on a thread of its own, which can wait and read many rows
/// without holding up the few threads that the application shares.
pub(crate) fn run_apart<T, Fut>(
    runtime: &tokio::runtime::Handle,
    start: impl FnOnce() -> Fut + Send + 'static,
) -> tokio::task::JoinHandle<T>
where
    T: Send + 'static,
    Fut: Future<Output = T>,
{
    let handle = runtime.clone();
    runtime.spawn_blocking(move || handle.block_on(start()))
}

type SharedSession = Arc<tokio::sync::Mutex<Option<Session>>>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct State {
    is_open: bool,
    is_in_transaction: bool,
}

pub struct Connection {
    store: WeakEntity<DatabaseStore>,
    source: SourceKey,
    /// Where names without a schema resolve.
    schema: Option<String>,
    mode: TransactionMode,
    session: SharedSession,
    runtime: tokio::runtime::Handle,
    /// Cancelled when the connection is closed.
    closed: CancellationToken,
    state: State,
    pending: usize,
    idle_task: Task<()>,
    _subscription: Option<Subscription>,
}

/// The state of `session` once `work` was done, and what came of it.
async fn run_on<T>(
    session: SharedSession,
    target: Option<Target>,
    setup: SessionSetup,
    work: Work<T>,
    cancel: CancellationToken,
) -> (State, database::Result<T>) {
    let mut session = tokio::select! {
        session = session.lock() => session,
        () = cancel.cancelled() => return (State::default(), Err(database::Error::cancelled())),
    };
    let result = async {
        if session.is_none() {
            let target = target.ok_or_else(|| {
                database::Error::connection("The connection was closed. Run it again to connect.")
            })?;
            let opening = Session::open(
                &target.source,
                target.password.as_deref(),
                target.root.as_deref(),
            );
            let mut opened = tokio::select! {
                opened = opening => opened?,
                () = cancel.cancelled() => return Err(database::Error::cancelled()),
            };
            if let Some(schema) = &setup.schema {
                opened.use_schema(schema).await?;
            }
            opened.set_transaction_mode(setup.mode).await?;
            *session = Some(opened);
        }
        match session.as_mut() {
            Some(session) => work(session, cancel).await,
            None => Err(database::Error::connection("The connection is closed")),
        }
    }
    .await;
    if session.as_ref().is_some_and(|session| !session.is_open()) {
        *session = None;
    }
    let state = session
        .as_ref()
        .map(|session| State {
            is_open: true,
            is_in_transaction: session.is_in_transaction(),
        })
        .unwrap_or_default();
    (state, result)
}

#[derive(Clone)]
struct SessionSetup {
    schema: Option<String>,
    mode: TransactionMode,
}

impl Connection {
    pub fn new(
        store: WeakEntity<DatabaseStore>,
        source: SourceKey,
        schema: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::owned_by_store(store, source, cx);
        this.schema = schema;
        this._subscription = this.store.upgrade().map(|store| {
            cx.subscribe(&store, |this, _, event, cx| match event {
                DatabaseStoreEvent::Closed(source) if *source == this.source => this.close(cx),
                _ => {}
            })
        });
        this
    }

    /// The connection of the tree, which the store closes itself.
    pub fn owned_by_store(
        store: WeakEntity<DatabaseStore>,
        source: SourceKey,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            store,
            source,
            schema: None,
            mode: TransactionMode::Auto,
            session: SharedSession::default(),
            runtime: Tokio::handle(cx),
            closed: CancellationToken::new(),
            state: State::default(),
            pending: 0,
            idle_task: Task::ready(()),
            _subscription: None,
        }
    }

    pub fn source(&self) -> &SourceKey {
        &self.source
    }

    pub fn is_open(&self) -> bool {
        self.state.is_open
    }

    pub fn is_busy(&self) -> bool {
        self.pending > 0
    }

    pub fn is_in_transaction(&self) -> bool {
        self.state.is_in_transaction
    }

    pub fn mode(&self) -> TransactionMode {
        self.mode
    }

    pub fn schema(&self) -> Option<&str> {
        self.schema.as_deref()
    }

    /// Runs `work`, connecting first when there is no connection. It runs to its end even when
    /// the returned task is dropped; the token stops it.
    pub fn run<T: Send + 'static>(
        &mut self,
        cancel: CancellationToken,
        work: Work<T>,
        cx: &mut Context<Self>,
    ) -> Task<Result<T>> {
        let store = self.store.clone();
        let source = self.source.clone();
        let is_open = self.state.is_open;
        let setup = SessionSetup {
            schema: self.schema.clone(),
            mode: self.mode,
        };
        let session = self.session.clone();
        let closed = self.closed.clone();
        let runtime = self.runtime.clone();
        self.pending += 1;
        self.idle_task = Task::ready(());
        cx.notify();
        let (sender, receiver) = oneshot::channel();
        cx.spawn(async move |this, cx| {
            let target = if is_open {
                Ok(None)
            } else {
                match store.update(cx, |store, cx| store.target(&source, cx)) {
                    Ok(target) => target.await.map(Some),
                    Err(error) => Err(error),
                }
            };
            let (state, result) = match target {
                Ok(target) => {
                    // Closing the connection stops what runs on it.
                    let running = run_apart(&runtime, {
                        let session = session.clone();
                        move || async move {
                            let mut work =
                                pin!(run_on(session, target, setup, work, cancel.clone()));
                            tokio::select! {
                                outcome = &mut work => outcome,
                                () = closed.cancelled() => {
                                    cancel.cancel();
                                    work.await
                                }
                            }
                        }
                    });
                    match running.await {
                        Ok((state, result)) => (state, result.map_err(anyhow::Error::from)),
                        Err(error) => (State::default(), Err(anyhow!(error))),
                    }
                }
                Err(error) => (State::default(), Err(error)),
            };
            let result = this
                .update(cx, |this, cx| this.finish(&session, state, result, cx))
                .unwrap_or_else(Err);
            // Nobody waits any more when the view was closed.
            sender.send(result).ok();
        })
        .detach();
        cx.spawn(async move |_, _| receiver.await?)
    }

    fn finish<T>(
        &mut self,
        session: &SharedSession,
        state: State,
        result: Result<T>,
        cx: &mut Context<Self>,
    ) -> Result<T> {
        self.pending = self.pending.saturating_sub(1);
        cx.notify();
        // The connection was closed meanwhile, and there may be another one.
        if !Arc::ptr_eq(session, &self.session) {
            return result;
        }
        let lost_transaction = self.state.is_in_transaction && !state.is_open;
        self.state = state;
        if self.pending == 0 && state.is_open && !state.is_in_transaction {
            self.idle_task = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(IDLE_TIME).await;
                // The view is gone, and the connection with it.
                this.update(cx, |this, cx| this.close(cx)).ok();
            });
        }
        result.map_err(|error| {
            if lost_transaction {
                anyhow!(
                    "{error:#}. The connection was lost, and its open transaction was rolled back."
                )
            } else {
                error
            }
        })
    }

    /// Stops what is running and closes the connection. The server rolls an open transaction back.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.disconnect();
        self.state = State::default();
        self.idle_task = Task::ready(());
        cx.notify();
    }

    fn disconnect(&mut self) {
        std::mem::take(&mut self.closed).cancel();
        let session = std::mem::take(&mut self.session);
        run_apart(&self.runtime, move || async move {
            if let Some(session) = session.lock().await.take() {
                session.close().await;
            }
        });
    }

    pub fn set_schema(&mut self, schema: String, cx: &mut Context<Self>) -> Task<Result<()>> {
        self.schema = Some(schema.clone());
        cx.notify();
        if !self.state.is_open {
            return Task::ready(Ok(()));
        }
        let work: Work<()> =
            Box::new(move |session, _| Box::pin(async move { session.use_schema(&schema).await }));
        self.run(CancellationToken::new(), work, cx)
    }

    pub fn set_mode(&mut self, mode: TransactionMode, cx: &mut Context<Self>) -> Task<Result<()>> {
        if !self.state.is_open {
            self.mode = mode;
            cx.notify();
            return Task::ready(Ok(()));
        }
        let work: Work<()> =
            Box::new(move |session, _| Box::pin(session.set_transaction_mode(mode)));
        let task = self.run(CancellationToken::new(), work, cx);
        cx.spawn(async move |this, cx| {
            task.await?;
            this.update(cx, |this, cx| {
                this.mode = mode;
                cx.notify();
            })
        })
    }

    pub fn finish_transaction(&mut self, commit: bool, cx: &mut Context<Self>) -> Task<Result<()>> {
        let work: Work<()> =
            Box::new(move |session, _| Box::pin(session.finish_transaction(commit)));
        self.run(CancellationToken::new(), work, cx)
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.disconnect();
    }
}

/// Whether `error` says that the server refused the user or the password.
pub fn is_authentication_error(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<database::Error>()
        .is_some_and(|error| error.kind == ErrorKind::Authentication)
}

pub fn is_cancelled(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<database::Error>()
        .is_some_and(|error| error.kind == ErrorKind::Cancelled)
}
