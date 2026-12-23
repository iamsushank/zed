use std::sync::Arc;

use collections::{HashMap, HashSet};

use crate::model::{LiveTemplate, uses_selection};

const ANY_CONTEXT: &str = "any";
const SQL_STATEMENT_CONTEXT: &str = "sql-statement";
const SQL_QUERY_CONTEXT: &str = "sql-query";
const SQL_CODE_CONTEXT: &str = "sql-code";

/// The identifier template contexts use for a language, from the language's name.
pub fn language_id(language_name: &str) -> String {
    match language_name {
        "TSX" => "typescriptreact".to_string(),
        "C++" => "cpp".to_string(),
        "C#" => "csharp".to_string(),
        "Vue.js" => "vue".to_string(),
        "Shell Script" => "shellscript".to_string(),
        name => name.to_lowercase().replace(' ', "-"),
    }
}

/// Every context identifier that covers a language. JavaScript files may contain JSX, and have no
/// separate language when they do.
fn contexts_of(language: &str) -> Vec<&str> {
    let mut contexts = vec![language, ANY_CONTEXT];
    match language {
        "javascript" => contexts.push("javascriptreact"),
        "sql" => contexts.extend([SQL_STATEMENT_CONTEXT, SQL_QUERY_CONTEXT, SQL_CODE_CONTEXT]),
        _ => {}
    }
    contexts
}

/// Enabled templates by language and abbreviation, so that looking one up does not go through all
/// of them.
#[derive(Default)]
pub struct TemplateIndex {
    by_context: HashMap<String, ContextTemplates>,
    abbreviations: HashSet<String>,
}

#[derive(Default)]
struct ContextTemplates {
    by_abbreviation: HashMap<String, Vec<Arc<LiveTemplate>>>,
    by_first_character: HashMap<char, Vec<Arc<LiveTemplate>>>,
    surrounding: Vec<Arc<LiveTemplate>>,
}

impl TemplateIndex {
    pub fn new(templates: &[Arc<LiveTemplate>]) -> Self {
        let mut by_context: HashMap<String, ContextTemplates> = HashMap::default();
        let mut abbreviations = HashSet::default();
        for template in templates.iter().filter(|template| template.enabled) {
            let Some(first_character) = template.abbreviation.chars().next() else {
                continue;
            };
            let surrounds = uses_selection(&template.body);
            if !surrounds {
                abbreviations.insert(template.abbreviation.clone());
            }
            for context in &template.contexts {
                let templates = by_context.entry(context.clone()).or_default();
                if surrounds {
                    templates.surrounding.push(template.clone());
                    continue;
                }
                templates
                    .by_abbreviation
                    .entry(template.abbreviation.clone())
                    .or_default()
                    .push(template.clone());
                templates
                    .by_first_character
                    .entry(first_character.to_ascii_lowercase())
                    .or_default()
                    .push(template.clone());
            }
        }
        Self {
            by_context,
            abbreviations,
        }
    }

    /// Templates with exactly this abbreviation. Those that need a selection are left out here and
    /// in the other lookups, except for [`Self::surrounding`].
    pub fn with_abbreviation(&self, language: &str, abbreviation: &str) -> Vec<Arc<LiveTemplate>> {
        self.collect(language, |templates| {
            templates.by_abbreviation.get(abbreviation).into_iter()
        })
    }

    /// Whether any language has a template with this abbreviation. Needs no knowledge of the
    /// language, which is costlier to determine.
    pub fn has_abbreviation(&self, abbreviation: &str) -> bool {
        self.abbreviations.contains(abbreviation)
    }

    /// Whether there are templates for the language in particular, rather than for any.
    pub fn covers_language(&self, language: &str) -> bool {
        contexts_of(language)
            .into_iter()
            .filter(|context| *context != ANY_CONTEXT)
            .filter_map(|context| self.by_context.get(context))
            .any(|templates| !templates.by_abbreviation.is_empty())
    }

    /// Templates whose abbreviation starts with a character, in either case.
    pub fn with_first_character(&self, language: &str, character: char) -> Vec<Arc<LiveTemplate>> {
        self.collect(language, |templates| {
            templates
                .by_first_character
                .get(&character.to_ascii_lowercase())
                .into_iter()
        })
    }

    pub fn all(&self, language: &str) -> Vec<Arc<LiveTemplate>> {
        self.collect(language, |templates| templates.by_abbreviation.values())
    }

    /// Templates that wrap a selection.
    pub fn surrounding(&self, language: &str) -> Vec<Arc<LiveTemplate>> {
        self.collect(language, |templates| {
            std::iter::once(&templates.surrounding)
        })
    }

    fn collect<'a, I: Iterator<Item = &'a Vec<Arc<LiveTemplate>>>>(
        &'a self,
        language: &str,
        select: impl Fn(&'a ContextTemplates) -> I,
    ) -> Vec<Arc<LiveTemplate>> {
        let mut found = Vec::new();
        for context in contexts_of(language) {
            if let Some(templates) = self.by_context.get(context) {
                found.extend(select(templates).flatten().cloned());
            }
        }
        // A template can list several of the language's contexts.
        found.sort_by(|left, right| {
            (&left.abbreviation, &left.id).cmp(&(&right.abbreviation, &right.id))
        });
        found.dedup_by(|left, right| left.id == right.id);
        found
    }
}

/// Drops the templates whose contexts cover the language but not the position. `text_before` is
/// the text before the abbreviation, and only read when a template depends on it.
pub fn retain_applicable_at(
    templates: &mut Vec<Arc<LiveTemplate>>,
    language: &str,
    text_before: impl FnOnce() -> String,
) {
    let depends_on_position = |template: &LiveTemplate| {
        language == "sql"
            && !template
                .contexts
                .iter()
                .any(|context| matches!(context.as_str(), "sql" | ANY_CONTEXT | SQL_CODE_CONTEXT))
    };
    if !templates
        .iter()
        .any(|template| depends_on_position(template))
    {
        return;
    }

    let text = text_before();
    let previous = text
        .lines()
        .map(|line| line.split_once("--").map_or(line, |(code, _)| code))
        .flat_map(str::chars)
        .rfind(|character| !character.is_whitespace());
    let starts_statement = matches!(previous, None | Some(';'));
    let starts_query = starts_statement || previous == Some('(');
    templates.retain(|template| {
        !depends_on_position(template)
            || template
                .contexts
                .iter()
                .any(|context| match context.as_str() {
                    SQL_STATEMENT_CONTEXT => starts_statement,
                    SQL_QUERY_CONTEXT => starts_query,
                    _ => false,
                })
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins::builtin_templates;

    fn index() -> TemplateIndex {
        TemplateIndex::new(
            &builtin_templates()
                .into_iter()
                .map(Arc::new)
                .collect::<Vec<_>>(),
        )
    }

    fn ids(templates: &[Arc<LiveTemplate>]) -> Vec<&str> {
        templates
            .iter()
            .map(|template| template.id.as_str())
            .collect()
    }

    #[test]
    fn test_lookup_by_language() {
        let index = index();
        assert!(index.covers_language("rust") && index.covers_language("sql"));
        assert!(!index.covers_language("markdown") && !index.covers_language("yaml"));
        assert!(index.has_abbreviation("fn"));
        assert!(!index.has_abbreviation("nothing"));
        assert_eq!(ids(&index.with_abbreviation("rust", "fn")), ["rust.fn"]);
        assert_eq!(ids(&index.with_abbreviation("python", "fn")), [""; 0]);
        assert_eq!(
            ids(&index.with_abbreviation("python", "date")),
            ["any.date"]
        );
        assert_eq!(
            ids(&index.with_abbreviation("javascript", "rfc")),
            ["ts.rfc.jsx"]
        );
        assert_eq!(
            ids(&index.with_abbreviation("typescriptreact", "rfc")),
            ["ts.rfc.tsx"]
        );
        assert_eq!(ids(&index.with_abbreviation("typescript", "rfc")), [""; 0]);
        assert_eq!(
            ids(&index.with_abbreviation("javascript", "log")),
            ["ts.log"]
        );
        assert!(
            index
                .with_first_character("rust", 'P')
                .iter()
                .all(|template| template.abbreviation.starts_with('p'))
        );
        assert!(index.surrounding("java").len() > index.surrounding("rust").len());
        assert!(
            index
                .all("java")
                .iter()
                .all(|template| !uses_selection(&template.body))
        );
    }

    #[test]
    fn test_disabled_templates_are_not_found() {
        let template = LiveTemplate {
            id: "a".into(),
            abbreviation: "a".into(),
            contexts: vec!["rust".into()],
            enabled: false,
            ..LiveTemplate::default()
        };
        let index = TemplateIndex::new(&[Arc::new(template)]);
        assert!(index.all("rust").is_empty());
    }

    #[test]
    fn test_sql_templates_depend_on_the_text_before() {
        let index = index();
        let applicable = |text: &str| {
            let mut templates = index.all("sql");
            retain_applicable_at(&mut templates, "sql", || text.to_string());
            let count = |context: &str| {
                templates
                    .iter()
                    .filter(|template| template.contexts.iter().any(|other| other == context))
                    .count()
            };
            (
                count(SQL_STATEMENT_CONTEXT),
                count(SQL_QUERY_CONTEXT),
                count(SQL_CODE_CONTEXT),
            )
        };
        assert_eq!(applicable(""), (5, 4, 1));
        assert_eq!(applicable("select 1;\n-- next\n"), (5, 4, 1));
        assert_eq!(applicable("select * from ("), (0, 4, 1));
        assert_eq!(applicable("select "), (0, 0, 1));
    }

    #[test]
    fn test_language_ids() {
        for (name, id) in [
            ("Rust", "rust"),
            ("TSX", "typescriptreact"),
            ("C++", "cpp"),
            ("Vue.js", "vue"),
            ("Plain Text", "plain-text"),
        ] {
            assert_eq!(language_id(name), id);
        }
    }
}
