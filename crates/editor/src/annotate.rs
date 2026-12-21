//! IntelliJ-style "Annotate with Git Blame" gutter labels, age tint, and popup actions.

pub const ANNOTATE_DATE_COLUMN_CHARS: usize = 10;
pub const ANNOTATE_AUTHOR_COLUMN_CHARS: usize = 16;
pub const ANNOTATE_REVISION_COLUMN_CHARS: usize = 8;
pub const SHOW_ANNOTATE_REVISION_COLUMN: bool = false;

const NAME_DELIMITERS: &[char] = &['.', ',', '<', '>', '(', ')', '"', ':', '_', '-'];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnotateAgeBucket {
    Today,
    ThisWeek,
    ThisMonth,
    ThisYear,
    Older,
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

pub fn annotate_show_labels(previous_sha: Option<&str>, current_sha: &str) -> bool {
    previous_sha != Some(current_sha)
}

pub fn annotate_age_bucket(commit_unix: i64, now_unix: i64) -> AnnotateAgeBucket {
    let age_seconds = now_unix.saturating_sub(commit_unix).max(0);
    const DAY: i64 = 86_400;
    if age_seconds < DAY {
        AnnotateAgeBucket::Today
    } else if age_seconds < 7 * DAY {
        AnnotateAgeBucket::ThisWeek
    } else if age_seconds < 30 * DAY {
        AnnotateAgeBucket::ThisMonth
    } else if age_seconds < 365 * DAY {
        AnnotateAgeBucket::ThisYear
    } else {
        AnnotateAgeBucket::Older
    }
}

pub fn annotate_age_opacity(bucket: AnnotateAgeBucket) -> f32 {
    match bucket {
        AnnotateAgeBucket::Today => 0.45,
        AnnotateAgeBucket::ThisWeek => 0.34,
        AnnotateAgeBucket::ThisMonth => 0.24,
        AnnotateAgeBucket::ThisYear => 0.15,
        AnnotateAgeBucket::Older => 0.08,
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
    let Some(last) = parts.last().copied() else {
        return raw;
    };
    if from_email {
        capitalize_first(last)
    } else {
        last.to_string()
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
    fn consecutive_commit_lines_show_labels_only_on_the_first_line() {
        assert!(annotate_show_labels(None, "aaa"));
        assert!(!annotate_show_labels(Some("aaa"), "aaa"));
        assert!(annotate_show_labels(Some("aaa"), "bbb"));
    }

    #[test]
    fn age_buckets_are_stronger_for_recent_commits() {
        let now = 1_800_000_000;
        assert_eq!(annotate_age_bucket(now, now), AnnotateAgeBucket::Today);
        assert_eq!(
            annotate_age_bucket(now - 2 * 86_400, now),
            AnnotateAgeBucket::ThisWeek
        );
        assert_eq!(
            annotate_age_bucket(now - 10 * 86_400, now),
            AnnotateAgeBucket::ThisMonth
        );
        assert_eq!(
            annotate_age_bucket(now - 40 * 86_400, now),
            AnnotateAgeBucket::ThisYear
        );
        assert_eq!(
            annotate_age_bucket(now - 400 * 86_400, now),
            AnnotateAgeBucket::Older
        );
        assert!(
            annotate_age_opacity(AnnotateAgeBucket::Today)
                > annotate_age_opacity(AnnotateAgeBucket::Older)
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
}
