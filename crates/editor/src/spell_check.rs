//! Underlines possible typos in names, strings, comments and text files, and offers to correct
//! them or to add them to a dictionary.

use std::{
    cell::RefCell,
    ops::{Range, RangeInclusive},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow};
use collections::{HashMap, HashSet};
use gpui::{
    App, AppContext as _, AsyncApp, Entity, HighlightStyle, Hsla, Task, UnderlineStyle, WeakEntity,
    px, rgb,
};
use language::{Buffer, BufferSnapshot, File};
use lsp::LanguageServerId;
use project::{
    CodeAction, LspAction, Project, ProjectPath, ProjectTransaction, WorktreeId,
    project_settings::project_file_in_use,
};
use serde::{Deserialize, Serialize};
use settings::{RegisterSetting, Settings, SettingsContent, SettingsLocation, SettingsStore};
use spell_checker::{SpellScope, Speller, TypoContext};
use task::TaskContext;
use text::{OffsetRangeExt as _, Point, ToOffset as _};
use theme::ActiveTheme as _;
use ui::{Context, Window};
use util::rel_path::RelPath;
use workspace::{Toast, notifications::NotificationId};

use crate::{
    AvailableCodeAction, CodeActionProvider, CodeContextMenu, Editor, HighlightKey, RenameTarget,
    SelectionEffects, SemanticsProvider as _,
    code_context_menus::{CodeActionContents, CodeActionsMenu},
};

const CHECK_DELAY: Duration = Duration::from_millis(800);
const FIRST_CHECK_DELAY: Duration = Duration::from_millis(200);
/// Rows are checked in blocks of this size; one more block than is visible is checked on both
/// sides, so that short scrolls find the typos already underlined.
const CHUNK_ROWS: u32 = 64;
/// Larger files get no code insight.
const MAX_FILE_LEN: usize = 5 * 1024 * 1024;
const MAX_SUGGESTIONS: usize = 8;
/// Languages all of whose text is checked, except for code spans.
const PROSE_LANGUAGES: &[&str] = &[
    "Plain Text",
    "Markdown",
    "MDX",
    "reST",
    "reStructuredText",
    "AsciiDoc",
    "LaTeX",
];

#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct SpellCheckSettings {
    pub enabled: bool,
    pub scope: SpellScope,
    pub words: Arc<[String]>,
    pub custom_dictionaries: Arc<[String]>,
    pub default_dictionary: Arc<str>,
}

impl Settings for SpellCheckSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let spell_check = content.project.spell_check.clone().unwrap();
        Self {
            enabled: spell_check.enabled.unwrap(),
            scope: SpellScope {
                code: spell_check.code.unwrap(),
                literals: spell_check.literals.unwrap(),
                comments: spell_check.comments.unwrap(),
            },
            words: spell_check.words.unwrap().0.into_iter().collect(),
            custom_dictionaries: spell_check
                .custom_dictionaries
                .unwrap()
                .0
                .iter()
                .map(|path| path.trim().to_string())
                .filter(|path| !path.is_empty())
                .collect(),
            default_dictionary: spell_check.default_dictionary.unwrap().into(),
        }
    }
}

impl SpellCheckSettings {
    fn for_file(file: &Arc<dyn File>, cx: &App) -> Self {
        let user_settings = Self::get_global(cx);
        Self {
            // A project must not choose files of the user's machine to read or write.
            custom_dictionaries: user_settings.custom_dictionaries.clone(),
            default_dictionary: user_settings.default_dictionary.clone(),
            ..Self::get(
                Some(SettingsLocation {
                    worktree_id: file.worktree_id(cx),
                    path: file.path().as_ref(),
                }),
                cx,
            )
            .clone()
        }
    }
}

#[derive(Clone, Debug)]
struct FoundTypo {
    range: Range<text::Anchor>,
    word: String,
    context: TypoContext,
}

impl FoundTypo {
    /// Whether the word is still there: it can have been edited since the check.
    fn is_current(&self, buffer: &text::BufferSnapshot) -> bool {
        let range = self.range.to_offset(buffer);
        range.len() == self.word.len()
            && buffer.text_for_range(range).collect::<String>() == self.word
    }
}

type SharedTypos = Rc<RefCell<Vec<FoundTypo>>>;

/// What the found typos depend on.
#[derive(Clone, PartialEq)]
struct CheckedState {
    buffer_version: clock::Global,
    syntax_update_count: usize,
    language: Option<language::LanguageName>,
    settings: SpellCheckSettings,
}

struct CheckedChunks {
    state: CheckedState,
    chunks: HashSet<u32>,
}

pub(super) struct SpellCheck {
    typos: SharedTypos,
    checked: Option<CheckedChunks>,
    edit_pending: bool,
    task: Task<()>,
}

impl Default for SpellCheck {
    fn default() -> Self {
        Self {
            typos: SharedTypos::default(),
            checked: None,
            edit_pending: false,
            task: Task::ready(()),
        }
    }
}

impl SpellCheck {
    /// Counts the typos found so far that are still in the text, off the main thread.
    pub(super) fn typo_counter(
        &self,
    ) -> impl FnOnce(&text::BufferSnapshot) -> usize + Send + use<> {
        let typos = self.typos.borrow().clone();
        move |buffer| typos.iter().filter(|typo| typo.is_current(buffer)).count()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SpellCheckTrigger {
    Edited,
    Scrolled,
    SettingsChanged,
}

struct CheckRequest {
    snapshot: BufferSnapshot,
    range: Range<usize>,
    settings: SpellCheckSettings,
    dictionaries: Vec<PathBuf>,
}

struct RunningCheck {
    state: CheckedState,
    chunks: RangeInclusive<u32>,
    range: Range<text::Anchor>,
    typos: Task<Vec<FoundTypo>>,
}

impl Editor {
    pub(super) fn refresh_spell_check(
        &mut self,
        trigger: SpellCheckTrigger,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, settings)) = self.spell_checked_buffer(cx) else {
            self.clear_spell_check(cx);
            return;
        };
        let delay = match trigger {
            SpellCheckTrigger::Scrolled if self.spell_check.edit_pending => return,
            _ if self.spell_check.checked.is_none() => FIRST_CHECK_DELAY,
            SpellCheckTrigger::Edited => CHECK_DELAY,
            SpellCheckTrigger::Scrolled => Duration::ZERO,
            SpellCheckTrigger::SettingsChanged => {
                if self
                    .spell_check
                    .checked
                    .as_ref()
                    .is_some_and(|checked| checked.state.settings == settings)
                {
                    return;
                }
                Duration::ZERO
            }
        };
        self.spell_check.edit_pending = true;
        self.spell_check.task = cx.spawn_in(window, async move |editor, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let Some(check) = editor
                .update(cx, |editor, cx| editor.start_spell_check(cx))
                .ok()
                .flatten()
            else {
                return;
            };
            let typos = check.typos.await;
            editor
                .update_in(cx, |editor, window, cx| {
                    editor.finish_spell_check(
                        check.state,
                        check.chunks,
                        check.range,
                        typos,
                        window,
                        cx,
                    );
                })
                .ok();
        });
    }

    /// The buffer to check, if it is a file of the project whose code can be changed.
    fn spell_checked_buffer(&self, cx: &App) -> Option<(Entity<Buffer>, SpellCheckSettings)> {
        if !self.mode.is_full() {
            return None;
        }
        let buffer = self.buffer.read(cx).as_singleton()?;
        let file = buffer.read(cx).file()?;
        let settings = SpellCheckSettings::for_file(file, cx);
        if !settings.enabled || buffer.read(cx).len() > MAX_FILE_LEN {
            return None;
        }
        let path = file.path().as_std_path();
        let is_library = path
            .components()
            .any(|component| component.as_os_str() == "node_modules")
            || !self
                .project
                .as_ref()?
                .read(cx)
                .worktree_for_id(file.worktree_id(cx), cx)?
                .read(cx)
                .is_visible();
        if is_library || spell_checker::is_generated_source(path) {
            return None;
        }
        Some((buffer, settings))
    }

    fn clear_spell_check(&mut self, cx: &mut Context<Self>) {
        self.spell_check.task = Task::ready(());
        self.spell_check.edit_pending = false;
        self.spell_check.checked = None;
        if self.spell_check.typos.take().is_empty() {
            return;
        }
        self.clear_highlights(HighlightKey::Typo, cx);
        self.refresh_problem_counts(cx);
    }

    fn start_spell_check(&mut self, cx: &mut Context<Self>) -> Option<RunningCheck> {
        self.spell_check.edit_pending = false;
        let (buffer, settings) = self.spell_checked_buffer(cx)?;
        let (_, visible_range, _) = self.visible_buffer_ranges(cx).into_iter().next()?;
        let snapshot = buffer.read(cx).snapshot();
        let state = CheckedState {
            buffer_version: snapshot.version().clone(),
            syntax_update_count: snapshot.syntax_update_count(),
            language: snapshot.language().map(|language| language.name()),
            settings: settings.clone(),
        };
        let checked = self
            .spell_check
            .checked
            .as_ref()
            .filter(|checked| checked.state == state);

        let max_row = snapshot.max_point().row;
        let first_visible = snapshot.offset_to_point(visible_range.start.0).row / CHUNK_ROWS;
        let last_visible = snapshot.offset_to_point(visible_range.end.0).row / CHUNK_ROWS;
        let mut missing = (first_visible.saturating_sub(1)
            ..=(last_visible + 1).min(max_row / CHUNK_ROWS))
            .filter(|chunk| checked.is_none_or(|checked| !checked.chunks.contains(chunk)));
        let first = missing.next()?;
        let chunks = first..=missing.next_back().unwrap_or(first);

        let start = snapshot.point_to_offset(Point::new(first * CHUNK_ROWS, 0));
        let end_row = (chunks.end() + 1) * CHUNK_ROWS;
        let end = if end_row > max_row {
            snapshot.len()
        } else {
            snapshot.point_to_offset(Point::new(end_row, 0))
        };
        let range = snapshot.anchor_before(start)..snapshot.anchor_after(end);
        let dictionaries = self.custom_dictionary_paths(&buffer, &settings, cx);
        let typos = cx.background_spawn(async move {
            find_typos(CheckRequest {
                snapshot,
                range: start..end,
                settings,
                dictionaries,
            })
        });
        Some(RunningCheck {
            state,
            chunks,
            range,
            typos,
        })
    }

    fn finish_spell_check(
        &mut self,
        state: CheckedState,
        chunks: RangeInclusive<u32>,
        range: Range<text::Anchor>,
        found: Vec<FoundTypo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(buffer) = self.buffer.read(cx).as_singleton() else {
            return;
        };
        let snapshot = buffer.read(cx).text_snapshot();
        let typo_at_caret = self.typo_at_caret(cx);
        {
            let mut typos = self.spell_check.typos.borrow_mut();
            match &mut self.spell_check.checked {
                Some(checked) if checked.state == state => {
                    checked.chunks.extend(chunks);
                    let range = range.to_offset(&snapshot);
                    typos.retain(|typo| !range.contains(&typo.range.start.to_offset(&snapshot)));
                    typos.extend(found);
                }
                checked => {
                    *checked = Some(CheckedChunks {
                        state,
                        chunks: chunks.collect(),
                    });
                    *typos = found;
                }
            }
        }
        self.highlight_typos(cx);
        // The actions for the caret were collected before this check.
        if self.typo_at_caret(cx) != typo_at_caret {
            self.refresh_code_actions_for_selection(window, cx);
        }
    }

    fn typo_at_caret(&self, cx: &App) -> Option<String> {
        let buffer = self.buffer.read(cx).as_singleton()?;
        let (_, caret) = self
            .buffer
            .read(cx)
            .text_anchor_for_position(self.selections.newest_anchor().head(), cx)?;
        typo_at(
            &self.spell_check.typos,
            &buffer.read(cx).text_snapshot(),
            caret,
        )
        .map(|typo| typo.word)
    }

    pub(super) fn highlight_typos(&mut self, cx: &mut Context<Self>) {
        self.refresh_problem_counts(cx);
        let ranges: Vec<_> = {
            let snapshot = self.buffer.read(cx).snapshot(cx);
            self.spell_check
                .typos
                .borrow()
                .iter()
                .filter_map(|typo| {
                    Some(
                        snapshot.anchor_in_buffer(typo.range.start)?
                            ..snapshot.anchor_in_buffer(typo.range.end)?,
                    )
                })
                .collect()
        };
        if ranges.is_empty() {
            self.clear_highlights(HighlightKey::Typo, cx);
            return;
        }
        let style = HighlightStyle {
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(typo_color(cx)),
                wavy: true,
            }),
            ..HighlightStyle::default()
        };
        self.highlight_text(HighlightKey::Typo, ranges, style, cx);
    }

    fn custom_dictionary_paths(
        &self,
        buffer: &Entity<Buffer>,
        settings: &SpellCheckSettings,
        cx: &App,
    ) -> Vec<PathBuf> {
        let project_root = self
            .project
            .as_ref()
            .and_then(|project| local_project_root(project, buffer, cx));
        settings
            .custom_dictionaries
            .iter()
            .filter_map(|path| resolve_dictionary(path, project_root.as_deref()))
            .collect()
    }

    fn show_typo_corrections(
        &mut self,
        buffer: Entity<Buffer>,
        typo: FoundTypo,
        corrections: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        if corrections.is_empty() {
            struct NoCorrectionsToast;
            if let Some(workspace) = self.workspace() {
                workspace.update(cx, |workspace, cx| {
                    workspace.show_toast(
                        Toast::new(
                            NotificationId::unique::<NoCorrectionsToast>(),
                            format!("No suggestions for '{}'", typo.word),
                        )
                        .autohide(),
                        cx,
                    );
                });
            }
            return;
        }
        let provider: Rc<dyn CodeActionProvider> = Rc::new(TypoFixes::new(self, cx));
        let actions = corrections
            .into_iter()
            .filter_map(|correction| {
                Some(AvailableCodeAction {
                    action: typo_action(
                        correction.clone(),
                        &typo,
                        TypoFix::Replace(correction),
                        true,
                    )?,
                    provider: provider.clone(),
                })
            })
            .collect::<Vec<_>>();
        let contents = CodeActionContents::new(
            None,
            Some(Rc::from(actions)),
            Vec::new(),
            TaskContext::default(),
        );
        *self.context_menu.borrow_mut() = Some(CodeContextMenu::CodeActions(CodeActionsMenu::new(
            buffer, contents, None, false,
        )));
        cx.notify();
    }

    fn replace_typo(
        &mut self,
        typo: &FoundTypo,
        replacement: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(buffer) = self.buffer.read(cx).as_singleton() else {
            return;
        };
        if !typo.is_current(&buffer.read(cx).text_snapshot()) {
            return;
        }
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let Some((start, end)) = snapshot
            .anchor_in_buffer(typo.range.start)
            .zip(snapshot.anchor_in_buffer(typo.range.end))
        else {
            return;
        };
        self.transact(window, cx, |editor, window, cx| {
            editor.edit([(start..end, replacement)], cx);
            editor.change_selections(SelectionEffects::default(), window, cx, |selections| {
                selections.select_anchor_ranges([end..end])
            });
        });
    }
}

fn typo_color(cx: &App) -> Hsla {
    let theme = cx.theme();
    if !theme.name.starts_with("Islands") {
        theme.status().success
    } else if theme.appearance().is_light() {
        rgb(0x3d9950).into()
    } else {
        rgb(0x59a869).into()
    }
}

fn typo_at(
    typos: &SharedTypos,
    buffer: &text::BufferSnapshot,
    position: text::Anchor,
) -> Option<FoundTypo> {
    let offset = position.to_offset(buffer);
    typos
        .borrow()
        .iter()
        .find(|typo| {
            let range = typo.range.to_offset(buffer);
            range.start <= offset && offset <= range.end && typo.is_current(buffer)
        })
        .cloned()
}

fn find_typos(request: CheckRequest) -> Vec<FoundTypo> {
    let CheckRequest {
        snapshot,
        range,
        settings,
        dictionaries,
    } = request;
    let Some(language) = snapshot.language() else {
        return Vec::new();
    };
    let is_prose = PROSE_LANGUAGES.contains(&language.name().as_ref());
    let grammar = language.config().grammar.as_deref();
    if !is_prose && grammar.is_none() {
        return Vec::new();
    }
    let text = snapshot.text();
    if spell_checker::generated_header(&text) {
        return Vec::new();
    }

    let mut regions;
    let mut root = None;
    if is_prose {
        regions = spell_checker::prose_regions(&text);
        regions.retain(|region| region.start < range.end && region.end > range.start);
    } else {
        // Injected languages come after the one of the file.
        let Some((layer, grammar)) = snapshot.syntax_layers().next().zip(grammar) else {
            return Vec::new();
        };
        if layer.language.name() != language.name() {
            return Vec::new();
        }
        let node = layer.node();
        regions = spell_checker::syntax_regions(grammar, node, &text, range.clone());
        regions.retain(|region| settings.scope.includes(region.kind));
        root = Some(node);
    }

    let speller = Speller::new(settings.words.iter(), &dictionaries);
    let mut identifiers: HashMap<&str, bool> = HashMap::default();
    speller
        .check(&text, &regions)
        .into_iter()
        .filter(|typo| range.contains(&typo.range.start))
        .filter(|typo| {
            let Some(root) = root.filter(|_| typo.context == TypoContext::Comment) else {
                return true;
            };
            let identifier = surrounding_identifier(&text, typo.range.clone());
            !*identifiers
                .entry(identifier)
                .or_insert_with(|| spell_checker::names_identifier(root, &text, identifier))
        })
        .map(|typo| FoundTypo {
            range: snapshot.anchor_after(typo.range.start)..snapshot.anchor_before(typo.range.end),
            word: typo.word,
            context: typo.context,
        })
        .collect()
}

fn surrounding_identifier(text: &str, word: Range<usize>) -> &str {
    let is_other = |c: char| !(c.is_alphanumeric() || c == '_' || c == '$');
    let before = &text[..word.start];
    let start = before
        .char_indices()
        .rev()
        .find(|(_, c)| is_other(*c))
        .map_or(0, |(i, c)| i + c.len_utf8());
    let end = text[word.start..]
        .find(is_other)
        .map_or(text.len(), |i| word.start + i);
    &text[start..end]
}

fn local_project_root(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    cx: &App,
) -> Option<PathBuf> {
    let worktree_id = buffer.read(cx).file()?.worktree_id(cx);
    let worktree = project.read(cx).worktree_for_id(worktree_id, cx)?;
    let worktree = worktree.read(cx);
    worktree
        .is_local()
        .then(|| worktree.abs_path().to_path_buf())
}

fn resolve_dictionary(path: &str, project_root: Option<&Path>) -> Option<PathBuf> {
    if let Some(rest) = path.strip_prefix("~/") {
        return Some(util::paths::home_dir().join(rest));
    }
    if Path::new(path).is_absolute() {
        return Some(PathBuf::from(path));
    }
    Some(project_root?.join(path))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Dictionary {
    Project,
    Application,
    Custom(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TypoFix {
    Suggest,
    Replace(String),
    Save(Dictionary),
}

#[derive(Serialize, Deserialize)]
struct TypoActionData {
    word: String,
    context: TypoContext,
    fix: TypoFix,
}

fn typo_action(
    title: String,
    typo: &FoundTypo,
    fix: TypoFix,
    is_quick_fix: bool,
) -> Option<CodeAction> {
    let data = serde_json::to_value(TypoActionData {
        word: typo.word.clone(),
        context: typo.context,
        fix,
    })
    .ok()?;
    Some(CodeAction {
        // No server is asked about this action: its provider applies it.
        server_id: LanguageServerId(0),
        range: typo.range.clone(),
        lsp_action: LspAction::Action(Box::new(lsp::CodeAction {
            title,
            kind: is_quick_fix.then_some(lsp::CodeActionKind::QUICKFIX),
            data: Some(data),
            ..lsp::CodeAction::default()
        })),
        resolved: true,
    })
}

/// The code actions for a typo at the caret.
#[derive(Clone)]
pub(super) struct TypoFixes {
    typos: SharedTypos,
    editor: WeakEntity<Editor>,
    project: Option<WeakEntity<Project>>,
}

impl TypoFixes {
    pub(super) fn new(editor: &Editor, cx: &Context<Editor>) -> Self {
        Self {
            typos: editor.spell_check.typos.clone(),
            editor: cx.weak_entity(),
            project: editor.project.as_ref().map(Entity::downgrade),
        }
    }

    fn project(&self) -> Result<Entity<Project>> {
        self.project
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .context("the project is closed")
    }

    fn suggest(
        &self,
        buffer: Entity<Buffer>,
        typo: FoundTypo,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<ProjectTransaction>> {
        let editor = self.editor.clone();
        let dictionaries = buffer
            .read(cx)
            .file()
            .map(|file| SpellCheckSettings::for_file(file, cx))
            .map(|settings| {
                let project_root = self
                    .project()
                    .ok()
                    .and_then(|project| local_project_root(&project, &buffer, cx));
                settings
                    .custom_dictionaries
                    .iter()
                    .filter_map(|path| resolve_dictionary(path, project_root.as_deref()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        window.spawn(cx, async move |cx| {
            let corrections = cx
                .background_spawn({
                    let word = typo.word.clone();
                    let is_name = typo.context == TypoContext::Code;
                    async move {
                        let mut corrections =
                            Speller::new::<&str>([], &dictionaries).suggest(&word, MAX_SUGGESTIONS);
                        // A part of a name can only become another one: "me-sage" would break
                        // the code.
                        corrections.retain(|correction| {
                            !is_name || correction.chars().all(char::is_alphanumeric)
                        });
                        corrections
                    }
                })
                .await;
            editor.update(cx, |editor, cx| {
                editor.show_typo_corrections(buffer, typo, corrections, cx);
            })?;
            Ok(ProjectTransaction::default())
        })
    }

    /// Renames the symbol that the typo is a part of, so that its uses follow.
    fn rename(
        &self,
        buffer: Entity<Buffer>,
        typo: FoundTypo,
        replacement: String,
        cx: &mut App,
    ) -> Task<Result<ProjectTransaction>> {
        let project = match self.project() {
            Ok(project) => project.downgrade(),
            Err(error) => return Task::ready(Err(error)),
        };
        let target = project.range_for_rename(&buffer, typo.range.start, cx);
        cx.spawn(async move |cx| {
            let refuse = |reason: &str| {
                anyhow!(
                    "Cannot rename safely: {reason}. '{}' was left unchanged",
                    typo.word
                )
            };
            let Some(RenameTarget {
                range,
                language_server_id,
            }) = target.await?
            else {
                return Err(refuse("no language server can rename this symbol"));
            };
            let new_name = buffer
                .read_with(cx, |buffer, _| {
                    let snapshot = buffer.text_snapshot();
                    let name = range.to_offset(&snapshot);
                    let part = typo.range.to_offset(&snapshot);
                    (typo.is_current(&snapshot) && name.start <= part.start && part.end <= name.end)
                        .then(|| {
                            let mut new_name = snapshot
                                .text_for_range(name.start..part.start)
                                .collect::<String>();
                            new_name.push_str(&replacement);
                            new_name.extend(snapshot.text_for_range(part.end..name.end));
                            new_name
                        })
                })
                .ok_or_else(|| refuse("this element can't be renamed"))?;
            let rename = cx
                .update(|cx| {
                    project.perform_rename(
                        &buffer,
                        typo.range.start,
                        new_name,
                        language_server_id,
                        cx,
                    )
                })
                .ok_or_else(|| refuse("no language server can rename this symbol"))?;
            rename.await
        })
    }

    fn save(
        &self,
        buffer: &Entity<Buffer>,
        word: String,
        dictionary: Dictionary,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<ProjectTransaction>> {
        let project = match self.project() {
            Ok(project) => project,
            Err(error) => return Task::ready(Err(error)),
        };
        let saved = match dictionary {
            Dictionary::Application => {
                let fs = project.read(cx).fs().clone();
                let saved =
                    settings::update_settings_file_with_completion(fs, cx, move |content, _| {
                        accept_word(content, &word)
                    });
                cx.background_spawn(async move { saved.await? })
            }
            Dictionary::Project => {
                let Some(worktree_id) = buffer.read(cx).file().map(|file| file.worktree_id(cx))
                else {
                    return Task::ready(Err(anyhow!("the file is not in a project")));
                };
                cx.spawn(async move |cx| save_to_project(project, worktree_id, word, cx).await)
            }
            Dictionary::Custom(entry) => {
                let project_root = local_project_root(&project, buffer, cx);
                let Some(path) = resolve_dictionary(&entry, project_root.as_deref()) else {
                    return Task::ready(Err(anyhow!("'{entry}' is not on this machine")));
                };
                let fs = project.read(cx).fs().clone();
                let editor = self.editor.clone();
                window.spawn(cx, async move |cx| {
                    cx.background_spawn(
                        async move { save_to_dictionary_file(fs, path, word).await },
                    )
                    .await?;
                    editor.update_in(cx, |editor, window, cx| {
                        editor.spell_check.checked = None;
                        editor.refresh_spell_check(SpellCheckTrigger::Edited, window, cx);
                    })
                })
            }
        };
        cx.spawn(async move |_| {
            saved.await?;
            Ok(ProjectTransaction::default())
        })
    }
}

impl CodeActionProvider for TypoFixes {
    fn id(&self) -> Arc<str> {
        "typos".into()
    }

    fn code_actions(
        &self,
        buffer: &Entity<Buffer>,
        range: Range<text::Anchor>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<CodeAction>>> {
        let snapshot = buffer.read(cx).text_snapshot();
        let offsets = range.to_offset(&snapshot);
        let Some((typo, file)) = offsets
            .is_empty()
            .then(|| typo_at(&self.typos, &snapshot, range.start))
            .flatten()
            .zip(buffer.read(cx).file())
        else {
            return Task::ready(Ok(Vec::new()));
        };
        let settings = SpellCheckSettings::for_file(file, cx);
        let in_folder = self.project().ok().is_some_and(|project| {
            project
                .read(cx)
                .worktree_for_id(file.worktree_id(cx), cx)
                .is_some_and(|worktree| !worktree.read(cx).is_single_file())
        });
        let default_dictionary = if settings
            .custom_dictionaries
            .iter()
            .any(|path| **path == *settings.default_dictionary)
        {
            Dictionary::Custom(settings.default_dictionary.to_string())
        } else if in_folder && &*settings.default_dictionary != "application" {
            Dictionary::Project
        } else {
            Dictionary::Application
        };

        let correct = if typo.context == TypoContext::Code {
            "Typo: Rename to…"
        } else {
            "Typo: Change to…"
        };
        let mut actions = vec![
            typo_action(correct.to_string(), &typo, TypoFix::Suggest, true),
            typo_action(
                format!("Save '{}' to dictionary", typo.word),
                &typo,
                TypoFix::Save(default_dictionary),
                true,
            ),
        ];
        if in_folder {
            actions.push(typo_action(
                "Save to project-level dictionary".to_string(),
                &typo,
                TypoFix::Save(Dictionary::Project),
                false,
            ));
        }
        actions.push(typo_action(
            "Save to application-level dictionary".to_string(),
            &typo,
            TypoFix::Save(Dictionary::Application),
            false,
        ));
        actions.extend(settings.custom_dictionaries.iter().map(|path| {
            typo_action(
                format!("Save to '{path}'"),
                &typo,
                TypoFix::Save(Dictionary::Custom(path.clone())),
                false,
            )
        }));
        Task::ready(Ok(actions.into_iter().flatten().collect()))
    }

    fn apply_code_action(
        &self,
        buffer: Entity<Buffer>,
        action: CodeAction,
        _push_to_history: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<ProjectTransaction>> {
        let LspAction::Action(lsp_action) = action.lsp_action else {
            return Task::ready(Err(anyhow!("not a fix for a typo")));
        };
        let data = lsp_action.data.unwrap_or_default();
        let TypoActionData { word, context, fix } = match serde_json::from_value(data) {
            Ok(data) => data,
            Err(error) => return Task::ready(Err(error.into())),
        };
        let typo = FoundTypo {
            range: action.range,
            word,
            context,
        };
        match fix {
            TypoFix::Suggest => self.suggest(buffer, typo, window, cx),
            TypoFix::Replace(replacement) if context == TypoContext::Code => {
                self.rename(buffer, typo, replacement, cx)
            }
            TypoFix::Replace(replacement) => {
                let editor = self.editor.clone();
                window.spawn(cx, async move |cx| {
                    editor.update_in(cx, |editor, window, cx| {
                        editor.replace_typo(&typo, &replacement, window, cx);
                    })?;
                    Ok(ProjectTransaction::default())
                })
            }
            TypoFix::Save(dictionary) => self.save(&buffer, typo.word, dictionary, window, cx),
        }
    }
}

fn accept_word(content: &mut SettingsContent, word: &str) {
    let words = &mut content
        .project
        .spell_check
        .get_or_insert_default()
        .words
        .get_or_insert_default()
        .0;
    words.insert(word.to_lowercase());
    words.sort();
}

async fn save_to_project(
    project: Entity<Project>,
    worktree_id: WorktreeId,
    word: String,
    cx: &mut AsyncApp,
) -> Result<()> {
    let (path, creation) = project.update(cx, |project, cx| {
        let worktree = project
            .worktree_for_id(worktree_id, cx)
            .context("the project folder is closed")?;
        let path = project_file_in_use(
            worktree.read(cx),
            RelPath::empty(),
            paths::local_settings_file_relative_paths(),
        );
        let creation = worktree.update(cx, |worktree, cx| {
            worktree
                .entry_for_path(&path)
                .is_none()
                .then(|| worktree.create_entry(path.clone(), false, None, cx))
        });
        anyhow::Ok((path, creation))
    })?;
    if let Some(creation) = creation {
        creation
            .await
            .context("creating the settings file of the project")?;
    }
    let buffer = project
        .update(cx, |project, cx| {
            project.open_buffer(ProjectPath { worktree_id, path }, cx)
        })
        .await
        .context("opening the settings file of the project")?;
    buffer.update(cx, |buffer, cx| {
        let new_text = cx
            .global::<SettingsStore>()
            .new_text_for_update(buffer.text(), |content| accept_word(content, &word))?;
        buffer.edit([(0..buffer.len(), new_text)], None, cx);
        anyhow::Ok(())
    })?;
    project
        .update(cx, |project, cx| project.save_buffer(buffer, cx))
        .await
        .context("saving the settings file of the project")
}

async fn save_to_dictionary_file(fs: Arc<dyn fs::Fs>, path: PathBuf, word: String) -> Result<()> {
    let text = if fs.is_file(&path).await {
        fs.load(&path)
            .await
            .with_context(|| format!("reading {}", path.display()))?
    } else {
        if let Some(folder) = path.parent() {
            fs.create_dir(folder).await?;
        }
        String::new()
    };
    let is_hunspell = spell_checker::affix_file(&path).is_some();
    if let Some(new_text) = spell_checker::text_with_word(&text, is_hunspell, &word)? {
        fs.atomic_write(path.clone(), new_text)
            .await
            .with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use fs::{FakeFs, Fs as _};
    use futures::StreamExt as _;
    use gpui::{BorrowAppContext as _, TestAppContext, VisualTestContext};
    use language::Language;
    use serde_json::json;
    use util::path;
    use workspace::Workspace;

    use super::*;
    use crate::{
        actions::{ConfirmCodeAction, ToggleCodeActions},
        editor_tests::init_test,
        test::editor_lsp_test_context::EditorLspTestContext,
    };

    struct SpellCheckTest {
        editor: Entity<Editor>,
        fs: Arc<FakeFs>,
        cx: VisualTestContext,
    }

    impl SpellCheckTest {
        async fn open(
            cx: &mut TestAppContext,
            file: &str,
            text: &str,
            user_settings: &str,
        ) -> Self {
            init_test(cx, |_| {});
            cx.update(|cx| {
                cx.update_global(|store: &mut SettingsStore, cx| {
                    store.set_user_settings(user_settings, cx).result().unwrap();
                });
            });
            let fs = FakeFs::new(cx.executor());
            fs.insert_tree(path!("/project"), json!({ file: text }))
                .await;
            fs.insert_tree(
                paths::config_dir(),
                json!({ "settings.json": user_settings }),
            )
            .await;
            let project = Project::test(fs.clone(), [path!("/project").as_ref()], cx).await;
            project.read_with(cx, |project, _| {
                project.languages().add(rust_language());
                project.languages().add(language::PLAIN_TEXT.clone());
            });
            let (workspace, visual) =
                cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));
            let mut cx = visual.clone();
            let worktree_id = project.read_with(&cx, |project, cx| {
                project.worktrees(cx).next().unwrap().read(cx).id()
            });
            let editor = workspace
                .update_in(&mut cx, |workspace, window, cx| {
                    workspace.open_path(
                        (worktree_id, util::rel_path::rel_path(file)),
                        None,
                        true,
                        window,
                        cx,
                    )
                })
                .await
                .unwrap()
                .downcast::<Editor>()
                .unwrap();
            let mut test = Self { editor, fs, cx };
            test.settle();
            test
        }

        fn settle(&mut self) {
            for _ in 0..3 {
                self.cx.run_until_parked();
                self.cx.executor().advance_clock(CHECK_DELAY);
            }
            self.cx.run_until_parked();
        }

        /// The underlined texts.
        fn typos(&mut self) -> Vec<String> {
            self.editor.update(&mut self.cx, |editor, cx| {
                let snapshot = editor.buffer().read(cx).snapshot(cx);
                editor
                    .text_highlights(HighlightKey::Typo, cx)
                    .map(|(style, ranges)| {
                        assert!(style.underline.is_some_and(|underline| underline.wavy));
                        ranges
                            .iter()
                            .map(|range| snapshot.text_for_range(range.clone()).collect::<String>())
                            .collect()
                    })
                    .unwrap_or_default()
            })
        }

        fn text(&mut self) -> String {
            self.editor
                .read_with(&self.cx, |editor, cx| editor.text(cx))
        }

        fn put_caret_in(&mut self, word: &str) {
            let offset = self.text().find(word).unwrap() + 1;
            self.editor.update_in(&mut self.cx, |editor, window, cx| {
                editor.change_selections(SelectionEffects::default(), window, cx, |selections| {
                    let offset = multi_buffer::MultiBufferOffset(offset);
                    selections.select_ranges([offset..offset])
                });
            });
            self.settle();
        }

        fn menu(&mut self) -> Vec<String> {
            self.editor.read_with(&self.cx, |editor, _| {
                match editor.context_menu().borrow().as_ref() {
                    Some(CodeContextMenu::CodeActions(menu)) => (0..)
                        .map_while(|index| {
                            (index < menu.visible_rows().len())
                                .then(|| menu.actions.get(index))
                                .flatten()
                        })
                        .map(|item| item.label())
                        .collect(),
                    _ => Vec::new(),
                }
            })
        }

        fn open_menu(&mut self) -> Vec<String> {
            self.editor.update_in(&mut self.cx, |editor, window, cx| {
                editor.toggle_code_actions(
                    &ToggleCodeActions {
                        deployed_from: None,
                        quick_launch: false,
                    },
                    window,
                    cx,
                );
            });
            self.cx.run_until_parked();
            self.menu()
        }

        async fn choose(&mut self, label: &str) -> Result<()> {
            let index = self
                .menu()
                .iter()
                .position(|item| item == label)
                .unwrap_or_else(|| panic!("no {label:?} in the menu"));
            let task = self.editor.update_in(&mut self.cx, |editor, window, cx| {
                editor.confirm_code_action(
                    &ConfirmCodeAction {
                        item_ix: Some(index),
                    },
                    window,
                    cx,
                )
            });
            let result = task.unwrap().await;
            self.settle();
            result
        }
    }

    fn rust_language() -> Arc<Language> {
        languages::language("rust", tree_sitter_rust::LANGUAGE.into())
    }

    #[gpui::test]
    async fn test_underlines_misspelled_parts_of_names(cx: &mut TestAppContext) {
        let mut test = SpellCheckTest::open(
            cx,
            "main.rs",
            "fn GenerateNanaSCCredentials() {}\n// calls recieveMessage, recieve\nfn parseHttpRequest() { recieveMessage(\"a mesage\"); }\n",
            "{}",
        )
        .await;
        assert_eq!(test.typos(), ["Nana", "recieve", "mesage"]);
    }

    #[gpui::test]
    async fn test_scope_and_accepted_words(cx: &mut TestAppContext) {
        let mut test = SpellCheckTest::open(
            cx,
            "main.rs",
            "// a mesage\nfn recieve() { \"wrng Frobnicate\"; }\n",
            r#"{ "spell_check": { "literals": true, "code": false, "words": ["frobnicate"] } }"#,
        )
        .await;
        assert_eq!(test.typos(), ["mesage", "wrng"]);
    }

    #[gpui::test]
    async fn test_corrects_a_comment(cx: &mut TestAppContext) {
        let mut test =
            SpellCheckTest::open(cx, "main.rs", "// a mesage here\nfn run() {}\n", "{}").await;
        test.put_caret_in("mesage");
        assert_eq!(
            test.open_menu(),
            [
                "Typo: Change to…",
                "Save 'mesage' to dictionary",
                "Save to project-level dictionary",
                "Save to application-level dictionary",
            ]
        );
        test.choose("Typo: Change to…").await.unwrap();
        assert!(test.menu().contains(&"message".to_string()));
        test.choose("message").await.unwrap();
        assert_eq!(test.text(), "// a message here\nfn run() {}\n");
        assert!(test.typos().is_empty());
    }

    #[gpui::test]
    async fn test_leaves_a_name_that_no_server_can_rename(cx: &mut TestAppContext) {
        let mut test = SpellCheckTest::open(cx, "main.rs", "fn send_mesage() {}\n", "{}").await;
        test.put_caret_in("mesage");
        assert_eq!(test.open_menu()[0], "Typo: Rename to…");
        test.choose("Typo: Rename to…").await.unwrap();
        let error = test.choose("message").await.unwrap_err();
        assert!(
            error.to_string().starts_with("Cannot rename safely"),
            "{error}"
        );
        assert_eq!(test.text(), "fn send_mesage() {}\n");
    }

    #[gpui::test]
    async fn test_renames_a_name_with_its_uses(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        let mut cx = EditorLspTestContext::new_rust(
            lsp::ServerCapabilities {
                rename_provider: Some(lsp::OneOf::Right(lsp::RenameOptions {
                    prepare_provider: Some(true),
                    work_done_progress_options: Default::default(),
                })),
                ..lsp::ServerCapabilities::default()
            },
            cx,
        )
        .await;
        cx.set_state("fn send_mesˇage() {}\nfn run() { send_mesage() }\n");
        cx.executor().advance_clock(CHECK_DELAY);
        cx.run_until_parked();

        let declaration = lsp::Range::new(lsp::Position::new(0, 3), lsp::Position::new(0, 14));
        let usage = lsp::Range::new(lsp::Position::new(1, 11), lsp::Position::new(1, 22));
        let mut prepare = cx.set_request_handler::<lsp::request::PrepareRenameRequest, _, _>(
            move |_, _, _| async move { Ok(Some(lsp::PrepareRenameResponse::Range(declaration))) },
        );
        let mut rename = cx.set_request_handler::<lsp::request::Rename, _, _>(
            move |url, params, _| async move {
                assert_eq!(params.new_name, "send_message");
                let edit = |range| lsp::TextEdit::new(range, params.new_name.clone());
                Ok(Some(lsp::WorkspaceEdit::new(
                    [(url, vec![edit(declaration), edit(usage)])].into(),
                )))
            },
        );
        let (buffer, typo, provider) = cx.update_editor(|editor, _, cx| {
            let typo = editor.spell_check.typos.borrow()[0].clone();
            let buffer = editor.buffer().read(cx).as_singleton().unwrap();
            (buffer, typo, TypoFixes::new(editor, cx))
        });
        assert_eq!(typo.word, "mesage");
        let fix = TypoFix::Replace("message".to_string());
        let action = typo_action("message".to_string(), &typo, fix, true).unwrap();
        let renamed =
            cx.update(|window, cx| provider.apply_code_action(buffer, action, true, window, cx));
        prepare.next().await;
        rename.next().await;
        renamed.await.unwrap();
        assert_eq!(
            cx.buffer_text(),
            "fn send_message() {}\nfn run() { send_message() }\n"
        );
    }

    #[gpui::test]
    async fn test_saves_words_to_dictionaries(cx: &mut TestAppContext) {
        let mut test =
            SpellCheckTest::open(cx, "main.rs", "// Frobnitz Xyzzyx\nfn run() {}\n", "{}").await;
        assert_eq!(test.typos(), ["Frobnitz", "Xyzzyx"]);

        test.put_caret_in("Frobnitz");
        test.open_menu();
        test.choose("Save 'Frobnitz' to dictionary").await.unwrap();
        assert_eq!(test.typos(), ["Xyzzyx"]);
        let project_settings = test
            .fs
            .load(path!("/project/.oneide/settings.json").as_ref())
            .await
            .unwrap();
        assert!(project_settings.contains("frobnitz"), "{project_settings}");

        test.put_caret_in("Xyzzyx");
        test.open_menu();
        test.choose("Save to application-level dictionary")
            .await
            .unwrap();
        assert!(test.typos().is_empty());
        let user_settings = test.fs.load(paths::settings_file()).await.unwrap();
        assert!(user_settings.contains("xyzzyx"), "{user_settings}");
        assert!(!user_settings.contains("frobnitz"), "{user_settings}");
    }

    #[gpui::test]
    async fn test_rechecks_after_a_pause_in_typing(cx: &mut TestAppContext) {
        let mut test = SpellCheckTest::open(cx, "notes.txt", "All is right.\n", "{}").await;
        assert!(test.typos().is_empty());
        test.editor.update_in(&mut test.cx, |editor, window, cx| {
            editor.insert("A mesage. ", window, cx);
        });
        test.cx.run_until_parked();
        assert!(test.typos().is_empty());
        test.settle();
        assert_eq!(test.typos(), ["mesage"]);
    }

    #[gpui::test]
    async fn test_checks_what_is_scrolled_into_view(cx: &mut TestAppContext) {
        let mut text = "fn run() {}\n".repeat(1000);
        text.push_str("// mesage\n");
        let mut test = SpellCheckTest::open(cx, "main.rs", &text, "{}").await;
        assert!(test.typos().is_empty());
        let checked = |test: &SpellCheckTest| {
            test.editor.read_with(&test.cx, |editor, _| {
                editor.spell_check.checked.as_ref().unwrap().chunks.len()
            })
        };
        assert!(checked(&test) < 6, "only the visible rows are checked");
        test.put_caret_in("mesage");
        assert_eq!(test.typos(), ["mesage"]);
        assert!(checked(&test) < 10);
    }

    #[gpui::test]
    async fn test_off_runs_nothing(cx: &mut TestAppContext) {
        let off = r#"{ "spell_check": { "enabled": false } }"#;
        let mut test = SpellCheckTest::open(cx, "main.rs", "// a mesage\n", off).await;
        assert!(test.typos().is_empty());
        test.editor.read_with(&test.cx, |editor, _| {
            assert!(editor.spell_check.checked.is_none());
            assert!(!editor.spell_check.edit_pending);
        });
        let set = |test: &mut SpellCheckTest, settings: &str| {
            test.cx.update(|_, cx| {
                cx.update_global(|store: &mut SettingsStore, cx| {
                    store.set_user_settings(settings, cx).result().unwrap();
                });
            });
            test.settle();
        };
        set(&mut test, "{}");
        assert_eq!(test.typos(), ["mesage"]);
        set(&mut test, off);
        assert!(test.typos().is_empty());
        test.editor.read_with(&test.cx, |editor, _| {
            assert!(editor.spell_check.checked.is_none())
        });
    }
}
