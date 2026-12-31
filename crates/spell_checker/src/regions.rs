//! Comments, string literals and declared names of a syntax tree.

use std::ops::Range;
use std::sync::LazyLock;

use regex_lite::Regex;
use tree_sitter::{Node, TreeCursor};

use crate::{Region, RegionKind};

enum LiteralKind {
    Comment,
    String,
}

/// Empty when the node is not at character boundaries of `text`: while a parse is running, the
/// tree can be of an older version of it.
fn source(text: &str, range: Range<usize>) -> &str {
    text.get(range).unwrap_or_default()
}

fn literal_kind(node: &Node<'_>) -> Option<LiteralKind> {
    if !node.is_named() {
        return None;
    }
    let kind = node.kind();
    if is_comment(kind) {
        Some(LiteralKind::Comment)
    } else if kind.contains("string")
        || matches!(kind, "char_literal" | "character_literal" | "rune_literal")
    {
        Some(LiteralKind::String)
    } else {
        None
    }
}

fn is_comment(kind: &str) -> bool {
    kind.contains("comment") || kind == "Comment"
}

/// Whether `node` is a string literal whose backslashes are not escapes.
fn is_raw_string(node: &Node<'_>, text: &str) -> bool {
    let kind = node.kind();
    // Rust/C++/C# grammars name the node directly.
    if kind == "raw_string_literal"
        || kind == "verbatim_string_literal"
        || kind.contains("raw_string")
    {
        return true;
    }
    // Go backtick strings and Python `r`/`fr`/`rb` prefixes: the grammar uses
    // the generic `string` node, so inspect the literal's own prefix.
    if kind == "string" || kind == "string_literal" {
        let literal = source(text, node.byte_range());
        if literal.starts_with('`') {
            return true;
        }
        let quote = literal.find(['"', '\'']);
        let prefix = quote.map_or("", |i| &literal[..i]);
        return !prefix.is_empty()
            && prefix.chars().any(|c| c == 'r' || c == 'R')
            && prefix
                .chars()
                .all(|c| matches!(c, 'r' | 'R' | 'b' | 'B' | 'f' | 'F' | 'u' | 'U'));
    }
    false
}

fn is_name_leaf(node: &Node<'_>) -> bool {
    let kind = node.kind();
    node.is_named() && node.child_count() == 0 && (kind.contains("identifier") || kind == "name")
}

/// Node kinds whose `name` field is a use, not a declaration.
const USE_PARENTS: &[&str] = &[
    "invocation",
    "call",
    "access",
    "scoped",
    "reference",
    "expression",
    "selector",
    "qualified",
    "use_",
    "import",
];

/// Whether the identifier leaf under `cursor` is the name a declaration
/// introduces (`fn name`, `let pattern`, `int *declarator`, parameters,
/// `name = …` assignments) rather than a use of one.
fn declares(cursor: &TreeCursor<'_>, node: &Node<'_>) -> bool {
    let parent = node.parent().map(|p| p.kind()).unwrap_or_default();
    match cursor.field_name() {
        // Uses name their target with a `name` field too: Java `s.substring()`,
        // C# `a.Name`, Rust `use a::b::name`.
        Some("name") => !USE_PARENTS.iter().any(|p| parent.contains(p)),
        Some("pattern" | "declarator") => true,
        Some("left") => parent.contains("assignment") || parent.contains("declarator"),
        // A parameter's name, not its type (`String text`).
        Some("type") => false,
        _ => parent.contains("parameter") && !node.kind().contains("type"),
    }
}

/// Module specifiers, schema keys, tags and compiler options aren't human-facing text.
fn code_literal(grammar: &str, node: Node<'_>, field: Option<&str>, text: &str) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    let source = |n: Node<'_>| source(text, n.byte_range());
    match grammar {
        "javascript" | "typescript" | "tsx" | "json" | "jsonc" if field == Some("key") => {
            !source(node).contains(char::is_whitespace)
        }
        "javascript" | "typescript" | "tsx" => match parent.kind() {
            "import_statement" | "export_statement" | "import_require_clause" => {
                field == Some("source")
            }
            "module" | "internal_module" => field == Some("name"),
            "arguments" if parent.named_child(0) == Some(node) => parent
                .parent()
                .and_then(|call| call.child_by_field_name("function"))
                .is_some_and(|f| matches!(source(f), "import" | "require" | "require.resolve")),
            _ => false,
        },
        "go" => matches!(
            (parent.kind(), field),
            ("import_spec", Some("path")) | ("field_declaration", Some("tag"))
        ),
        "c" | "cpp" | "objc" => parent.kind() == "preproc_include",
        "java" => {
            let mut p = parent;
            while matches!(
                p.kind(),
                "element_value_array_initializer"
                    | "element_value_pair"
                    | "annotation_argument_list"
            ) {
                let Some(next) = p.parent() else { return false };
                p = next;
            }
            p.kind() == "annotation"
                && p.child_by_field_name("name").is_some_and(|n| {
                    matches!(source(n), "SuppressWarnings" | "java.lang.SuppressWarnings")
                })
        }
        _ => false,
    }
}

/// Keep original byte offsets on both sides of every non-prose range.
fn without(mut region: Region, holes: impl Iterator<Item = Range<usize>>, out: &mut Vec<Region>) {
    for hole in holes {
        if region.start < hole.start {
            out.push(Region {
                end: hole.start,
                ..region
            });
        }
        region.start = hole.end;
    }
    if region.start < region.end {
        out.push(region);
    }
}

fn string_parts(grammar: &str, node: Node<'_>, text: &str, region: Region, out: &mut Vec<Region>) {
    // Rust's grammar leaves the format string intact. Restrict placeholders to formatting macros.
    if grammar == "rust"
        && let Some(args) = node.parent().filter(|p| p.kind() == "token_tree")
        && let Some(name) = args.parent().and_then(|p| p.child_by_field_name("macro"))
        && matches!(
            source(text, name.byte_range()).rsplit("::").next(),
            Some(
                "format"
                    | "format_args"
                    | "print"
                    | "println"
                    | "eprint"
                    | "eprintln"
                    | "write"
                    | "writeln"
                    | "panic"
            )
        )
    {
        static FORMAT: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"\{\{|\{\w+(?::[^{}\n]*)?\}").expect("the pattern is valid")
        });
        let holes = FORMAT
            .find_iter(source(text, node.byte_range()))
            .map(|m| region.start + m.start()..region.start + m.end());
        without(region, holes, out);
        return;
    }
    let mut cursor = node.walk();
    let holes = node
        .named_children(&mut cursor)
        .filter(|c| {
            matches!(
                c.kind(),
                "template_substitution"
                    | "interpolation"
                    | "string_interpolation"
                    | "escape_sequence"
            )
        })
        .map(|c| c.byte_range());
    without(region, holes, out);
}

/// Code examples and documentation targets are independent of whether the file imports them.
fn documentation(region: Region, text: &str, out: &mut Vec<Region>) {
    let body = source(text, region.start..region.end);
    if !body.contains(['@', '<', '`', ']', ':', '~']) && !body.contains("www.") {
        out.push(region);
        return;
    }
    static MARKUP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?s:```.*?```|~~~.*?~~~)|",
            r"(?s:<code>.*?</code>|<pre>.*?</pre>)|</?[a-zA-Z][^<>\n]*>|",
            r"\{@(?:link|linkplain|code|value)\s+[^}]*\}|",
            r"@(?:param|throws|exception|see)\s+(?:\{[^}]*\}\s*)?\S+|",
            r"(?::[\w:]+:)?`+[^`\n]+`+|\]\([^)\n]+\)|",
            r"\w+://\S+|www\.\S+|[\w.+-]+@[\w.-]+\.\w+"
        ))
        .expect("the pattern is valid")
    });
    let holes = MARKUP
        .find_iter(body)
        .map(|m| region.start + m.start()..region.start + m.end());
    without(region, holes, out);
}

fn doc_comment_prefix(text: &str) -> Option<&'static str> {
    ["///", "//!"]
        .into_iter()
        .find(|prefix| text.starts_with(prefix))
}

/// `start` moved up to the first line of the run of doc comments it is in: what
/// is a fenced example depends on the lines above.
fn start_of_doc_comments(text: &str, start: usize) -> usize {
    let mut line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let Some(prefix) = doc_comment_prefix(text[line_start..].trim_start()) else {
        return start;
    };
    while line_start > 0 {
        let previous = text[..line_start - 1].rfind('\n').map_or(0, |i| i + 1);
        if !text[previous..].trim_start().starts_with(prefix) {
            break;
        }
        line_start = previous;
    }
    line_start
}

/// Comments, string literals and declared names that overlap `range`, whole, in document
/// order. `grammar` is the name of the tree-sitter grammar that parsed `root` from `text`.
pub fn syntax_regions(
    grammar: &str,
    root: Node<'_>,
    text: &str,
    range: Range<usize>,
) -> Vec<Region> {
    let mut out = Vec::new();
    let start = text.floor_char_boundary(range.start);
    let range = start_of_doc_comments(text, start)..range.end;
    let mut cursor = root.walk();
    loop {
        let node = cursor.node();
        let overlaps = node.start_byte() < range.end && node.end_byte() > range.start;
        let literal = if overlaps { literal_kind(&node) } else { None };
        let region = |kind| Region {
            start: node.start_byte(),
            end: node.end_byte(),
            kind,
        };
        match literal {
            Some(LiteralKind::Comment) => {
                // A fenced example can span several adjacent doc comments.
                let mut r = region(RegionKind::Comment);
                if let Some(prefix) = doc_comment_prefix(source(text, r.start..r.end)) {
                    while let Some(next) = cursor.node().next_sibling()
                        && is_comment(next.kind())
                        && source(text, next.byte_range()).starts_with(prefix)
                        && source(text, r.end..next.start_byte()).trim().is_empty()
                        && cursor.goto_next_sibling()
                    {
                        r.end = next.end_byte();
                    }
                }
                documentation(r, text, &mut out);
            }
            Some(LiteralKind::String) => {
                let r = region(if is_raw_string(&node, text) {
                    RegionKind::RawString
                } else {
                    RegionKind::String
                });
                if grammar == "python"
                    && node
                        .parent()
                        .is_some_and(|p| p.kind() == "expression_statement")
                    && source(text, node.byte_range()).contains('`')
                {
                    documentation(r, text, &mut out);
                } else if !code_literal(grammar, node, cursor.field_name(), text) {
                    string_parts(grammar, node, text, r, &mut out);
                }
            }
            None if overlaps && is_name_leaf(&node) && declares(&cursor, &node) => {
                out.push(region(RegionKind::Name));
            }
            None => {}
        }
        if literal.is_none() && overlaps && cursor.goto_first_child_for_byte(range.start).is_some()
        {
            continue;
        }
        while cursor.node().end_byte() >= range.end || !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return out;
            }
        }
    }
}

/// Whether the code of the file has an identifier `name`: a comment that mentions it refers to
/// code. The text is searched only for words that would be reported otherwise.
pub fn names_identifier(root: Node<'_>, text: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    text.match_indices(name).any(|(start, _)| {
        let end = start + name.len();
        let Some(node) = root.named_descendant_for_byte_range(start, end) else {
            return false;
        };
        node.byte_range() == (start..end)
            && is_name_leaf(&node)
            && std::iter::successors(node.parent(), Node::parent)
                .all(|ancestor| literal_kind(&ancestor).is_none())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tree_sitter::{Language, Parser, Tree};

    fn language(grammar: &str) -> Language {
        match grammar {
            "rust" => tree_sitter_rust::LANGUAGE.into(),
            "python" => tree_sitter_python::LANGUAGE.into(),
            "go" => tree_sitter_go::LANGUAGE.into(),
            "typescript" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            "tsx" => tree_sitter_typescript::LANGUAGE_TSX.into(),
            other => panic!("no grammar {other}"),
        }
    }

    fn parse(grammar: &str, text: &str) -> Tree {
        let mut parser = Parser::new();
        parser.set_language(&language(grammar)).unwrap();
        parser.parse(text, None).unwrap()
    }

    fn regions(grammar: &str, text: &str) -> Vec<Region> {
        syntax_regions(
            grammar,
            parse(grammar, text).root_node(),
            text,
            0..text.len(),
        )
    }

    fn names<'a>(grammar: &str, text: &'a str) -> Vec<&'a str> {
        regions(grammar, text)
            .iter()
            .filter(|r| r.kind == RegionKind::Name)
            .map(|r| &text[r.start..r.end])
            .collect()
    }

    fn is_string(region: &Region) -> bool {
        matches!(region.kind, RegionKind::String | RegionKind::RawString)
    }

    #[test]
    fn regions_cover_declared_names_only() {
        let src = "// note\nfn parse_input(raw_text: &str) -> Value { let mut counter = helper(raw_text); \"hi\" }\n";
        let found: Vec<_> = regions("rust", src)
            .iter()
            .map(|r| (&src[r.start..r.end], r.kind))
            .collect();
        assert_eq!(
            found,
            vec![
                ("// note", RegionKind::Comment),
                ("parse_input", RegionKind::Name),
                ("raw_text", RegionKind::Name),
                ("counter", RegionKind::Name),
                ("\"hi\"", RegionKind::String),
            ]
        );
        let python = "def load_config(path, retries=3):\n    \"\"\"Doc.\"\"\"\n    total = 0\n";
        assert_eq!(
            names("python", python),
            ["load_config", "path", "retries", "total"]
        );
        // Names in paths and calls are uses.
        let paths = "use crate::ui::keymap;\nfn run() { let n = std::ffi::OsStr::new(\"x\"); a::b::millis(); }\n";
        assert_eq!(names("rust", paths), ["run", "n"]);
        assert_eq!(
            names(
                "go",
                "package p\nfunc GenerateNanaSCCredentials(userId string) {}\n"
            ),
            ["GenerateNanaSCCredentials", "userId"]
        );
    }

    #[test]
    fn a_range_yields_only_what_overlaps_it() {
        let src =
            "fn first() { let one = 1; }\nfn second() { let two = \"text\"; }\nfn third() {}\n";
        let tree = parse("rust", src);
        let start = src.find("fn second").unwrap();
        let end = src.find("fn third").unwrap();
        let found: Vec<_> = syntax_regions("rust", tree.root_node(), src, start..end)
            .iter()
            .map(|r| &src[r.start..r.end])
            .collect();
        assert_eq!(found, ["second", "two", "\"text\""]);

        // The fence is opened above the range.
        let src = "/// ```rust\n/// xyzzy();\n/// plugh();\n/// ```\n/// mesage\nfn run() {}";
        let tree = parse("rust", src);
        let start = src.find("/// plugh").unwrap();
        let prose: String = syntax_regions("rust", tree.root_node(), src, start..src.len())
            .iter()
            .map(|r| &src[r.start..r.end])
            .collect();
        assert!(
            prose.contains("mesage") && !prose.contains("plugh"),
            "{prose}"
        );
    }

    #[test]
    fn keeps_prose_around_code_in_literals() {
        for (grammar, src) in [
            (
                "typescript",
                r#"import a from 'pkgname'; export * from 'pkgname'; const key = require("pkgname"); const b = import('pkgname'); const t = `mesage ${xyzzy.foo()} wrng`;"#,
            ),
            ("tsx", r#"const b = {"pkgname": "mesage wrng"};"#),
            ("python", r#"t = f"mesage {xyzzy.foo():>10} wrng""#),
            (
                "go",
                "package p\nimport \"pkgname\"\ntype T struct { Key string `json:\"xyzzy\"` }\nvar t = \"mesage wrng\"",
            ),
            ("rust", r#"fn run() { println!("mesage {xyzzy:?} wrng"); }"#),
        ] {
            let strings: String = regions(grammar, src)
                .iter()
                .filter(|r| is_string(r))
                .map(|r| &src[r.start..r.end])
                .collect();
            assert!(
                strings.contains("mesage") && strings.contains("wrng"),
                "{grammar}: {strings}"
            );
            assert!(
                !strings.contains("pkgname") && !strings.contains("xyzzy"),
                "{grammar}: {strings}"
            );
        }
    }

    #[test]
    fn finds_exact_code_references_of_comments() {
        let src = "// frobnitz, getWidget and missingSymbol; frobnitzes.\nfn getWidget() { frobnitz(\"quoted\"); }\n";
        let tree = parse("rust", src);
        for (name, expected) in [
            ("frobnitz", true),
            ("getWidget", true),
            ("missingSymbol", false),
            ("frobnitzes", false),
            ("quoted", false),
            ("Widget", false),
        ] {
            assert_eq!(
                names_identifier(tree.root_node(), src, name),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn keeps_descriptions_outside_documentation_markup() {
        for (grammar, src) in [
            (
                "typescript",
                "/** @param {xyzzy} xyzzy mesage [text](xyzzy) */",
            ),
            (
                "typescript",
                "/** {@link xyzzy} <code>xyzzy()</code> @param xyzzy mesage */ class A {}",
            ),
            (
                "python",
                "def run():\n    \"\"\"See :py:func:`xyzzy` mesage\"\"\"\n",
            ),
            (
                "rust",
                "// `xyzzy` and https://xyzzy.org and a@xyzzy.org mesage",
            ),
            (
                "rust",
                "/// ```rust\n/// xyzzy();\n/// ```\n/// mesage\nfn run() {}",
            ),
        ] {
            let prose: String = regions(grammar, src)
                .iter()
                .map(|r| &src[r.start..r.end])
                .collect();
            assert!(
                prose.contains("mesage") && !prose.contains("xyzzy"),
                "{grammar}: {prose}"
            );
        }
    }

    #[test]
    fn marks_raw_strings() {
        let python = r#"a = r"\user" + R'\mesage' + fr"\wrd" + rb"\foo" + "user""#;
        let raw: Vec<_> = regions("python", python)
            .iter()
            .filter(|r| r.kind == RegionKind::RawString)
            .map(|r| &python[r.start..r.end])
            .collect();
        assert_eq!(
            raw,
            [r#"r"\user""#, r"R'\mesage'", r#"fr"\wrd""#, r#"rb"\foo""#]
        );
        let raw = |grammar: &str, src: &str| {
            regions(grammar, src)
                .iter()
                .any(|r| r.kind == RegionKind::RawString)
        };
        assert!(raw("rust", r#"fn f() { let s = r"\mesage"; }"#));
        assert!(!raw("rust", r#"fn f() { let s = "mesage"; }"#));
    }
}
