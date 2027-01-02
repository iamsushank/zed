use crate::{
    commit_tooltip::{
        CommitAvatar, blame_entry_timestamp, commit_tag_chips, shallow_boundary_notice,
    },
    commit_view::{
        CommitView, CommitViewOptions, GitBlob, build_buffer, worktree_id_for_repo_path,
    },
    git_tool_window,
};
use anyhow::Context as _;
use editor::{BlameRenderer, Editor, GitBlame, MultiBuffer, annotate, hover_markdown_style};
use git::{
    Oid,
    blame::BlameEntry,
    commit::ParsedCommitMessage,
    repository::{CommitSummary, RepoPath},
};
use gpui::{
    Action, App, ClipboardItem, Context, Entity, Hsla, MouseButton, Pixels, Rems, Render,
    ScrollHandle, Subscription, Task, TextStyle, TextStyleRefinement, UnderlineStyle, WeakEntity,
    Window, prelude::*, rgb,
};
use markdown::{Markdown, MarkdownElement};
use project::{
    git_store::Repository,
    project_settings::{InlineBlameLocation, ProjectSettings},
};
use settings::Settings as _;
use std::sync::Arc;
use theme_settings::ThemeSettings;
use time::{OffsetDateTime, UtcOffset};
use ui::{ContextMenu, CopyButton, Divider, prelude::*, tooltip_container};
use util::{ResultExt as _, paths::PathStyle};
use workspace::{Workspace, notifications::NotifyTaskExt as _};

const GIT_BLAME_GUTTER_MARGIN: Rems = rems(0.5);
const GIT_BLAME_GUTTER_GAP: Rems = rems(0.5);

pub struct GitBlameRenderer;

fn format_blame_text(blame_entry: &BlameEntry, style: settings::GitDateStyle, cx: &App) -> String {
    let timestamp = blame_entry_timestamp(blame_entry, style, cx);
    let author = blame_entry.author.as_deref().unwrap_or_default();
    let summary_enabled = ProjectSettings::get_global(cx)
        .git
        .inline_blame
        .show_commit_summary;

    inline_blame_label(
        blame_entry.sha.is_zero(),
        author,
        &timestamp,
        blame_entry.summary.as_deref().filter(|_| summary_enabled),
    )
}

fn inline_blame_label(
    uncommitted: bool,
    author: &str,
    timestamp: &str,
    summary: Option<&str>,
) -> String {
    if uncommitted {
        return "You, now · Uncommitted changes".to_string();
    }
    match summary {
        Some(summary) => format!("{author}, {timestamp} · {summary}"),
        None => format!("{author}, {timestamp}"),
    }
}

#[derive(Default)]
pub struct GitBlameStatus {
    text: Option<(SharedString, SharedString)>,
    active_editor: Option<Entity<Editor>>,
    _subscriptions: Vec<Subscription>,
}

impl GitBlameStatus {
    fn update(&mut self, editor: Entity<Editor>, _window: &mut Window, cx: &mut Context<Self>) {
        let inline_blame = ProjectSettings::get_global(cx).git.inline_blame;
        let text =
            if inline_blame.enabled && inline_blame.location == InlineBlameLocation::StatusBar {
                editor
                    .update(cx, |editor, cx| editor.active_git_blame_entry(cx))
                    .map(|blame_entry| {
                        (
                            format_blame_text(&blame_entry, inline_blame.date_style, cx).into(),
                            format_blame_text(&blame_entry, settings::GitDateStyle::Absolute, cx)
                                .into(),
                        )
                    })
            } else {
                None
            };

        if text != self.text {
            self.text = text;
            cx.notify();
        }
    }
}

impl Render for GitBlameStatus {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let inline_blame = ProjectSettings::get_global(cx).git.inline_blame;
        if !inline_blame.enabled || inline_blame.location != InlineBlameLocation::StatusBar {
            return div();
        }

        div().when_some(self.text.clone(), |el, (text, tooltip)| {
            el.child(
                Button::new("git-blame-status", text)
                    .label_size(LabelSize::Small)
                    .start_icon(
                        Icon::new(IconName::FileGit)
                            .size(IconSize::Small)
                            .color(Color::Hint),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(editor) = this.active_editor.clone() {
                            let focus_handle = gpui::Focusable::focus_handle(editor.read(cx), cx);
                            focus_handle.dispatch_action(
                                &editor::actions::OpenGitBlameCommit,
                                window,
                                cx,
                            );
                        }
                    }))
                    .tooltip(ui::Tooltip::text(tooltip)),
            )
        })
    }
}

impl workspace::StatusItemView for GitBlameStatus {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn workspace::item::ItemHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = active_pane_item.and_then(|item| item.act_as::<Editor>(cx)) {
            self.active_editor = Some(editor.clone());
            self._subscriptions = vec![cx.observe_in(&editor, window, Self::update)];
            self.update(editor, window, cx);
        } else {
            self.text = None;
            self.active_editor = None;
            self._subscriptions.clear();
            cx.notify();
        }
    }

    fn hide_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        None
    }
}

// The annotate colors and their strength follow OpenIDEA, ordered from the oldest commit of a
// file to the newest.
const ANNOTATE_PALETTE: [u32; 9] = [
    0x3574f0, 0x955ae0, 0x3b92b8, 0x24a394, 0xc84d8f, 0xe08855, 0xb08b14, 0x5fad65, 0xa1a359,
];
const ANNOTATE_TINT_STRENGTH: f32 = 0.4;

fn annotate_hue(recency: f32) -> Hsla {
    let position = recency.clamp(0.0, 1.0) * (ANNOTATE_PALETTE.len() - 1) as f32;
    let color_at = |index: usize| {
        let last = ANNOTATE_PALETTE.len() - 1;
        Hsla::from(rgb(ANNOTATE_PALETTE[index.min(last)]))
    };
    let index = position.floor() as usize;
    color_at(index).blend(color_at(index + 1).opacity(position.fract()))
}

impl BlameRenderer for GitBlameRenderer {
    fn max_author_length(&self) -> usize {
        annotate::ANNOTATE_AUTHOR_COLUMN_CHARS
    }

    fn max_timestamp_width(&self, _cx: &App) -> usize {
        annotate::ANNOTATE_DATE_COLUMN_CHARS
    }

    fn blame_entry_non_text_width(&self, window: &Window, _cx: &App) -> Pixels {
        GIT_BLAME_GUTTER_MARGIN.to_pixels(window.rem_size())
            + GIT_BLAME_GUTTER_GAP.to_pixels(window.rem_size()) * 2.
    }

    fn render_blame_entry(
        &self,
        style: &TextStyle,
        blame_entry: BlameEntry,
        details: Option<ParsedCommitMessage>,
        tag_names: Vec<SharedString>,
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        editor: Entity<Editor>,
        ix: usize,
        _sha_color: Hsla,
        commit_recency: Option<f32>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let options = annotate::AnnotateOptions::ensure_loaded(cx);
        let uncommitted = blame_entry.sha.is_zero();
        let timestamp = if uncommitted || !options.columns.date {
            String::new()
        } else {
            format_annotate_gutter_date(&blame_entry)
        };
        let author_name = blame_entry.author.as_deref().unwrap_or("");
        let name = if uncommitted || !options.columns.author {
            String::new()
        } else {
            util::truncate_and_trailoff(
                &annotate::short_author_name_with_style(author_name, options.names),
                annotate::ANNOTATE_AUTHOR_COLUMN_CHARS,
            )
        };
        let revision = if !uncommitted && options.columns.revision {
            blame_entry.sha.display_short()
        } else {
            String::new()
        };
        let blame = editor.read(cx).blame().cloned();
        let is_highlighted = blame
            .as_ref()
            .is_some_and(|blame| blame.read(cx).highlighted_sha() == Some(blame_entry.sha));
        let commit_tint = match options.colors {
            annotate::AnnotateColors::Hide => None,
            annotate::AnnotateColors::Order => commit_recency.map(|recency| {
                cx.theme()
                    .colors()
                    .editor_gutter_background
                    .blend(annotate_hue(recency).opacity(ANNOTATE_TINT_STRENGTH))
            }),
            annotate::AnnotateColors::Author => blame
                .as_ref()
                .and_then(|blame| blame.read(cx).author_color_index(blame_entry.sha))
                .map(|index| {
                    let color = ANNOTATE_PALETTE[index % ANNOTATE_PALETTE.len()];
                    cx.theme()
                        .colors()
                        .editor_gutter_background
                        .blend(Hsla::from(rgb(color)).opacity(ANNOTATE_TINT_STRENGTH))
                }),
        };

        Some(
            div()
                .w_full()
                .h_full()
                .when_some(commit_tint, |this, color| this.bg(color))
                .child(
                    h_flex()
                        .id(("blame", ix))
                        .w_full()
                        .h_full()
                        .px_1()
                        .gap_2()
                        .font(style.font())
                        .line_height(style.line_height)
                        .text_color(cx.theme().colors().text_muted)
                        .when(is_highlighted, |this| {
                            this.bg(cx.theme().colors().element_selected)
                        })
                        .when(options.columns.revision, |this| {
                            this.child(
                                div()
                                    .w(rems(annotate::ANNOTATE_REVISION_COLUMN_CHARS as f32 * 0.6))
                                    .overflow_hidden()
                                    .child(revision),
                            )
                        })
                        .when(options.columns.date, |this| {
                            this.child(
                                div()
                                    .w(rems(annotate::ANNOTATE_DATE_COLUMN_CHARS as f32 * 0.6))
                                    .child(timestamp),
                            )
                        })
                        .when(options.columns.author, |this| {
                            this.child(
                                div()
                                    .w(rems(annotate::ANNOTATE_AUTHOR_COLUMN_CHARS as f32 * 0.55))
                                    .overflow_hidden()
                                    .child(name),
                            )
                        })
                        .hover(|style| style.bg(cx.theme().colors().element_hover))
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Right, {
                            let blame_entry = blame_entry.clone();
                            let details = details.clone();
                            let editor = editor.clone();
                            let repository = repository.clone();
                            let workspace = workspace.clone();
                            move |event, window, cx| {
                                cx.stop_propagation();

                                deploy_blame_entry_context_menu(
                                    &blame_entry,
                                    details.as_ref(),
                                    editor.clone(),
                                    repository.clone(),
                                    workspace.clone(),
                                    event.position,
                                    window,
                                    cx,
                                );
                            }
                        })
                        .on_click({
                            let blame_entry = blame_entry.clone();
                            let details = details.clone();
                            let editor = editor.clone();
                            let repository = repository.clone();
                            let workspace = workspace.clone();
                            move |event, window, cx| {
                                deploy_blame_entry_context_menu(
                                    &blame_entry,
                                    details.as_ref(),
                                    editor.clone(),
                                    repository.clone(),
                                    workspace.clone(),
                                    event.position(),
                                    window,
                                    cx,
                                );
                            }
                        })
                        .when(
                            !uncommitted && !editor.read(cx).has_mouse_context_menu(),
                            |el| {
                                el.hoverable_tooltip({
                                    let blame_entry = blame_entry.clone();
                                    let details = details.clone();
                                    let tag_names = tag_names.clone();
                                    let repository = repository.clone();
                                    let workspace = workspace.clone();
                                    move |_window, cx| {
                                        cx.new(|cx| {
                                            AnnotateCommitPopup::new(
                                                &blame_entry,
                                                details.clone(),
                                                tag_names.clone(),
                                                repository.clone(),
                                                workspace.clone(),
                                                cx,
                                            )
                                        })
                                        .into()
                                    }
                                })
                            },
                        ),
                )
                .into_any(),
        )
    }

    fn render_inline_blame_entry(
        &self,
        style: &TextStyle,
        blame_entry: BlameEntry,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let text = format_blame_text(
            &blame_entry,
            ProjectSettings::get_global(cx).git.inline_blame.date_style,
            cx,
        );

        Some(
            h_flex()
                .id("inline-blame")
                .w_full()
                .font(style.font())
                .text_color(cx.theme().colors().text_placeholder)
                .line_height(style.line_height)
                .child(text)
                .into_any(),
        )
    }

    fn render_blame_entry_popover(
        &self,
        blame: BlameEntry,
        scroll_handle: ScrollHandle,
        details: Option<ParsedCommitMessage>,
        tag_names: Vec<SharedString>,
        markdown: Entity<Markdown>,
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let commit_time = blame
            .committer_time
            .and_then(|t| OffsetDateTime::from_unix_timestamp(t).ok())
            .unwrap_or(OffsetDateTime::now_utc());

        let sha = blame.sha.to_string().into();
        let author: SharedString = blame
            .author
            .clone()
            .unwrap_or("<no name>".to_string())
            .into();
        let author_email = blame.author_mail.as_deref().unwrap_or_default();
        let author_email_for_avatar = blame.author_mail.as_ref().map(|email| {
            SharedString::from(
                email
                    .trim_start_matches('<')
                    .trim_end_matches('>')
                    .to_string(),
            )
        });
        let avatar = CommitAvatar::new(
            &sha,
            author_email_for_avatar,
            details.as_ref().and_then(|it| it.remote.as_ref()),
        )
        .render(window, cx);

        let short_commit_id = sha
            .get(..git::SHORT_SHA_LENGTH)
            .map(|sha| sha.to_string().into())
            .unwrap_or_else(|| sha.clone());
        let absolute_timestamp = crate::git_timestamp::format_git_timestamp(
            commit_time,
            time_format::TimestampFormat::MediumAbsolute,
            cx,
        );
        let link_color = cx.theme().colors().text_accent;
        let markdown_style = {
            let mut style = hover_markdown_style(window, cx);
            style.link.refine(&TextStyleRefinement {
                color: Some(link_color),
                underline: Some(UnderlineStyle {
                    color: Some(link_color.opacity(0.4)),
                    thickness: px(1.0),
                    ..Default::default()
                }),
                ..Default::default()
            });
            style
        };

        let message = details
            .as_ref()
            .map(|_| {
                MarkdownElement::new(markdown.clone(), markdown_style)
                    .scroll_handle(scroll_handle.clone())
                    .into_any()
            })
            .unwrap_or("<no commit message>".into_any());

        let pull_request = details
            .as_ref()
            .and_then(|details| details.pull_request.clone());

        let ui_font_size = ThemeSettings::get_global(cx).ui_font_size(cx);
        let message_max_height = window.line_height() * 12 + (ui_font_size / 0.4);
        let commit_summary = CommitSummary {
            sha: sha.clone(),
            subject: details
                .as_ref()
                .and_then(|details| {
                    Some(
                        details
                            .message
                            .split('\n')
                            .next()?
                            .trim_end()
                            .to_string()
                            .into(),
                    )
                })
                .unwrap_or_default(),
            commit_timestamp: commit_time.unix_timestamp(),
            author_name: author.clone(),
            has_parent: false,
        };
        let boundary_notice = blame
            .boundary
            .then(|| shallow_boundary_notice(repository.clone(), workspace.clone(), window, cx))
            .flatten();

        Some(
            tooltip_container(cx, |this, cx| {
                this.occlude()
                    .on_mouse_move(|_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        v_flex()
                            .w(gpui::rems(30.))
                            .child(
                                h_flex()
                                    .pb_1()
                                    .gap_2()
                                    .overflow_x_hidden()
                                    .flex_wrap()
                                    .border_b_1()
                                    .border_color(cx.theme().colors().border_variant)
                                    .child(avatar)
                                    .child(author)
                                    .when(!author_email.is_empty(), |this| {
                                        this.child(
                                            div()
                                                .text_color(cx.theme().colors().text_muted)
                                                .child(author_email.to_owned()),
                                        )
                                    }),
                            )
                            .children(boundary_notice)
                            .child(
                                div()
                                    .id("inline-blame-commit-message")
                                    .track_scroll(&scroll_handle)
                                    .py_1p5()
                                    .max_h(message_max_height)
                                    .overflow_y_scroll()
                                    .child(message),
                            )
                            .child(
                                h_flex()
                                    .text_color(cx.theme().colors().text_muted)
                                    .w_full()
                                    .justify_between()
                                    .pt_1()
                                    .gap_1()
                                    .flex_wrap()
                                    .border_t_1()
                                    .border_color(cx.theme().colors().border_variant)
                                    .child(absolute_timestamp)
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .min_w_0()
                                            .children(commit_tag_chips(&tag_names))
                                            .when_some(pull_request, |this, pr| {
                                                this.child(
                                                    Button::new(
                                                        "pull-request-button",
                                                        format!("#{}", pr.number),
                                                    )
                                                    .color(Color::Muted)
                                                    .start_icon(
                                                        Icon::new(IconName::PullRequest)
                                                            .size(IconSize::Small)
                                                            .color(Color::Muted),
                                                    )
                                                    .on_click(move |_, _, cx| {
                                                        cx.stop_propagation();
                                                        cx.open_url(pr.url.as_str())
                                                    }),
                                                )
                                                .child(Divider::vertical())
                                            })
                                            .child(
                                                Button::new(
                                                    "commit-sha-button",
                                                    short_commit_id.clone(),
                                                )
                                                .color(Color::Muted)
                                                .start_icon(
                                                    Icon::new(IconName::FileGit)
                                                        .size(IconSize::Small)
                                                        .color(Color::Muted),
                                                )
                                                .on_click(move |_, window, cx| {
                                                    CommitView::open(
                                                        commit_summary.sha.clone().into(),
                                                        repository.downgrade(),
                                                        workspace.clone(),
                                                        CommitViewOptions {
                                                            reveal_file: RepoPath::new(
                                                                &blame.filename,
                                                            )
                                                            .ok(),
                                                            ..Default::default()
                                                        },
                                                        window,
                                                        cx,
                                                    );
                                                    cx.stop_propagation();
                                                }),
                                            )
                                            .child(Divider::vertical())
                                            .child(
                                                CopyButton::new("copy-blame-sha", sha.to_string())
                                                    .tooltip_label("Copy SHA"),
                                            ),
                                    ),
                            ),
                    )
            })
            .into_any_element(),
        )
    }

    fn open_blame_commit(
        &self,
        blame_entry: BlameEntry,
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) {
        CommitView::open(
            blame_entry.sha.to_string(),
            repository.downgrade(),
            workspace,
            CommitViewOptions {
                reveal_file: RepoPath::new(&blame_entry.filename).ok(),
                ..Default::default()
            },
            window,
            cx,
        )
    }

    fn open_blame_revision(
        &self,
        path: RepoPath,
        revision: Oid,
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) {
        open_buffer_blame_at_revision(repository, workspace, path, revision, window, cx);
    }
}

fn format_annotate_gutter_date(blame_entry: &BlameEntry) -> String {
    let Ok(timestamp) = blame_entry.author_offset_date_time() else {
        return String::new();
    };
    let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
    let local = timestamp.to_offset(offset);
    let now = OffsetDateTime::now_utc().to_offset(offset);
    let today = now.date();
    let yesterday = today.previous_day().unwrap_or(today);
    annotate::format_annotate_day(
        local.year(),
        u8::from(local.month()),
        local.day(),
        local.date() == today,
        local.date() == yesterday,
    )
}

struct AnnotateCommitPopup {
    blame_entry: BlameEntry,
    details: Option<ParsedCommitMessage>,
    tag_names: Vec<SharedString>,
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
    markdown: Entity<Markdown>,
    scroll_handle: ScrollHandle,
    changed_files: Option<usize>,
    _load_changed_files: Task<()>,
}

impl AnnotateCommitPopup {
    fn new(
        blame_entry: &BlameEntry,
        details: Option<ParsedCommitMessage>,
        tag_names: Vec<SharedString>,
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let markdown = cx.new(|cx| {
            Markdown::new(
                details
                    .as_ref()
                    .map(|message| message.message.clone())
                    .unwrap_or_default(),
                None,
                None,
                cx,
            )
        });
        let sha = blame_entry.sha.to_string();
        let load_changed_files = repository.update(cx, |repository, cx| {
            repository.load_commit_diff(sha, false, cx)
        });
        let load_changed_files = cx.spawn(async move |this, cx| {
            let changed_files = match load_changed_files.await {
                Ok(diff) => Some(diff.files.len()),
                Err(_) => None,
            };
            this.update(cx, |this, cx| {
                this.changed_files = changed_files;
                cx.notify();
            })
            .log_err();
        });

        Self {
            blame_entry: blame_entry.clone(),
            details,
            tag_names,
            repository,
            workspace,
            markdown,
            scroll_handle: ScrollHandle::new(),
            changed_files: None,
            _load_changed_files: load_changed_files,
        }
    }
}

impl Render for AnnotateCommitPopup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sha = self.blame_entry.sha.to_string();
        let author = self
            .blame_entry
            .author
            .clone()
            .unwrap_or_else(|| "<no name>".to_string());
        let author_email = self.blame_entry.author_mail.clone().unwrap_or_default();
        let date = format_annotate_gutter_date(&self.blame_entry);
        let markdown_style = hover_markdown_style(window, cx);
        let message = if self.details.is_some() {
            MarkdownElement::new(self.markdown.clone(), markdown_style)
                .scroll_handle(self.scroll_handle.clone())
                .into_any()
        } else {
            div()
                .child(
                    self.blame_entry
                        .summary
                        .clone()
                        .unwrap_or_else(|| "<no commit message>".to_string()),
                )
                .into_any()
        };
        let changed_files = match self.changed_files {
            Some(1) => "1 changed file".to_string(),
            Some(count) => format!("{count} changed files"),
            None => "Loading changed files…".to_string(),
        };
        let previous_revision = self.blame_entry.previous_revision_target();
        let tag_names = self.tag_names.clone();
        let repository = self.repository.clone();
        let workspace = self.workspace.clone();
        let filename = self.blame_entry.filename.clone();
        let message_max_height = window.line_height() * 8;

        tooltip_container(cx, move |this, cx| {
            this.occlude()
                .on_mouse_move(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    v_flex()
                        .w(rems(30.))
                        .gap_1()
                        .child(div().child(format!("commit {sha}")))
                        .child(div().child(format!(
                            "Author: {author}{}",
                            if author_email.is_empty() {
                                String::new()
                            } else {
                                format!(" {author_email}")
                            }
                        )))
                        .child(div().child(format!("Date: {date}")))
                        .child(
                            div()
                                .id("annotate-commit-message")
                                .max_h(message_max_height)
                                .overflow_y_scroll()
                                .child(message),
                        )
                        .child(
                            div()
                                .text_color(cx.theme().colors().text_muted)
                                .child(changed_files),
                        )
                        .children(commit_tag_chips(&tag_names))
                        .child(
                            h_flex()
                                .gap_1()
                                .flex_wrap()
                                .pt_1()
                                .child({
                                    let sha = sha.clone();
                                    let repository = repository.clone();
                                    let workspace = workspace.clone();
                                    let filename = filename.clone();
                                    Button::new(
                                        "annotate-show-diff",
                                        annotate::AnnotatePopupAction::ShowDiff.label(),
                                    )
                                    .on_click(
                                        move |_, window, cx| {
                                            CommitView::open(
                                                sha.clone(),
                                                repository.downgrade(),
                                                workspace.clone(),
                                                CommitViewOptions {
                                                    reveal_file: RepoPath::new(&filename).ok(),
                                                    ..Default::default()
                                                },
                                                window,
                                                cx,
                                            );
                                        },
                                    )
                                })
                                .child({
                                    let sha = sha.clone();
                                    Button::new(
                                        "annotate-copy-revision",
                                        annotate::AnnotatePopupAction::CopyRevisionNumber.label(),
                                    )
                                    .on_click(
                                        move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                sha.clone(),
                                            ));
                                        },
                                    )
                                })
                                .when_some(previous_revision, |this, (revision, path)| {
                                    let repository = repository.clone();
                                    let workspace = workspace.clone();
                                    this.child(
                                        Button::new(
                                            "annotate-previous-revision",
                                            annotate::AnnotatePopupAction::AnnotatePreviousRevision
                                                .label(),
                                        )
                                        .on_click(
                                            move |_, window, cx| {
                                                open_buffer_blame_at_revision(
                                                    repository.clone(),
                                                    workspace.clone(),
                                                    path.clone(),
                                                    revision,
                                                    window,
                                                    cx,
                                                );
                                            },
                                        ),
                                    )
                                })
                                .child({
                                    let sha = sha.clone();
                                    let workspace = workspace.clone();
                                    Button::new(
                                        "annotate-show-in-log",
                                        annotate::AnnotatePopupAction::ShowInGitLog.label(),
                                    )
                                    .on_click(
                                        move |_, window, cx| {
                                            git_tool_window::show_commit_in_git_log(
                                                sha.clone(),
                                                workspace.clone(),
                                                window,
                                                cx,
                                            );
                                        },
                                    )
                                }),
                        ),
                )
        })
    }
}

fn deploy_blame_entry_context_menu(
    blame_entry: &BlameEntry,
    details: Option<&ParsedCommitMessage>,
    editor: Entity<Editor>,
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
    position: gpui::Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let show_git_blame_gutter = editor.read(cx).show_git_blame_gutter();
    let options = annotate::AnnotateOptions::ensure_loaded(cx);
    let editor_for_menu = editor.clone();
    let context_menu = ContextMenu::build(window, cx, move |menu, _, _| {
        let sha = format!("{}", blame_entry.sha);
        let blame_previous_revision = blame_entry.previous_revision_target();
        let filename = blame_entry.filename.clone();
        menu.on_blur_subscription(Subscription::new(|| {}))
            .entry(
                annotate::annotate_toggle_label(show_git_blame_gutter),
                Some(git::Blame.boxed_clone()),
                {
                    let editor = editor_for_menu.clone();
                    move |window, cx| {
                        editor.update(cx, |editor, cx| {
                            editor.toggle_git_blame(&git::Blame, window, cx);
                        });
                    }
                },
            )
            .entry(annotate::AnnotatePopupAction::ShowDiff.label(), None, {
                let sha = sha.clone();
                let repository = repository.clone();
                let workspace = workspace.clone();
                move |window, cx| {
                    CommitView::open(
                        sha.clone(),
                        repository.downgrade(),
                        workspace.clone(),
                        CommitViewOptions {
                            reveal_file: RepoPath::new(&filename).ok(),
                            ..Default::default()
                        },
                        window,
                        cx,
                    );
                }
            })
            .entry(
                annotate::AnnotatePopupAction::CopyRevisionNumber.label(),
                None,
                {
                    let sha = sha.clone();
                    move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(sha.clone()));
                    }
                },
            )
            .separator()
            .when_some(blame_previous_revision, |this, (revision, path)| {
                let repository = repository.clone();
                let workspace = workspace.clone();
                this.entry(
                    annotate::AnnotatePopupAction::AnnotatePreviousRevision.label(),
                    None,
                    move |window, cx| {
                        open_buffer_blame_at_revision(
                            repository.clone(),
                            workspace.clone(),
                            path.clone(),
                            revision,
                            window,
                            cx,
                        );
                    },
                )
            })
            .entry(annotate::AnnotatePopupAction::ShowInGitLog.label(), None, {
                let workspace = workspace.clone();
                move |window, cx| {
                    git_tool_window::show_commit_in_git_log(
                        sha.clone(),
                        workspace.clone(),
                        window,
                        cx,
                    );
                }
            })
            .when_some(
                details.and_then(|details| details.permalink.clone()),
                |this, url| {
                    this.entry("Open Commit Permalink", None, move |_, cx| {
                        cx.open_url(url.as_str())
                    })
                },
            )
            .separator()
            .submenu("Options", move |mut submenu, _, _| {
                for column in annotate::AnnotateColumn::all() {
                    let shown = options.columns.is_shown(column);
                    let disabled = shown && !options.columns.can_hide(column);
                    submenu = submenu.toggleable_entry_disabled_when(
                        column.label(),
                        shown,
                        disabled,
                        ui::IconPosition::Start,
                        None,
                        move |_, cx| {
                            annotate::AnnotateOptions::update(cx, |opts| {
                                opts.columns.set_column(column, !shown)
                            });
                        },
                    );
                }
                let current_colors = options.colors;
                let blame_options = options.blame();
                let current_names = options.names;
                submenu
                    .submenu("Colors", move |mut colors_menu, _, _| {
                        for mode in annotate::AnnotateColors::all() {
                            colors_menu = colors_menu.toggleable_entry(
                                mode.label(),
                                current_colors == mode,
                                ui::IconPosition::Start,
                                None,
                                move |_, cx| {
                                    annotate::AnnotateOptions::update(cx, |opts| {
                                        if opts.colors == mode {
                                            return false;
                                        }
                                        opts.colors = mode;
                                        true
                                    });
                                },
                            );
                        }
                        colors_menu
                    })
                    .submenu("Names", move |mut names_menu, _, _| {
                        for style in annotate::AnnotateNames::all() {
                            names_menu = names_menu.toggleable_entry(
                                style.label(),
                                current_names == style,
                                ui::IconPosition::Start,
                                None,
                                move |_, cx| {
                                    annotate::AnnotateOptions::update(cx, |opts| {
                                        if opts.names == style {
                                            return false;
                                        }
                                        opts.names = style;
                                        true
                                    });
                                },
                            );
                        }
                        names_menu
                    })
                    .separator()
                    .toggleable_entry(
                        "Ignore Whitespaces",
                        blame_options.ignore_whitespace,
                        ui::IconPosition::Start,
                        None,
                        move |_, cx| {
                            annotate::AnnotateOptions::update(cx, |options| {
                                options.ignore_whitespace = !options.ignore_whitespace;
                                true
                            });
                        },
                    )
                    .toggleable_entry(
                        "Detect Movements Within File",
                        blame_options.movement != git::blame::BlameMovement::None,
                        ui::IconPosition::Start,
                        None,
                        move |_, cx| {
                            annotate::AnnotateOptions::update(cx, |options| {
                                options.toggle_movement_within_file();
                                true
                            });
                        },
                    )
                    .toggleable_entry(
                        "Detect Movements Across Files",
                        blame_options.movement == git::blame::BlameMovement::AcrossFiles,
                        ui::IconPosition::Start,
                        None,
                        move |_, cx| {
                            annotate::AnnotateOptions::update(cx, |options| {
                                options.toggle_movement_across_files();
                                true
                            });
                        },
                    )
            })
    });

    editor.update(cx, move |editor, cx| {
        editor.hide_blame_popover(false, cx);
        editor.deploy_mouse_context_menu(position, context_menu, window, cx);
        cx.notify();
    });
}

fn open_buffer_blame_at_revision(
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
    path: RepoPath,
    revision: Oid,
    window: &mut Window,
    cx: &mut App,
) {
    window
        .spawn(cx, {
            let workspace = workspace.clone();
            async move |cx| {
                let (language_registry, worktree_id) =
                    workspace.read_with(cx, |workspace, cx| {
                        let project = workspace.project().read(cx);
                        (
                            project.languages().clone(),
                            worktree_id_for_repo_path(repository.read(cx), project, &path, cx),
                        )
                    })?;
                let worktree_id = worktree_id.context("project has no worktrees")?;

                let file_name = path
                    .file_name()
                    .map(|name| name.to_string())
                    .unwrap_or_else(|| path.display(PathStyle::local()).to_string());
                let display_name = format!("{file_name} @ {}", revision.display_short());

                let activated_existing = workspace.update_in(cx, |workspace, window, cx| {
                    activate_existing_blame_editor(
                        workspace,
                        &repository,
                        &path,
                        revision,
                        window,
                        cx,
                    )
                })?;
                if activated_existing {
                    return Ok(());
                }

                let (content, blame) = repository
                    .update(cx, |repository, cx| {
                        let options = annotate::AnnotateOptions::ensure_loaded(cx).blame();
                        repository.blame_buffer_at_revision(path.clone(), revision, options, cx)
                    })
                    .await?;

                let file = Arc::new(GitBlob {
                    path: path.clone(),
                    worktree_id,
                    is_deleted: false,
                    is_binary: false,
                    display_name: display_name.clone(),
                }) as Arc<dyn language::File>;

                let buffer = build_buffer(content, file, &language_registry, cx).await?;

                workspace.update_in(cx, |workspace, window, cx| {
                    if activate_existing_blame_editor(
                        workspace,
                        &repository,
                        &path,
                        revision,
                        window,
                        cx,
                    ) {
                        return;
                    }

                    let project = workspace.project().clone();
                    let multi_buffer = cx.new(|cx| MultiBuffer::singleton(buffer.clone(), cx));
                    let editor = cx.new(|cx| {
                        let mut editor = Editor::for_multibuffer(
                            multi_buffer.clone(),
                            Some(project.clone()),
                            window,
                            cx,
                        );
                        editor.set_read_only(true);
                        editor.set_should_serialize(false, cx);
                        editor
                    });
                    let git_blame = cx.new(|cx| {
                        GitBlame::new_static(
                            multi_buffer,
                            project,
                            repository,
                            [(buffer, blame)],
                            Some(revision),
                            cx,
                        )
                    });
                    editor.update(cx, |editor, cx| editor.set_blame(git_blame, window, cx));
                    workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
                })
            }
        })
        .detach_and_notify_err(workspace, window, cx);
}

fn activate_existing_blame_editor(
    workspace: &mut Workspace,
    repository: &Entity<Repository>,
    path: &RepoPath,
    revision: Oid,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    match existing_blame_editor(workspace, repository, path, revision, cx) {
        Some(existing) => {
            workspace.activate_item(&existing, true, true, window, cx);
            true
        }
        None => false,
    }
}

fn existing_blame_editor(
    workspace: &Workspace,
    repository: &Entity<Repository>,
    path: &RepoPath,
    revision: Oid,
    cx: &App,
) -> Option<Entity<Editor>> {
    workspace
        .panes()
        .iter()
        .flat_map(|pane| pane.read(cx).items())
        .find_map(|item| {
            let editor = item.downcast::<Editor>()?;
            let blame = editor.read(cx).blame()?;
            if blame.read(cx).highlighted_sha() != Some(revision) {
                return None;
            }
            let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
            let buffer_id = buffer.read(cx).remote_id();
            if blame.read(cx).repository(cx, buffer_id).as_ref() != Some(repository) {
                return None;
            }
            let file = buffer.read(cx).file()?;
            let blob = (file.as_ref() as &dyn std::any::Any).downcast_ref::<GitBlob>()?;
            (blob.path == *path).then_some(editor)
        })
}

#[cfg(test)]
mod tests {
    use super::inline_blame_label;

    #[test]
    fn inline_blame_reads_as_in_the_design() {
        assert_eq!(
            inline_blame_label(false, "Ada", "2 days ago", Some("Fix the bug")),
            "Ada, 2 days ago · Fix the bug"
        );
        assert_eq!(
            inline_blame_label(false, "Ada", "2 days ago", None),
            "Ada, 2 days ago"
        );
        assert_eq!(
            inline_blame_label(true, "Not Committed Yet", "now", Some("")),
            "You, now · Uncommitted changes"
        );
    }
}
