//! File templates ("New ▸ Rust File", "Java Class"): naming, package inference and rendering.
//! Contains no UI and reads no files; whoever creates a file hands in what was read.
//!
//! Bodies use `$NAME$`, `$PACKAGE$`, `$FILE_NAME$`, `$PROJECT_NAME$`, `$USER$`, `$DATE$`,
//! `$TIME$`, `$YEAR$` and `$END$` (the caret), or IntelliJ's `${NAME}` spelling.
//! `#parse("File Header")` inserts an include or code template.

mod builtins;
mod store;

use std::sync::LazyLock;

use chrono::{DateTime, Datelike as _, FixedOffset};
use collections::HashSet;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::expression::words;

pub use builtins::{builtin_code_templates, builtin_file_templates, builtin_includes};
pub(crate) use store::init;
pub use store::{
    FileTemplateCustomizations, FileTemplateFile, FileTemplateStore, ProjectFileTemplates,
    TemplateScheme,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NameStyle {
    #[default]
    AsIs,
    Snake,
    Pascal,
    Kebab,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackageStyle {
    Jvm,
    Go,
    Php,
    Csharp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileTemplate {
    /// Stable identity. In the user's file this is the key the template is stored under.
    #[serde(skip)]
    pub id: String,
    pub name: String,
    /// Without the dot. Empty when the entered name is the whole file name.
    #[serde(default)]
    pub extension: String,
    #[serde(default)]
    pub name_style: NameStyle,
    /// How `$PACKAGE$` is derived from the directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_style: Option<PackageStyle>,
    /// Whether `com.acme.Name` creates the directories of the package.
    #[serde(default)]
    pub dotted_packages: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub default_name: String,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    pub kinds: Vec<FileTemplateKind>,
    /// Fields this version does not know, kept so that saving does not drop them.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

fn enabled_by_default() -> bool {
    true
}

impl Default for FileTemplate {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            extension: String::new(),
            name_style: NameStyle::default(),
            package_style: None,
            dotted_packages: false,
            default_name: String::new(),
            enabled: enabled_by_default(),
            kinds: Vec::new(),
            other: serde_json::Map::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileTemplateKind {
    pub id: String,
    pub label: String,
    pub body: String,
    /// The extension of the files of this kind when it is not the template's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extension: Option<String>,
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

/// A fragment for `#parse` (the Includes tab) or a Code tab template.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TemplateFragment {
    /// The name `#parse` refers to, e.g. `File Header`.
    pub name: String,
    pub body: String,
    /// What uses a built-in code template.
    #[serde(skip)]
    pub description: String,
}

impl FileTemplate {
    pub fn extension_of<'a>(&'a self, kind: Option<&'a FileTemplateKind>) -> &'a str {
        kind.and_then(|kind| kind.extension.as_deref())
            .unwrap_or(&self.extension)
    }

    /// A file name the template could create, to pick the icon of its file type by.
    pub fn sample_file_name(&self, kind: Option<&FileTemplateKind>) -> String {
        let name = if self.default_name.is_empty() {
            "name"
        } else {
            &self.default_name
        };
        match self.extension_of(kind) {
            "" => name.to_string(),
            extension => format!("{name}.{extension}"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct PlannedFile {
    /// Directories below the target directory, which may not exist yet.
    pub directories: Vec<String>,
    /// The value of `$NAME$`.
    pub name: String,
    pub file_name: String,
}

/// Resolves the entered name: strips a typed extension, allows `sub/dir/name` (and
/// `com.acme.Name` for JVM templates) and applies the naming style. `None` for a name that can't
/// be a file.
pub fn plan_file(
    template: &FileTemplate,
    kind: Option<&FileTemplateKind>,
    input: &str,
) -> Option<PlannedFile> {
    let input = input.trim().replace('\\', "/");
    let mut input = input.trim_matches('/');
    if input.is_empty() {
        return None;
    }
    let extension = match template.extension_of(kind) {
        "" => String::new(),
        extension => format!(".{extension}"),
    };
    if !extension.is_empty()
        && let Some(stem_length) = input.len().checked_sub(extension.len())
        && let Some((stem, typed)) = input.split_at_checked(stem_length)
        && typed.eq_ignore_ascii_case(&extension)
    {
        input = stem;
    }
    let mut parts = input
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    if template.dotted_packages
        && let [only] = parts.as_slice()
    {
        let segments = only.split('.').collect::<Vec<_>>();
        let is_qualified_name = segments.len() > 1
            && segments.iter().all(|segment| {
                !segment.is_empty()
                    && segment
                        .chars()
                        .all(|character| character.is_alphanumeric() || "_$".contains(character))
            });
        if is_qualified_name {
            parts = segments;
        }
    }
    let is_invalid = |part: &&str| {
        matches!(*part, "." | "..")
            || part
                .chars()
                .any(|character| character.is_control() || "<>:\"|?*".contains(character))
    };
    if parts.iter().any(is_invalid) {
        return None;
    }
    let last = parts.pop()?;
    let name = style_name(last, template.name_style);
    if name.is_empty() {
        return None;
    }
    let file_name = format!("{name}{extension}");
    if matches!(file_name.as_str(), "." | "..") {
        return None;
    }
    Some(PlannedFile {
        directories: parts.into_iter().map(str::to_string).collect(),
        name,
        file_name,
    })
}

pub fn style_name(name: &str, style: NameStyle) -> String {
    let joined = |separator: &str| {
        words(name)
            .iter()
            .map(|word| word.to_lowercase())
            .collect::<Vec<_>>()
            .join(separator)
    };
    let styled = match style {
        NameStyle::AsIs => return name.to_string(),
        NameStyle::Snake => joined("_"),
        NameStyle::Kebab => joined("-"),
        NameStyle::Pascal => {
            let is_pascal_case = name.starts_with(|first: char| first.is_ascii_uppercase())
                && name
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric());
            if is_pascal_case {
                return name.to_string();
            }
            words(name)
                .iter()
                .map(|word| {
                    let mut characters = word.chars();
                    characters
                        .next()
                        .map(|first| {
                            first
                                .to_uppercase()
                                .chain(characters.as_str().to_lowercase().chars())
                                .collect::<String>()
                        })
                        .unwrap_or_default()
                })
                .collect()
        }
    };
    if styled.is_empty() {
        name.to_string()
    } else {
        styled
    }
}

fn is_identifier(text: &str) -> bool {
    let mut characters = text.chars();
    characters
        .next()
        .is_some_and(|first| first.is_alphabetic() || "_$".contains(first))
        && characters.all(|character| character.is_alphanumeric() || "_$".contains(character))
}

/// The Java or Kotlin package of a directory, given by its path below the project root. It is
/// derived from the conventional layouts: `src/main/kotlin/com/acme` is `com.acme`.
pub fn infer_jvm_package(directory: &[&str]) -> String {
    const LANGUAGE_ROOTS: [&str; 4] = ["java", "kotlin", "scala", "groovy"];
    let Some(source_index) = directory.iter().rposition(|segment| *segment == "src") else {
        return String::new();
    };
    let below_source = directory.get(source_index + 1..).unwrap_or_default();
    let package = match below_source
        .iter()
        .rposition(|segment| LANGUAGE_ROOTS.contains(segment))
    {
        Some(language_index) => below_source.get(language_index + 1..).unwrap_or_default(),
        // `src/main` without a language root has no package of its own.
        None => match below_source {
            ["main" | "test", rest @ ..] => rest,
            _ => below_source,
        },
    };
    let package = package
        .iter()
        .map(|segment| segment.replace('-', "_"))
        .collect::<Vec<_>>();
    if package.iter().all(|segment| is_identifier(segment)) {
        package.join(".")
    } else {
        String::new()
    }
}

/// The Go package of a directory: that of a file already in it, `main` below `cmd`, otherwise
/// the directory's name.
pub fn infer_go_package(
    root_name: &str,
    directory: &[&str],
    sibling_package: Option<&str>,
) -> String {
    if let Some(package) = sibling_package {
        return package.to_string();
    }
    let below_cmd = directory
        .split_last()
        .is_some_and(|(_, parents)| parents.contains(&"cmd"));
    if below_cmd {
        return "main".to_string();
    }
    let name = directory
        .last()
        .copied()
        .unwrap_or(root_name)
        .to_lowercase()
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || *character == '_')
        .collect::<String>();
    if name.is_empty() || name.starts_with(|first: char| first.is_ascii_digit()) {
        "main".to_string()
    } else {
        name
    }
}

fn captured(expression: &LazyLock<Option<Regex>>, text: &str) -> Option<String> {
    let captures = expression.as_ref()?.captures(text)?;
    Some(captures.get(1)?.as_str().to_string())
}

/// The package a Go file declares, without the suffix of an external test package.
pub fn go_package_of(source: &str) -> Option<String> {
    static PACKAGE: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?m)^\s*package\s+([A-Za-z_]\w*)").ok());
    let package = captured(&PACKAGE, source)?;
    Some(match package.strip_suffix("_test") {
        Some(stripped) => stripped.to_string(),
        None => package,
    })
}

/// `autoload.psr-4` and `autoload-dev.psr-4` of a composer.json: namespace prefixes with the
/// folders, relative to it, that they stand for.
pub fn composer_psr4(composer_json: &str) -> Vec<(String, String)> {
    let Ok(data) = serde_json::from_str::<serde_json::Value>(composer_json) else {
        return Vec::new();
    };
    let mut mappings = Vec::new();
    for section in ["autoload", "autoload-dev"] {
        let Some(map) = data
            .get(section)
            .and_then(|section| section.get("psr-4"))
            .and_then(|map| map.as_object())
        else {
            continue;
        };
        for (prefix, value) in map {
            let folders = match value {
                serde_json::Value::Array(folders) => folders.iter().collect(),
                folder => vec![folder],
            };
            for folder in folders.into_iter().filter_map(|folder| folder.as_str()) {
                let folder = folder.replace('\\', "/");
                let folder = folder.strip_prefix("./").unwrap_or(&folder);
                mappings.push((prefix.clone(), folder.trim_end_matches('/').to_string()));
            }
        }
    }
    mappings
}

/// The PHP namespace of a directory below the folder of a composer.json: the prefix of the longest
/// mapped folder containing it, then the folders below that one.
pub fn infer_php_namespace(directory: &[&str], mappings: &[(String, String)]) -> String {
    let mut best: Option<(&str, usize)> = None;
    for (prefix, folder) in mappings {
        let segments = folder
            .split('/')
            .filter(|segment| !segment.is_empty() && *segment != ".")
            .collect::<Vec<_>>();
        if directory.starts_with(&segments) && best.is_none_or(|(_, depth)| segments.len() > depth)
        {
            best = Some((prefix, segments.len()));
        }
    }
    let Some((prefix, depth)) = best else {
        return String::new();
    };
    let parts = prefix
        .split('\\')
        .filter(|part| !part.is_empty())
        .chain(directory.iter().skip(depth).copied())
        .collect::<Vec<_>>();
    let is_name = |part: &&str| {
        !part.starts_with(|first: char| first.is_ascii_digit())
            && part.chars().all(|character| {
                !character.is_ascii() || character.is_ascii_alphanumeric() || character == '_'
            })
    };
    if parts.iter().all(is_name) {
        parts.join("\\")
    } else {
        String::new()
    }
}

/// A folder or project name as a C# identifier: other characters become `_`, as Rider does.
fn csharp_identifier(text: &str) -> String {
    let identifier = text
        .chars()
        .map(|character| {
            if character.is_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if identifier.starts_with(|first: char| first.is_numeric()) {
        format!("_{identifier}")
    } else {
        identifier
    }
}

/// The `<RootNamespace>` of a .csproj, else its file name.
pub fn csproj_root_namespace(project_file: &str, file_name: &str) -> String {
    static ROOT_NAMESPACE: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?i)<RootNamespace>\s*([^<]*?)\s*</RootNamespace>").ok());
    let name = captured(&ROOT_NAMESPACE, project_file)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| {
            file_name
                .rsplit_once('.')
                .map_or(file_name, |(stem, _)| stem)
                .to_string()
        });
    name.split('.')
        .filter(|part| !part.is_empty())
        .map(csharp_identifier)
        .collect::<Vec<_>>()
        .join(".")
}

/// Whether a .csproj's C# version has file-scoped namespaces (C# 10).
pub fn csproj_file_scoped(project_file: &str) -> bool {
    static LANGUAGE_VERSION: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?i)<LangVersion>\s*([^<]*?)\s*</LangVersion>").ok());
    static FRAMEWORKS: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"(?i)<TargetFrameworks?>\s*([^<]*?)\s*</TargetFrameworks?>").ok()
    });
    if let Some(version) = captured(&LANGUAGE_VERSION, project_file) {
        if ["latest", "latestmajor", "preview"]
            .iter()
            .any(|latest| version.eq_ignore_ascii_case(latest))
        {
            return true;
        }
        if let Ok(version) = version.parse::<f32>() {
            return version >= 10.;
        }
    }
    if project_file.contains("<TargetFrameworkVersion>") {
        return false;
    }
    let Some(frameworks) = captured(&FRAMEWORKS, project_file) else {
        return true;
    };
    frameworks
        .split(';')
        .map(str::trim)
        .filter(|framework| !framework.is_empty())
        .all(|framework| {
            framework
                .strip_prefix("net")
                .and_then(|version| version.split_once('.'))
                .and_then(|(major, _)| major.parse::<u32>().ok())
                .is_some_and(|major| major >= 6)
        })
}

/// The namespace of a directory below a .csproj: the root namespace and each folder.
pub fn infer_csharp_namespace(directory: &[&str], root_namespace: &str) -> String {
    root_namespace
        .split('.')
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .chain(directory.iter().map(|folder| csharp_identifier(folder)))
        .collect::<Vec<_>>()
        .join(".")
}

/// Rewrites `namespace $PACKAGE$;` as a namespace block, for C# before 10.
pub fn block_scoped_namespace(body: &str) -> String {
    let body = body.replace("\r\n", "\n");
    let Some((before, after)) = body.split_once("namespace $PACKAGE$;\n") else {
        return body;
    };
    let after = after.strip_prefix('\n').unwrap_or(after);
    let indented = after
        .trim_end_matches('\n')
        .split('\n')
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("    {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("{before}namespace $PACKAGE$\n{{\n{indented}\n}}\n")
}

/// Finds the body of an include or code template by its `#parse` name. Includes come first.
pub fn find_fragment<'a>(
    includes: &'a [TemplateFragment],
    code_templates: &'a [TemplateFragment],
    name: &str,
) -> Option<&'a str> {
    [includes, code_templates]
        .into_iter()
        .find_map(|fragments| {
            fragments
                .iter()
                .find(|fragment| fragment.name == name)
                .or_else(|| {
                    // IntelliJ's names carry the extension (`File Header.java`).
                    fragments.iter().find(|fragment| {
                        name.strip_prefix(fragment.name.as_str())
                            .is_some_and(|rest| rest.starts_with('.'))
                    })
                })
                .map(|fragment| fragment.body.as_str())
        })
}

/// Expands `#parse("name")`, nested a few levels deep. Unknown names stay as written, and a line
/// whose include is empty disappears.
pub fn expand_includes<'a>(body: &str, resolve: &dyn Fn(&str) -> Option<&'a str>) -> String {
    expand_includes_at(body, resolve, 0)
}

fn expand_includes_at<'a>(
    body: &str,
    resolve: &dyn Fn(&str) -> Option<&'a str>,
    depth: usize,
) -> String {
    static DIRECTIVE: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r#"#parse\(\s*"([^"]+)"\s*\)"#).ok());
    let Some(directive) = DIRECTIVE.as_ref() else {
        return body.to_string();
    };
    if depth > 4 || !body.contains("#parse") {
        return body.to_string();
    }
    let expand = |included: &str| {
        let included = included.replace("\r\n", "\n");
        let included = included.strip_suffix('\n').unwrap_or(&included);
        expand_includes_at(included, resolve, depth + 1)
    };
    let mut lines = Vec::new();
    for line in body.split('\n') {
        let trimmed = line.trim_matches([' ', '\t']);
        let whole_line = directive.captures(trimmed).filter(|captures| {
            captures
                .get(0)
                .is_some_and(|matched| matched.len() == trimmed.len())
        });
        let Some(captures) = whole_line else {
            lines.push(
                directive
                    .replace_all(line, |captures: &regex::Captures| {
                        match captures.get(1).and_then(|name| resolve(name.as_str())) {
                            Some(included) => expand(included),
                            None => captures
                                .get(0)
                                .map(|matched| matched.as_str().to_string())
                                .unwrap_or_default(),
                        }
                    })
                    .into_owned(),
            );
            continue;
        };
        let Some(included) = captures.get(1).and_then(|name| resolve(name.as_str())) else {
            lines.push(line.to_string());
            continue;
        };
        let included = expand(included);
        if included.is_empty() {
            continue;
        }
        let indentation = line
            .chars()
            .take_while(|character| matches!(character, ' ' | '\t'))
            .collect::<String>();
        for included_line in included.split('\n') {
            if included_line.is_empty() {
                lines.push(String::new());
            } else {
                lines.push(format!("{indentation}{included_line}"));
            }
        }
    }
    lines.join("\n")
}

pub struct FileTemplateVariables<'a> {
    pub name: &'a str,
    pub file_name: &'a str,
    pub package: &'a str,
    pub project_name: &'a str,
    pub user: &'a str,
    pub now: DateTime<FixedOffset>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct RenderedFile {
    pub text: String,
    /// Byte offset of `$END$`, else the end of the text.
    pub caret: usize,
}

pub fn render_file_template<'a>(
    body: &str,
    variables: &FileTemplateVariables,
    resolve: &dyn Fn(&str) -> Option<&'a str>,
) -> RenderedFile {
    let date = variables.now.format("%Y-%m-%d").to_string();
    let time = variables.now.format("%H:%M").to_string();
    let year = variables.now.year().to_string();
    let value = |key: &str| match key {
        "NAME" => Some(variables.name),
        "FILE_NAME" => Some(variables.file_name),
        "PACKAGE" | "PACKAGE_NAME" => Some(variables.package),
        "PROJECT_NAME" => Some(variables.project_name),
        "USER" => Some(variables.user),
        "DATE" => Some(date.as_str()),
        "TIME" => Some(time.as_str()),
        "YEAR" => Some(year.as_str()),
        _ => None,
    };

    let expanded = expand_includes(&body.replace("\r\n", "\n"), resolve);
    let source = if variables.package.is_empty() {
        without_package_lines(&expanded)
    } else {
        expanded
    };

    let mut text = String::new();
    let mut caret = None;
    let mut rest = source.as_str();
    while let Some(dollar) = rest.find('$') {
        text.push_str(rest.get(..dollar).unwrap_or_default());
        let after = rest.get(dollar + 1..).unwrap_or_default();
        if let Some(after_pair) = after.strip_prefix('$') {
            text.push('$');
            rest = after_pair;
            continue;
        }
        let placeholder = match after.strip_prefix('{') {
            Some(braced) => braced.split_once('}'),
            None => after.split_once('$'),
        };
        match placeholder {
            Some(("END", following)) => {
                caret.get_or_insert(text.len());
                rest = following;
            }
            Some((key, following)) if value(key).is_some() => {
                text.push_str(value(key).unwrap_or_default());
                rest = following;
            }
            _ => {
                text.push('$');
                rest = after;
            }
        }
    }
    text.push_str(rest);
    let caret = caret.unwrap_or(text.len());
    RenderedFile { text, caret }
}

/// Drops the lines that mention the package, together with one blank line following each.
fn without_package_lines(body: &str) -> String {
    let mentions_package = |line: &str| {
        [
            "$PACKAGE$",
            "$PACKAGE_NAME$",
            "${PACKAGE}",
            "${PACKAGE_NAME}",
        ]
        .iter()
        .any(|variable| line.contains(variable))
    };
    let mut lines = body.split('\n').peekable();
    let mut kept = Vec::new();
    while let Some(line) = lines.next() {
        if mentions_package(line) {
            // The empty string after a final newline is not a blank line.
            let mut following = lines.clone();
            if following.next().is_some_and(|next| next.trim().is_empty())
                && following.next().is_some()
            {
                lines.next();
            }
            continue;
        }
        kept.push(line);
    }
    kept.join("\n")
}

/// The kind of project a root directory holds, going by the names of its entries. Directories are
/// listed with a trailing `/`.
pub fn detect_project_type(entries: &HashSet<String>) -> Option<&'static str> {
    let has = |name: &str| entries.contains(name);
    let has_any = |names: &[&str]| names.iter().any(|name| entries.contains(*name));
    let has_suffix = |suffixes: &[&str]| {
        entries.iter().any(|entry| {
            let entry = entry.trim_end_matches('/').to_ascii_lowercase();
            suffixes.iter().any(|suffix| entry.ends_with(suffix))
        })
    };
    let is_vite_config = |entry: &String| {
        entry.strip_prefix("vite.config.").is_some_and(|extension| {
            matches!(extension, "js" | "ts" | "cjs" | "cts" | "mjs" | "mts")
        })
    };
    // The first match wins: specific build markers come before their generic fallbacks.
    let types: [(&str, bool); 17] = [
        ("flutter", has("pubspec.yaml") && has(".metadata")),
        ("dart", has("pubspec.yaml")),
        (
            "vite",
            has("package.json") && entries.iter().any(is_vite_config),
        ),
        (
            "gradle",
            has_any(&[
                "build.gradle.kts",
                "build.gradle",
                "settings.gradle.kts",
                "settings.gradle",
            ]),
        ),
        ("maven", has("pom.xml")),
        ("go", has_any(&["go.mod", "go.work"])),
        ("cargo", has("Cargo.toml")),
        (
            "python",
            has_any(&[
                "pyproject.toml",
                "requirements.txt",
                "Pipfile",
                "setup.py",
                "setup.cfg",
            ]),
        ),
        ("node", has("package.json")),
        ("php", has("composer.json")),
        ("ruby", has("Gemfile")),
        (
            "swift",
            has("Package.swift") || has_suffix(&[".xcodeproj", ".xcworkspace"]),
        ),
        ("zig", has("build.zig")),
        ("godot", has("project.godot")),
        ("cmake", has("CMakeLists.txt")),
        ("make", has_any(&["Makefile", "makefile", "GNUmakefile"])),
        // Before .NET: the solution an Unreal project generates is not a C# one.
        ("unreal", has_suffix(&[".uproject"])),
    ];
    types
        .into_iter()
        .find_map(|(name, matches)| matches.then_some(name))
        .or_else(|| has_suffix(&[".csproj", ".fsproj", ".sln", ".slnx"]).then_some("dotnet"))
}

/// Whether the New menu offers a template in a project of this type. An unknown type offers
/// everything.
pub fn offered_in_new_menu(template: &FileTemplate, project_type: Option<&str>) -> bool {
    let project_types: &[&str] = match template.id.as_str() {
        // The New menu has its own File entry.
        "file" => return false,
        // Only of use to a Java web application.
        "tomcat-context" => {
            return template.enabled && matches!(project_type, Some("maven" | "gradle"));
        }
        "vue" | "svelte" => &["vite", "node"],
        "rust" => &["cargo"],
        "python" | "jupyter" => &["python"],
        "go" | "go-mod" => &["go"],
        "zig" => &["zig"],
        "cpp-source" | "cpp-header" => &["cmake", "make", "unreal"],
        "php" | "php-class" => &["php"],
        "java" | "kotlin" => &["maven", "gradle"],
        _ => &[],
    };
    template.enabled
        && (project_types.is_empty()
            || project_type.is_none_or(|project_type| project_types.contains(&project_type)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;

    fn builtin(id: &str) -> FileTemplate {
        builtin_file_templates()
            .into_iter()
            .find(|template| template.id == id)
            .unwrap()
    }

    fn kind<'a>(template: &'a FileTemplate, id: &str) -> &'a FileTemplateKind {
        template.kinds.iter().find(|kind| kind.id == id).unwrap()
    }

    fn planned_path(template: &FileTemplate, input: &str) -> Option<String> {
        let plan = plan_file(template, None, input)?;
        Some(
            plan.directories
                .iter()
                .chain([&plan.file_name])
                .cloned()
                .collect::<Vec<_>>()
                .join("/"),
        )
    }

    fn render(body: &str, name: &str, package: &str) -> RenderedFile {
        let includes = builtin_includes();
        let code_templates = builtin_code_templates();
        render_file_template(
            body,
            &FileTemplateVariables {
                name,
                file_name: name,
                package,
                project_name: "project",
                user: "ann",
                now: FixedOffset::east_opt(0)
                    .unwrap()
                    .with_ymd_and_hms(2030, 2, 1, 9, 5, 0)
                    .unwrap(),
            },
            &|name| find_fragment(&includes, &code_templates, name),
        )
    }

    fn segments(path: &str) -> Vec<&str> {
        path.split('/').filter(|part| !part.is_empty()).collect()
    }

    #[test]
    fn plans_names_with_styles_directories_and_extensions() {
        for (id, input, expected) in [
            ("rust", "HttpClient", "http_client.rs"),
            ("zig", "HttpServer", "http_server.zig"),
            ("tsx", "user-card.tsx", "UserCard.tsx"),
            ("tsx", "APIClient", "APIClient.tsx"),
            ("java", "com.acme.Foo", "com/acme/Foo.java"),
            ("java", "Foo.java", "Foo.java"),
            ("file", "notes/todo.txt", "notes/todo.txt"),
            ("file", "\\notes\\todo\\", "notes/todo"),
            ("jupyter", "analysis.IPYNB", "analysis.ipynb"),
            ("dockerfile", "Dockerfile", "Dockerfile"),
            ("editorconfig", ".editorconfig", ".editorconfig"),
            ("go-mod", "go", "go.mod"),
            ("markdown", "é", "é.md"),
        ] {
            assert_eq!(
                planned_path(&builtin(id), input).as_deref(),
                Some(expected),
                "{id} {input}"
            );
        }
        for input in ["", "  ", "/", "../x", "a/../b", "./x", "a?", "a:b", "a\nb"] {
            assert_eq!(planned_path(&builtin("file"), input), None, "{input:?}");
        }
    }

    #[test]
    fn kind_picks_the_extension() {
        let stylesheet = builtin("stylesheet");
        let plan = plan_file(&stylesheet, Some(kind(&stylesheet, "scss")), "main.scss").unwrap();
        assert_eq!(plan.file_name, "main.scss");
        assert_eq!(plan.name, "main");
        assert_eq!(
            stylesheet.sample_file_name(Some(kind(&stylesheet, "less"))),
            "name.less"
        );
    }

    #[test]
    fn infers_jvm_packages() {
        for (directory, package) in [
            ("src/main/kotlin/com/acme", "com.acme"),
            ("app/src/test/java/org/x/util", "org.x.util"),
            ("shared/src/commonMain/kotlin/io/k", "io.k"),
            ("src/com/acme", "com.acme"),
            ("src/main/java", ""),
            ("docs", ""),
            ("src/main/java/my-app/x", "my_app.x"),
            ("src/main/java/1bad", ""),
        ] {
            assert_eq!(
                infer_jvm_package(&segments(directory)),
                package,
                "{directory}"
            );
        }
    }

    #[test]
    fn infers_go_packages() {
        assert_eq!(
            infer_go_package("p", &segments("internal/store"), None),
            "store"
        );
        assert_eq!(infer_go_package("p", &segments("cmd/server"), None), "main");
        assert_eq!(
            infer_go_package("p", &segments("pkg/http-util"), None),
            "httputil"
        );
        assert_eq!(
            infer_go_package("p", &segments("pkg/x"), Some("xsvc")),
            "xsvc"
        );
        assert_eq!(infer_go_package("my-mod", &[], None), "mymod");
        assert_eq!(infer_go_package("2go", &[], None), "main");
        assert_eq!(
            go_package_of("// doc\npackage store_test\n").as_deref(),
            Some("store")
        );
    }

    #[test]
    fn infers_php_namespaces() {
        let mappings = composer_psr4(
            r#"{"autoload": {"psr-4": {"App\\": "src/", "Legacy\\": ["src/legacy/", "lib"]}},
                "autoload-dev": {"psr-4": {"App\\Tests\\": "./tests"}}}"#,
        );
        for (directory, namespace) in [
            ("src/Http", "App\\Http"),
            ("src", "App"),
            ("src/legacy/Billing", "Legacy\\Billing"),
            ("tests/Service", "App\\Tests\\Service"),
            ("config", ""),
            ("src/my-dir", ""),
        ] {
            assert_eq!(
                infer_php_namespace(&segments(directory), &mappings),
                namespace,
                "{directory}"
            );
        }
        assert!(composer_psr4("{ not json").is_empty());
    }

    #[test]
    fn infers_csharp_namespaces() {
        assert_eq!(
            csproj_root_namespace("<Project/>", "My.App.csproj"),
            "My.App"
        );
        assert_eq!(
            csproj_root_namespace("<RootNamespace>Acme.Shop</RootNamespace>", "Web.csproj"),
            "Acme.Shop"
        );
        assert_eq!(csproj_root_namespace("", "my-app.csproj"), "my_app");
        assert_eq!(
            infer_csharp_namespace(&segments("Services/Billing"), "Acme.Shop"),
            "Acme.Shop.Services.Billing"
        );
        assert_eq!(
            infer_csharp_namespace(&segments("2024-data"), "App"),
            "App._2024_data"
        );
        let sdk = |properties: &str| format!("<Project>{properties}</Project>");
        for (properties, file_scoped) in [
            ("<TargetFramework>net8.0</TargetFramework>", true),
            ("<TargetFrameworks>net6.0;net8.0</TargetFrameworks>", true),
            (
                "<TargetFrameworks>netstandard2.0;net8.0</TargetFrameworks>",
                false,
            ),
            ("<TargetFramework>net48</TargetFramework>", false),
            ("<TargetFramework>net5.0</TargetFramework>", false),
            (
                "<TargetFramework>netstandard2.1</TargetFramework><LangVersion>latest</LangVersion>",
                true,
            ),
            (
                "<TargetFrameworkVersion>v4.7.1</TargetFrameworkVersion><LangVersion>9.0</LangVersion>",
                false,
            ),
        ] {
            assert_eq!(
                csproj_file_scoped(&sdk(properties)),
                file_scoped,
                "{properties}"
            );
        }
    }

    #[test]
    fn renders_variables_and_places_the_caret() {
        let java = builtin("java");
        let rendered = render(&kind(&java, "class").body, "Foo", "com.acme");
        assert_eq!(
            rendered.text,
            "package com.acme;\n\npublic class Foo {\n    \n}\n"
        );
        assert_eq!(&rendered.text[rendered.caret..], "\n}\n");

        assert_eq!(
            render("a$$b $YEAR$ ${DATE} $TIME$ $USER$ $OTHER$ $x", "n", ""),
            RenderedFile {
                text: "a$b 2030 2030-02-01 09:05 ann $OTHER$ $x".to_string(),
                caret: 40,
            }
        );
        assert_eq!(
            render("$END$a$END$", "n", ""),
            RenderedFile {
                text: "a".to_string(),
                caret: 0
            }
        );
    }

    #[test]
    fn drops_package_lines_without_a_package() {
        let kotlin = builtin("kotlin");
        assert_eq!(
            render(&kind(&kotlin, "class").body, "Foo", "").text,
            "class Foo {\n    \n}\n"
        );
        assert_eq!(render("package ${PACKAGE}\n", "n", "").text, "");
        let php = builtin("php-class");
        assert_eq!(
            render(&kind(&php, "class").body, "Foo", "").text,
            "<?php\n\nclass Foo\n{\n    \n}\n"
        );
    }

    #[test]
    fn expands_includes_with_the_indentation_of_the_directive() {
        let includes = [
            TemplateFragment {
                name: "File Header".to_string(),
                body: "/**\n * @author $USER$\n */\n".to_string(),
                ..TemplateFragment::default()
            },
            TemplateFragment {
                name: "Empty".to_string(),
                ..TemplateFragment::default()
            },
            TemplateFragment {
                name: "Method".to_string(),
                body: "@Test\nvoid test() {\n    $END$\n}\n".to_string(),
                ..TemplateFragment::default()
            },
        ];
        let resolve = |name: &str| find_fragment(&includes, &[], name);
        assert_eq!(
            expand_includes(
                "#parse(\"File Header.java\")\nclass A {\n    #parse(\"Method\")\n}",
                &resolve
            ),
            "/**\n * @author $USER$\n */\nclass A {\n    @Test\n    void test() {\n        $END$\n    }\n}"
        );
        assert_eq!(expand_includes("a\n#parse(\"Empty\")\nb", &resolve), "a\nb");
        assert_eq!(
            expand_includes("#parse(\"Missing\")", &resolve),
            "#parse(\"Missing\")"
        );
        assert_eq!(expand_includes("x #parse(\"Empty\") y", &resolve), "x  y");

        let java = builtin("java");
        let test = render(&kind(&java, "test").body, "FooTest", "");
        assert!(test.text.starts_with("import org.junit"));
        assert!(
            test.text
                .contains("class FooTest {\n\n    @Test\n    void test() {\n        \n    }\n}\n")
        );
    }

    #[test]
    fn rewrites_file_scoped_namespaces_as_blocks() {
        let csharp = builtin("csharp");
        let body = &kind(&csharp, "class").body;
        assert_eq!(
            render(body, "Order", "Acme").text,
            "namespace Acme;\n\npublic class Order\n{\n    \n}\n"
        );
        assert_eq!(
            render(&block_scoped_namespace(body), "Order", "Acme").text,
            "namespace Acme\n{\n    public class Order\n    {\n        \n    }\n}\n"
        );
    }

    #[test]
    fn ships_every_builtin_except_the_unity_ones() {
        let templates = builtin_file_templates();
        let ids = templates
            .iter()
            .map(|template| template.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids.len(), 31);
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len());
        assert!(!ids.contains(&"asmdef") && !ids.contains(&"asmref"));
        assert!(templates.iter().all(|template| !template.kinds.is_empty()));
        let jupyter = builtin("jupyter");
        for kind in &jupyter.kinds {
            let rendered = render(&kind.body, "analysis", "");
            let notebook: serde_json::Value = serde_json::from_str(&rendered.text).unwrap();
            assert_eq!(notebook["nbformat"], 4);
        }
    }

    #[test]
    fn offers_templates_that_suit_the_project() {
        let project_type = |names: &[&str]| {
            detect_project_type(&names.iter().map(|name| name.to_string()).collect())
        };
        assert_eq!(project_type(&["Cargo.toml", "src/"]), Some("cargo"));
        assert_eq!(
            project_type(&["package.json", "vite.config.ts"]),
            Some("vite")
        );
        assert_eq!(project_type(&["build.gradle", "pom.xml"]), Some("gradle"));
        assert_eq!(project_type(&["App.xcodeproj/"]), Some("swift"));
        assert_eq!(project_type(&["Shop.sln"]), Some("dotnet"));
        assert_eq!(project_type(&["README.md"]), None);

        let offered = |project_type: Option<&str>| {
            builtin_file_templates()
                .iter()
                .filter(|template| offered_in_new_menu(template, project_type))
                .map(|template| template.id.clone())
                .collect::<Vec<_>>()
        };
        let cargo = offered(Some("cargo"));
        assert!(cargo.contains(&"rust".to_string()) && cargo.contains(&"markdown".to_string()));
        assert!(!cargo.contains(&"java".to_string()) && !cargo.contains(&"file".to_string()));
        let unknown = offered(None);
        assert!(unknown.contains(&"rust".to_string()) && unknown.contains(&"java".to_string()));
        assert!(!unknown.contains(&"tomcat-context".to_string()));
        assert!(offered(Some("maven")).contains(&"tomcat-context".to_string()));
    }
}
