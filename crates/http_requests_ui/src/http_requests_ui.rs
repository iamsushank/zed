//! The HTTP Client: running the requests of `.http` files from the editor, and their responses.
//!
//! A request is sent by [`client::HttpClient::run`] only, which only actions and buttons call.

mod body_format;
pub mod client;
mod completion;
mod navigation;
mod panel;
mod references;
mod request_file;
mod syntax;
mod toolbar;

pub use client::HttpClient;
pub use panel::HttpClientPanel;
pub use request_file::RequestFile;
pub use toolbar::HttpClientToolbar;

use anyhow::Result;
use editor::Editor;
use gpui::{App, AppContext, Context, WeakEntity, Window, actions};
use language::{
    BracketPair, BracketPairConfig, LanguageConfig, LanguageMatcher, LanguageName,
    LanguageRegistry, LoadedLanguage,
};
use settings::{RegisterSetting, Settings};
use std::sync::Arc;
use util::ResultExt as _;
use workspace::{Toast, Workspace, notifications::NotificationId};

actions!(
    http_client,
    [
        /// Toggles focus on the HTTP Client tool window.
        ToggleFocus,
        /// Sends the request at the caret.
        RunRequest,
        /// Sends all requests of the file, one after the other.
        RunAllRequests,
        /// Stops the request that is being sent, and the ones that would follow it.
        StopRequest,
        /// Copies the request at the caret as a cURL command, with its variables filled in.
        CopyAsCurl,
        /// Opens the environment file for values to share, creating it when there is none.
        AddPublicEnvironment,
        /// Opens the environment file for secrets, creating it when there is none.
        AddPrivateEnvironment,
        /// Reads the environment files again.
        ReloadEnvironments,
        /// Opens a new request file with an example.
        NewRequest,
        /// Reads the saved responses again.
        ReloadHistory,
        /// Deletes the saved requests and responses of this project.
        ClearHistory,
    ]
);

pub(crate) const LANGUAGE_NAME: &str = "HTTP";
const FILE_EXTENSIONS: [&str; 2] = ["http", "rest"];

const NEW_REQUEST_TEMPLATE: &str = "\
### Example request
# Variables come from http-client.env.json / http-client.private.env.json
# next to this file or in the project root: {{host}}
GET https://example.com/
Accept: application/json

###
";

#[derive(Clone, Copy, Debug, RegisterSetting)]
pub struct HttpClientSettings {
    pub save_history: bool,
}

impl Settings for HttpClientSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        Self {
            save_history: content
                .http_client
                .as_ref()
                .and_then(|content| content.save_history)
                .unwrap_or(true),
        }
    }
}

pub fn init(languages: &LanguageRegistry, cx: &mut App) {
    register_language(languages);
    request_file::init(cx);
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<HttpClientPanel>(window, cx);
        });
        workspace.register_action(|workspace, _: &NewRequest, window, cx| {
            new_request(workspace, window, cx);
        });
        workspace.register_action(|workspace, _: &StopRequest, _, cx| {
            HttpClient::for_project(&workspace.project().clone(), cx)
                .update(cx, |client, cx| client.stop(cx));
        });
        workspace.register_action(|workspace, _: &ReloadHistory, _, cx| {
            HttpClient::for_project(&workspace.project().clone(), cx)
                .update(cx, |client, cx| client.reload_history(cx));
        });
        workspace.register_action(|workspace, _: &ClearHistory, _, cx| {
            HttpClient::for_project(&workspace.project().clone(), cx)
                .update(cx, |client, cx| client.clear_history(cx));
        });
    })
    .detach();
}

fn register_language(languages: &LanguageRegistry) {
    let matcher = Arc::new(LanguageMatcher {
        path_suffixes: FILE_EXTENSIONS.map(Into::into).to_vec(),
        ..LanguageMatcher::default()
    });
    let pair = |start: &str, end: &str| BracketPair {
        start: start.to_owned(),
        end: end.to_owned(),
        close: true,
        surround: true,
        newline: start != "\"",
    };
    let config = LanguageConfig {
        name: LanguageName::new_static(LANGUAGE_NAME),
        matcher: matcher.clone(),
        line_comments: vec!["# ".into(), "// ".into()],
        brackets: BracketPairConfig {
            pairs: vec![
                pair("{", "}"),
                pair("[", "]"),
                pair("(", ")"),
                pair("\"", "\""),
            ],
            ..BracketPairConfig::default()
        },
        ..LanguageConfig::default()
    };
    languages.register_language(
        config.name.clone(),
        None,
        matcher,
        false,
        None,
        Arc::new(move || {
            let config = config.clone();
            Box::pin(async move {
                Ok(LoadedLanguage {
                    config,
                    queries: Default::default(),
                    context_provider: None,
                    toolchain_provider: None,
                    manifest_name: None,
                })
            })
        }),
    );
}

fn new_request(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let project = workspace.project().clone();
    let language = project
        .read(cx)
        .languages()
        .language_for_name(LANGUAGE_NAME);
    cx.spawn_in(window, async move |workspace, cx| {
        let result = async {
            let language = language.await?;
            let buffer = project
                .update(cx, |project, cx| {
                    project.create_buffer(Some(language), true, cx)
                })
                .await?;
            workspace.update_in(cx, |workspace, window, cx| {
                buffer.update(cx, |buffer, cx| {
                    buffer.edit([(0..0, NEW_REQUEST_TEMPLATE)], None, cx);
                });
                let editor =
                    cx.new(|cx| Editor::for_buffer(buffer, Some(project.clone()), window, cx));
                workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
            })
        }
        .await;
        show_error(&workspace, "Cannot create a request file", result, cx);
    })
    .detach();
}

struct HttpClientNotification;

pub(crate) fn show_message(
    workspace: &mut Workspace,
    message: impl Into<String>,
    cx: &mut Context<Workspace>,
) {
    workspace.show_toast(
        Toast::new(
            NotificationId::unique::<HttpClientNotification>(),
            message.into(),
        )
        .autohide(),
        cx,
    );
}

/// Tells the user what went wrong in `result`, after `title`.
pub(crate) fn show_error<T>(
    workspace: &WeakEntity<Workspace>,
    title: &str,
    result: Result<T>,
    cx: &mut impl AppContext,
) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_toast(
                        Toast::new(
                            NotificationId::unique::<HttpClientNotification>(),
                            format!("{title}: {error:#}"),
                        ),
                        cx,
                    );
                })
                .log_err();
            None
        }
    }
}

#[cfg(test)]
mod tests;
