//! IntelliJ-style "Annotate with Git Blame" gutter labels, options, and popup actions.

use db::kvp::KeyValueStore;
use git::blame::{BlameMovement, BlameOptions};
use gpui::{App, Global};
use serde::{Deserialize, Serialize};
use util::ResultExt as _;

pub const ANNOTATE_DATE_COLUMN_CHARS: usize = 10;
pub const ANNOTATE_AUTHOR_COLUMN_CHARS: usize = 16;
pub const ANNOTATE_REVISION_COLUMN_CHARS: usize = 8;
pub const SHOW_ANNOTATE_REVISION_COLUMN: bool = false;
pub const ANNOTATE_OPTIONS_KVP_KEY: &str = "git_blame_annotate_options";

const NAME_DELIMITERS: &[char] = &['.', ',', '<', '>', '(', ')', '"', ':', '_', '-'];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AnnotateColumn {
    Date,
    Author,
    Revision,
}

impl AnnotateColumn {
    pub fn label(self) -> &'static str {
        match self {
            Self::Date => "Date",
            Self::Author => "Author",
            Self::Revision => "Revision",
        }
    }

    pub fn all() -> [Self; 3] {
        [Self::Date, Self::Author, Self::Revision]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnnotateColumns {
    pub date: bool,
    pub author: bool,
    pub revision: bool,
}

impl Default for AnnotateColumns {
    fn default() -> Self {
        Self {
            date: true,
            author: true,
            revision: false,
        }
    }
}

impl AnnotateColumns {
    pub fn is_shown(self, column: AnnotateColumn) -> bool {
        match column {
            AnnotateColumn::Date => self.date,
            AnnotateColumn::Author => self.author,
            AnnotateColumn::Revision => self.revision,
        }
    }

    pub fn shown_count(self) -> usize {
        usize::from(self.date) + usize::from(self.author) + usize::from(self.revision)
    }

    pub fn can_hide(self, column: AnnotateColumn) -> bool {
        self.is_shown(column) && self.shown_count() > 1
    }

    pub fn set_column(&mut self, column: AnnotateColumn, shown: bool) -> bool {
        if self.is_shown(column) == shown {
            return false;
        }
        if !shown && self.shown_count() <= 1 {
            return false;
        }
        match column {
            AnnotateColumn::Date => self.date = shown,
            AnnotateColumn::Author => self.author = shown,
            AnnotateColumn::Revision => self.revision = shown,
        }
        true
    }

    pub fn sanitize(&mut self) {
        if self.shown_count() == 0 {
            *self = Self::default();
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AnnotateNames {
    Initials,
    #[default]
    LastName,
    FirstName,
    FullName,
}

impl AnnotateNames {
    pub fn label(self) -> &'static str {
        match self {
            Self::Initials => "Initials",
            Self::LastName => "Last Name",
            Self::FirstName => "First Name",
            Self::FullName => "Full Name",
        }
    }

    pub fn all() -> [Self; 4] {
        [
            Self::Initials,
            Self::LastName,
            Self::FirstName,
            Self::FullName,
        ]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AnnotateColors {
    Author,
    #[default]
    Order,
    Hide,
}

impl AnnotateColors {
    pub fn label(self) -> &'static str {
        match self {
            Self::Author => "Author",
            Self::Order => "Order",
            Self::Hide => "Hide",
        }
    }

    pub fn all() -> [Self; 3] {
        [Self::Author, Self::Order, Self::Hide]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnnotateOptions {
    pub columns: AnnotateColumns,
    pub names: AnnotateNames,
    pub colors: AnnotateColors,
    pub ignore_whitespace: bool,
    pub movement: BlameMovement,
}

impl Default for AnnotateOptions {
    fn default() -> Self {
        let blame = BlameOptions::default();
        Self {
            columns: AnnotateColumns::default(),
            names: AnnotateNames::default(),
            colors: AnnotateColors::default(),
            ignore_whitespace: blame.ignore_whitespace,
            movement: blame.movement,
        }
    }
}

impl Global for AnnotateOptions {}

impl AnnotateOptions {
    /// The part of these options which `git blame` itself is run with.
    pub fn blame(&self) -> BlameOptions {
        BlameOptions {
            ignore_whitespace: self.ignore_whitespace,
            movement: self.movement,
        }
    }

    /// Turning detection within the file off turns it off across files too.
    pub fn toggle_movement_within_file(&mut self) {
        self.movement = match self.movement {
            BlameMovement::None => BlameMovement::WithinFile,
            BlameMovement::WithinFile | BlameMovement::AcrossFiles => BlameMovement::None,
        };
    }

    pub fn toggle_movement_across_files(&mut self) {
        self.movement = match self.movement {
            BlameMovement::AcrossFiles => BlameMovement::WithinFile,
            BlameMovement::None | BlameMovement::WithinFile => BlameMovement::AcrossFiles,
        };
    }

    pub fn get(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_default()
    }

    pub fn load_from_kvp(cx: &App) -> Self {
        KeyValueStore::global(cx)
            .read_kvp(ANNOTATE_OPTIONS_KVP_KEY)
            .log_err()
            .flatten()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).log_err())
            .map(|mut options| {
                options.columns.sanitize();
                options
            })
            .unwrap_or_default()
    }

    pub fn ensure_loaded(cx: &mut App) -> Self {
        if let Some(options) = cx.try_global::<Self>() {
            return *options;
        }
        let options = Self::load_from_kvp(cx);
        cx.set_global(options);
        options
    }

    pub fn update(cx: &mut App, mutate: impl FnOnce(&mut Self) -> bool) -> bool {
        let mut options = Self::ensure_loaded(cx);
        if !mutate(&mut options) {
            return false;
        }
        options.columns.sanitize();
        cx.set_global(options);
        if let Some(serialized) = serde_json::to_string(&options).log_err() {
            let kvp = KeyValueStore::global(cx);
            cx.background_executor()
                .spawn(async move {
                    kvp.write_kvp(ANNOTATE_OPTIONS_KVP_KEY.to_string(), serialized)
                        .await
                        .log_err();
                })
                .detach();
        }
        cx.refresh_windows();
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnotatePopupAction {
    ShowDiff,
    CopyRevisionNumber,
    AnnotatePreviousRevision,
    ShowInGitLog,
}

impl AnnotatePopupAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::ShowDiff => "Show Diff",
            Self::CopyRevisionNumber => "Copy Revision Number",
            Self::AnnotatePreviousRevision => "Annotate Previous Revision",
            Self::ShowInGitLog => "Show in Git Log",
        }
    }

    pub fn all() -> [Self; 4] {
        [
            Self::ShowDiff,
            Self::CopyRevisionNumber,
            Self::AnnotatePreviousRevision,
            Self::ShowInGitLog,
        ]
    }
}

pub fn annotate_toggle_label(annotations_visible: bool) -> &'static str {
    if annotations_visible {
        "Close Annotations"
    } else {
        "Annotate with Git Blame"
    }
}

pub fn annotate_gutter_column_chars(show_revision: bool) -> usize {
    ANNOTATE_DATE_COLUMN_CHARS
        + ANNOTATE_AUTHOR_COLUMN_CHARS
        + if show_revision {
            ANNOTATE_REVISION_COLUMN_CHARS
        } else {
            0
        }
}

pub fn format_annotate_day(
    year: i32,
    month: u8,
    day: u8,
    is_today: bool,
    is_yesterday: bool,
) -> String {
    if is_today {
        "Today".to_string()
    } else if is_yesterday {
        "Yesterday".to_string()
    } else {
        format!("{day:02}/{month:02}/{year:04}")
    }
}

pub fn short_author_name(author: &str) -> String {
    short_author_name_with_style(author, AnnotateNames::LastName)
}

pub fn short_author_name_with_style(author: &str, style: AnnotateNames) -> String {
    let raw = collapse_whitespace(author);
    if raw.is_empty() {
        return raw;
    }

    let mut name = raw.clone();
    let mut from_email = false;
    if let (Some(lt), Some(at), Some(gt)) = (name.find('<'), name.find('@'), name.find('>'))
        && lt < at
        && at < gt
    {
        let email = name[lt + 1..gt].trim().to_string();
        let around = [name[..lt].trim(), name[gt + 1..].trim()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        from_email = around.is_empty();
        name = if around.is_empty() { email } else { around };
    }

    if style == AnnotateNames::FullName {
        return name;
    }

    if let Some(at_index) = name.find('@')
        && at_index > 0
        && !name.contains(' ')
    {
        from_email = true;
        name = name[..at_index]
            .chars()
            .map(|character| {
                if NAME_DELIMITERS.contains(&character) {
                    ' '
                } else {
                    character
                }
            })
            .collect();
    }

    let parts: Vec<&str> = name.split_whitespace().collect();
    if parts.is_empty() {
        return raw;
    }

    match style {
        AnnotateNames::Initials => parts
            .into_iter()
            .flat_map(|part| part.split(|ch: char| NAME_DELIMITERS.contains(&ch)))
            .filter(|segment| !segment.is_empty())
            .filter_map(|segment| segment.chars().next())
            .flat_map(char::to_uppercase)
            .collect(),
        AnnotateNames::FirstName => {
            let first = parts[0];
            if from_email {
                capitalize_first(first)
            } else {
                first.to_string()
            }
        }
        AnnotateNames::LastName => {
            let Some(last) = parts.last().copied() else {
                return raw;
            };
            if from_email {
                capitalize_first(last)
            } else {
                last.to_string()
            }
        }
        AnnotateNames::FullName => name,
    }
}

fn collapse_whitespace(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn capitalize_first(value: &str) -> String {
    let mut characters = value.chars();
    let Some(first) = characters.next() else {
        return String::new();
    };
    if first.is_lowercase() {
        first.to_uppercase().collect::<String>() + characters.as_str()
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gutter_layout_hides_revision_column_by_default() {
        assert!(!SHOW_ANNOTATE_REVISION_COLUMN);
        assert_eq!(
            annotate_gutter_column_chars(SHOW_ANNOTATE_REVISION_COLUMN),
            ANNOTATE_DATE_COLUMN_CHARS + ANNOTATE_AUTHOR_COLUMN_CHARS
        );
        assert_eq!(
            annotate_gutter_column_chars(true),
            ANNOTATE_DATE_COLUMN_CHARS
                + ANNOTATE_AUTHOR_COLUMN_CHARS
                + ANNOTATE_REVISION_COLUMN_CHARS
        );
    }

    #[test]
    fn date_and_author_follow_openidea_annotate_format() {
        assert_eq!(
            format_annotate_day(2026, 12, 21, false, false),
            "21/12/2026"
        );
        assert_eq!(format_annotate_day(2026, 12, 21, true, false), "Today");
        assert_eq!(format_annotate_day(2026, 12, 20, false, true), "Yesterday");
        assert_eq!(short_author_name("Ada Lovelace"), "Lovelace");
        assert_eq!(
            short_author_name("Vasya <vasya.pupkin@example.com>"),
            "Vasya"
        );
        assert_eq!(short_author_name("vasya.pupkin@example.com"), "Pupkin");
    }

    #[test]
    fn popup_actions_and_toggle_labels_match_intellij() {
        assert_eq!(
            AnnotatePopupAction::all().map(AnnotatePopupAction::label),
            [
                "Show Diff",
                "Copy Revision Number",
                "Annotate Previous Revision",
                "Show in Git Log",
            ]
        );
        assert_eq!(annotate_toggle_label(false), "Annotate with Git Blame");
        assert_eq!(annotate_toggle_label(true), "Close Annotations");
    }

    #[test]
    fn options_defaults_and_last_column_guard_match_openidea() {
        let mut options = AnnotateOptions::default();
        assert!(options.columns.date);
        assert!(options.columns.author);
        assert!(!options.columns.revision);
        assert_eq!(options.names, AnnotateNames::LastName);
        assert_eq!(options.colors, AnnotateColors::Order);

        assert!(options.columns.set_column(AnnotateColumn::Author, false));
        assert!(!options.columns.can_hide(AnnotateColumn::Date));
        assert!(!options.columns.set_column(AnnotateColumn::Date, false));
        assert!(options.columns.date);

        let mut empty = AnnotateColumns {
            date: false,
            author: false,
            revision: false,
        };
        empty.sanitize();
        assert_eq!(empty, AnnotateColumns::default());
    }

    #[test]
    fn options_saved_before_blame_options_existed_keep_the_defaults() {
        let options: AnnotateOptions =
            serde_json::from_str(r#"{"names":"fullName"}"#).expect("old options are readable");
        assert_eq!(options.names, AnnotateNames::FullName);
        assert_eq!(options.blame(), BlameOptions::default());
    }

    #[test]
    fn movement_toggles_match_the_design() {
        let mut options = AnnotateOptions::default();
        options.toggle_movement_across_files();
        assert_eq!(options.movement, BlameMovement::AcrossFiles);
        options.toggle_movement_across_files();
        assert_eq!(options.movement, BlameMovement::WithinFile);
        options.toggle_movement_within_file();
        assert_eq!(options.movement, BlameMovement::None);
    }

    #[test]
    fn author_name_styles_match_openidea() {
        assert_eq!(
            short_author_name_with_style("Ada Lovelace", AnnotateNames::Initials),
            "AL"
        );
        assert_eq!(
            short_author_name_with_style("Ada Lovelace", AnnotateNames::FirstName),
            "Ada"
        );
        assert_eq!(
            short_author_name_with_style("Ada Lovelace", AnnotateNames::LastName),
            "Lovelace"
        );
        assert_eq!(
            short_author_name_with_style(
                "Ada <ada.lovelace@example.com> Lovelace",
                AnnotateNames::FullName,
            ),
            "Ada Lovelace"
        );
        assert_eq!(
            short_author_name_with_style("vasya.pupkin@example.com", AnnotateNames::Initials),
            "VP"
        );
        assert_eq!(
            short_author_name_with_style("vasya.pupkin@example.com", AnnotateNames::FirstName),
            "Vasya"
        );
        assert_eq!(
            short_author_name_with_style("vasya.pupkin@example.com", AnnotateNames::LastName),
            "Pupkin"
        );
    }

    #[gpui::test]
    async fn annotate_options_persist_across_cache_reset(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(db::AppDatabase::test_new());
            assert!(AnnotateOptions::update(cx, |options| {
                let changed = options.columns.set_column(AnnotateColumn::Revision, true);
                options.names = AnnotateNames::Initials;
                options.colors = AnnotateColors::Author;
                changed
            }));
        });
        cx.run_until_parked();

        let reloaded = cx.update(|cx| AnnotateOptions::load_from_kvp(cx));
        assert!(reloaded.columns.revision);
        assert_eq!(reloaded.names, AnnotateNames::Initials);
        assert_eq!(reloaded.colors, AnnotateColors::Author);
    }
}
