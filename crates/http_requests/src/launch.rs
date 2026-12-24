//! What one press of a run button sends: a request, the requests a `run` line names, or all of a
//! file, one after the other.

use crate::env::Environments;
use crate::parse::{self, HttpRequestBlock};
use crate::{
    CancellationToken, Error, Globals, History, HistoryEntry, HttpExchange, Result, RunInput,
    resolve_run_cancellable, run,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A request file as the editor shows it.
#[derive(Clone, Debug, Default)]
pub struct Source {
    /// `None` for text that was never saved.
    pub file: Option<PathBuf>,
    pub root: Option<PathBuf>,
    pub text: String,
}

#[derive(Debug)]
pub enum Progress {
    Sending {
        method: String,
        /// As written, with its variables.
        url: String,
    },
    Finished {
        exchange: Box<HttpExchange>,
        /// The entries of the history with this exchange, or why it could not be saved. `None`
        /// when there is no history to save it to.
        saved: Option<Result<Vec<HistoryEntry>>>,
    },
}

pub struct Launch<'a> {
    pub client: &'a reqwest::Client,
    pub source: Source,
    /// Which entry of the file to run, or all of them.
    pub index: Option<u32>,
    /// The selected environment, which is ignored when it no longer exists.
    pub environment: Option<String>,
    pub history: Option<Arc<History>>,
    /// The variables that the scripts of the project share.
    pub globals: Globals,
    pub cancel: &'a CancellationToken,
}

impl Launch<'_> {
    /// Stops at the first request that cannot be prepared. A request that gets no response is an
    /// exchange with an error and does not stop the ones after it.
    pub async fn run(self, mut on_progress: impl FnMut(Progress)) -> Result<()> {
        let Source { file, root, text } = self.source.clone();
        let cancel = self.cancel.clone();
        let (blocks, names) = blocking(move || {
            Ok((
                parse::parse_blocks(&text, &cancel)?,
                Environments::load(file.as_deref(), root.as_deref())?.names(),
            ))
        })
        .await?;
        let environment = self
            .environment
            .as_deref()
            .filter(|environment| names.iter().any(|name| name == environment));
        let selected: Vec<&HttpRequestBlock> = blocks
            .iter()
            .filter(|block| self.index.is_none_or(|index| index == block.index))
            .collect();
        if selected.is_empty() {
            return Err(Error::not_found("there is no request to run"));
        }
        for block in selected {
            if block.kind == "run" {
                self.run_directive(block, environment, &mut on_progress)
                    .await?;
            } else {
                let input = RunInput::new(
                    &self.source.text,
                    block.index,
                    self.source.file.as_deref(),
                    self.source.root.as_deref(),
                    environment,
                );
                self.send(input, block, &mut on_progress).await?;
            }
        }
        Ok(())
    }

    async fn run_directive(
        &self,
        directive: &HttpRequestBlock,
        environment: Option<&str>,
        on_progress: &mut impl FnMut(Progress),
    ) -> Result<()> {
        let Source { file, root, text } = self.source.clone();
        let index = directive.index;
        let cancel = self.cancel.clone();
        let steps = blocking(move || {
            let steps =
                resolve_run_cancellable(file.as_deref(), &text, index, root.as_deref(), &cancel)?;
            steps
                .into_iter()
                .map(|step| {
                    let block = parse::parse_blocks(&step.text, &cancel)?
                        .into_iter()
                        .find(|block| block.index == step.index)
                        .ok_or_else(|| Error::not_found("a request of the run line is gone"))?;
                    Ok((step, block))
                })
                .collect::<Result<Vec<_>>>()
        })
        .await?;
        for (step, block) in &steps {
            let input = RunInput {
                text: &step.text,
                index: step.index,
                file: Some(&step.file),
                root: self.source.root.as_deref(),
                env: environment,
                overrides: &step.overrides,
                env_file: self.source.file.as_deref(),
            };
            self.send(input, block, on_progress).await?;
        }
        Ok(())
    }

    async fn send(
        &self,
        input: RunInput<'_>,
        block: &HttpRequestBlock,
        on_progress: &mut impl FnMut(Progress),
    ) -> Result<()> {
        if self.cancel.is_cancelled() {
            return Err(Error::cancelled());
        }
        on_progress(Progress::Sending {
            method: block.method.clone(),
            url: block.url.clone(),
        });
        let (exchange, changes) =
            run(self.client, input, &self.globals.snapshot(), self.cancel).await?;
        self.globals.apply(&changes);
        let exchange = Box::new(exchange);
        let (exchange, saved) = match self.history.clone() {
            Some(history) => {
                blocking(move || {
                    let saved = history.add(&exchange);
                    Ok((exchange, Some(saved)))
                })
                .await?
            }
            None => (exchange, None),
        };
        on_progress(Progress::Finished { exchange, saved });
        Ok(())
    }
}

/// The names of the environments of `file`, and those of the variables that `environment` has.
pub fn environment_names(
    file: Option<&Path>,
    root: Option<&Path>,
    environment: Option<&str>,
) -> Result<(Vec<String>, Vec<String>)> {
    let environments = Environments::load(file, root)?;
    let names = environments.names();
    let environment =
        environment.filter(|environment| names.iter().any(|name| name == environment));
    let variables = environments.variables(environment).into_keys().collect();
    Ok((names, variables))
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| Error::internal(error.to_string()))?
}
