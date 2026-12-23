use crate::*;

/// What the original package returns for a list of inputs, in the syntax of
/// [`Expansion::to_snippet`]. `None` stands for an error.
type Fixture = (Vec<ExpansionFixture>, Vec<ExtractionFixture>);

/// Syntax, abbreviation and result.
type ExpansionFixture = (String, String, Option<String>);

/// Line, column in bytes, whether it is a stylesheet, look-ahead, and the range found.
type ExtractionFixture = (String, usize, bool, bool, Option<(usize, usize)>);

/// Abbreviations that are deliberately expanded differently, and text only found in the result of
/// this crate. The original writes `)` in an unquoted attribute value as `}`, leaves out the brace
/// that closes a tab stop in a name, and repeats classes on snippets with several elements.
const DIFFERENCES: &[(&str, &str)] = &[
    ("a[onclick=f()]", "f()"),
    ("a[b=(c)d]*2", "(c)d"),
    ("a[x${1}=y]", "x\\${1}="),
    ("!.a.b", "=\"a b\">"),
];

fn fixture() -> Fixture {
    serde_json::from_str(include_str!("../fixtures/original.json")).unwrap()
}

/// The generator that produced the `lorem` text of the fixture.
fn random() -> impl FnMut() -> f64 {
    const MODULUS: u64 = 2_147_483_647;
    let mut state = 1;
    move || {
        state = state * 16_807 % MODULUS;
        state as f64 / MODULUS as f64
    }
}

fn syntax(name: &str) -> Syntax {
    match name {
        "html" => Syntax::Html,
        "jsx" => Syntax::Jsx,
        "css" => Syntax::Css,
        "scss" => Syntax::Scss,
        "less" => Syntax::Less,
        "sass" => Syntax::Sass,
        _ => panic!("unknown syntax {name}"),
    }
}

fn snippet(abbreviation: &str, syntax: Syntax) -> Result<String, Error> {
    expand(abbreviation, syntax, &mut random()).map(|expansion| expansion.to_snippet())
}

fn snippet_at(line: &str, syntax: Syntax) -> Option<String> {
    expand_at(line, line.len(), syntax, &mut random()).map(|found| found.expansion.to_snippet())
}

#[test]
fn test_expansions_match_original() {
    let (expansions, _) = fixture();
    assert!(expansions.len() > 2000);
    let mut mismatches = Vec::new();
    let mut differences = 0;
    for (syntax_name, abbreviation, expected) in &expansions {
        let actual = snippet(abbreviation, syntax(syntax_name)).ok();
        let difference = DIFFERENCES.iter().find(|(name, _)| name == abbreviation);
        if let Some((_, text)) = difference {
            assert_ne!(&actual, expected, "{abbreviation} is no longer different");
            assert!(actual.is_some_and(|actual| actual.contains(text)));
            differences += 1;
        } else if &actual != expected {
            mismatches.push(format!(
                "{syntax_name} {abbreviation:?}\n  expected {expected:?}\n  actual   {actual:?}"
            ));
        }
    }
    assert!(
        mismatches.is_empty(),
        "{} mismatches\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
    // Each once as HTML and once as JSX.
    assert_eq!(differences, DIFFERENCES.len() * 2);
}

#[test]
fn test_extractions_match_original() {
    for (line, column, is_stylesheet, look_ahead, expected) in fixture().1 {
        let syntax = if is_stylesheet {
            Syntax::Css
        } else {
            Syntax::Html
        };
        let actual = extract(&line, column, syntax, look_ahead);
        if let Some(found) = &actual {
            assert_eq!(found.abbreviation, &line[found.range.clone()]);
        }
        assert_eq!(
            actual.map(|found| (found.range.start, found.range.end)),
            expected,
            "{line:?} at {column}, look-ahead {look_ahead}"
        );
    }
}

#[test]
fn test_expand_at() {
    let line = "  ul>li.item*2";
    let found = expand_at(line, line.len(), Syntax::Html, &mut random()).unwrap();
    assert_eq!(found.range, 2..line.len());
    assert_eq!(
        found.expansion.to_snippet(),
        "<ul>\n\t<li class=\"item\">${1}</li>\n\t<li class=\"item\">${2}</li>\n</ul>"
    );
    assert_eq!(
        snippet_at("a", Syntax::Html).as_deref(),
        Some("<a href=\"${1}\">${2}</a>")
    );
    assert_eq!(
        snippet_at("p{x#{y}}", Syntax::Html).as_deref(),
        Some("<p>x#{y}</p>")
    );
    assert_eq!(
        snippet_at("  m10", Syntax::Css).as_deref(),
        Some("margin: 10px;")
    );
    assert_eq!(snippet_at("  123", Syntax::Css), None);
    assert_eq!(snippet_at("</div", Syntax::Html), None);
    assert_eq!(snippet_at("", Syntax::Html), None);
    assert_eq!(snippet_at("#fff", Syntax::Css), None);
    assert_eq!(
        snippet_at(".card", Syntax::Jsx).as_deref(),
        Some("<div className=\"card\">${1}</div>")
    );
    assert_eq!(
        snippet_at("img", Syntax::Jsx).as_deref(),
        Some("<img src=\"${1}\" alt=\"${2}\" />")
    );
}

#[test]
fn test_fields_and_snippet_escaping() {
    let expansion = expand(
        "p[a=${1:x}]{1\\$ \\\\ \\} ${1:é$}}",
        Syntax::Html,
        &mut random(),
    );
    let expansion = expansion.unwrap();
    assert_eq!(expansion.text, "<p a=\"x\">1$ \\ } é$</p>");
    assert_eq!(
        expansion.fields,
        [
            Field {
                index: 2,
                range: 6..7
            },
            Field {
                index: 4,
                range: 16..19
            }
        ]
    );
    assert_eq!(
        expansion.to_snippet(),
        "<p a=\"${2:x}\">1\\$ \\\\ } ${4:é\\$}</p>"
    );
}

#[test]
fn test_names_of_builtin_properties_are_ordinary() {
    // The original looks these up in plain objects and finds inherited members.
    assert_eq!(
        snippet(
            "valueOf>constructor[constructor=a constructor=b]",
            Syntax::Html
        )
        .unwrap(),
        "<valueOf>\n\t<constructor constructor=\"b\">${1}</constructor>\n</valueOf>"
    );
}

#[test]
fn test_limits() {
    for abbreviation in [
        "li*999999999".to_string(),
        "li*99999999999999999999999".to_string(),
        "li*10001".to_string(),
        "(li*1000)*1000".to_string(),
        "((()*9999)*9999)*9999".to_string(),
        "ul*100>li*100>a*100".to_string(),
        "!*10000".to_string(),
        format!("p{{{}}}*10000", "x".repeat(1000)),
        format!("p[a={}]*10000", "x".repeat(1000)),
        format!("a[{}]*10000", "b ".repeat(1000)),
        "lorem999999999".to_string(),
        "p*9999>lorem9999".to_string(),
        "p{${99999999999999999999}}".to_string(),
        "p{${10001}}".to_string(),
        format!("p{}*10000", "$".repeat(3000)),
        "a>".repeat(1500),
        "(".repeat(4000),
        "a".repeat(MAX_ABBREVIATION_LENGTH + 1),
    ] {
        assert_eq!(
            snippet(&abbreviation, Syntax::Html),
            Err(Error::TooLarge),
            "{abbreviation:.40}"
        );
    }
    for abbreviation in [
        "a(".repeat(2000),
        "m10+".repeat(2000),
        format!("m{}", "9".repeat(100)),
    ] {
        assert_eq!(
            snippet(&abbreviation, Syntax::Css),
            Err(Error::TooLarge),
            "{abbreviation:.40}"
        );
    }
    assert!(snippet("@ff+".repeat(1000).as_str(), Syntax::Css).is_ok());
    assert_eq!(
        expand("li*10000", Syntax::Html, &mut random())
            .unwrap()
            .fields
            .len(),
        10_000
    );
}

#[test]
fn test_deep_nesting_fits_a_small_stack() {
    let deepest = |step: &str| step.repeat(MAX_NESTING) + "b";
    let inputs = [
        (deepest("a>"), Syntax::Html),
        (deepest("!>"), Syntax::Html),
        (deepest("("), Syntax::Html),
        (deepest("(a>").replace("(a>(a>", "(a>"), Syntax::Html),
        (deepest("a("), Syntax::Css),
    ];
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(move || {
            for (abbreviation, syntax) in &inputs {
                assert!(snippet(abbreviation, *syntax).is_ok(), "{abbreviation:.20}");
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn test_lorem_with_a_constant_random_source() {
    for value in [0.0, 0.5, 1.0, -1.0, f64::NAN, f64::INFINITY] {
        let expansion = expand("lorem100", Syntax::Html, &mut || value).unwrap();
        assert_eq!(expansion.text.split(' ').count(), 100);
    }
}

#[test]
fn test_extract_limits_and_character_boundaries() {
    let long = "a".repeat(MAX_ABBREVIATION_LENGTH + 1);
    assert_eq!(extract(&long, long.len(), Syntax::Html, true), None);
    let line = format!("{} b", "a".repeat(1_000_000));
    assert_eq!(
        extract(&line, line.len(), Syntax::Html, true)
            .unwrap()
            .abbreviation,
        "b"
    );
    let tags = "a>".repeat(1_000_000);
    assert_eq!(extract(&tags, tags.len(), Syntax::Html, true), None);

    // Inside `é` and past the end.
    assert_eq!(extract("aé", 2, Syntax::Html, true).unwrap().range, 0..1);
    assert_eq!(extract("é a", 99, Syntax::Html, true).unwrap().range, 3..4);
    assert_eq!(
        snippet_at("日本 p{é}", Syntax::Html).as_deref(),
        Some("<p>é</p>")
    );
}

#[test]
fn test_syntax_at() {
    use EmmetLanguage::*;
    let html = Some(Syntax::Html);
    for (language, before, expected) in [
        (Html, "<body>\n  ul>li", html),
        (Html, "<div cla", None),
        (Html, "<!-- div", None),
        (Html, "<!-- div -->\np", html),
        (Html, "<script>\n  foo", None),
        (Html, "<script></script>\ndiv", html),
        (Django, "{% block content %}\n  ul>li", html),
        (Django, "{% if user", None),
        (Django, "{{ value|date", None),
        (Django, "{# note", None),
        (Jinja, "{% block content %}\n  ul>li", html),
        (Jinja, "{{ value|upper", None),
        (Django, "<a href=\"{% url \"home\" %}\">x</a>\nnav", html),
        (Html, "{{ value", html),
        (Html, "<a onclick=\"() => foo", None),
        (Html, "<a title=\"a>b\" cla", None),
        (Html, "<p>it's a <b>don't</b> ul>li", html),
        (Vue, "<p>{{ a }} b", html),
        (Vue, "<p>{{ value", None),
        (Vue, "<a @click=\"() => foo", None),
        (
            Svelte,
            "<script>let a = '{';</script>\n{#if a}\n  ul>li",
            html,
        ),
        (Svelte, "<p>{value", None),
        (Svelte, "{#each items.map(x => x", None),
        (Erb, "<% items.each do |item| %>\n  <li>\n    p", html),
        (Erb, "<%# don't %>\nul>li", html),
        (Erb, "<% if a > b", None),
        (Erb, "<%= value", None),
        (Erb, "<a href=\"<%= url %>\" cla", None),
        (Erb, "<a href=\"<%= url %>\">p", html),
        (Erb, "<style>.a { <%= b %> m10", Some(Syntax::Css)),
        (Css, ".a {\n  m10", Some(Syntax::Css)),
        (Css, "m10", None),
        (Css, ".a { /* m10", None),
        (Css, ".a { content: '}'; m10", Some(Syntax::Css)),
        (Css, ".a { it's } m10", None),
        (Css, "@media x { .a { } m10", Some(Syntax::Css)),
        (Less, ".a { m10", Some(Syntax::Less)),
        (Html, "<style lang=\"scss\">\n.a { p5", Some(Syntax::Scss)),
        (Vue, "<style scoped lang=less>\n.a { p5", Some(Syntax::Less)),
        (Svelte, "<STYLE>.a { p5", Some(Syntax::Css)),
        (Html, "<style>\n.a", None),
        (Html, "<style>.a{}</style>\nдив p", html),
    ] {
        assert_eq!(syntax_at(language, before), expected, "{before:?}");
    }
    let long = format!("{}{}", "é".repeat(200_001), "ul>li");
    assert_eq!(syntax_at(Html, &long), html);
}

fn apply(text: &str, mut edits: Vec<TextEdit>) -> String {
    let mut text = text.to_string();
    edits.sort_by_key(|edit| std::cmp::Reverse(edit.range.start));
    for edit in edits {
        text.replace_range(edit.range, &edit.new_text);
    }
    text
}

const DOCUMENT: &str = "<div class=\"a\" id=\"x\">\n  <p>hi</p>\n</div>";

#[test]
fn test_enclosing_tag() {
    let name_at = |text: &str, position| enclosing_tag(text, position).map(|tag| tag.name);
    let find = |text| DOCUMENT.find(text).unwrap();
    assert_eq!(name_at(DOCUMENT, find("hi")).as_deref(), Some("p"));
    assert_eq!(name_at(DOCUMENT, find("  <p>")).as_deref(), Some("div"));
    assert_eq!(name_at("<ul><li>a<li>b</ul>", 10).as_deref(), Some("li"));
    assert_eq!(name_at("<br><span>x</span>", 2).as_deref(), Some("br"));
    assert_eq!(name_at("<p>é</p><b>x</b>", 5).as_deref(), Some("p"));
    assert_eq!(name_at("text <p>x</p>", 1), None);
    assert_eq!(name_at("<!-- <a> --><b>x</b>", 6), None);
    assert_eq!(
        name_at("<div><script>'<p>'</script></div>", 16).as_deref(),
        Some("script")
    );
    assert_eq!(name_at("<p title=\"a>b\">x</P>", 16).as_deref(), Some("p"));

    let tag = enclosing_tag("<img src='a' alt=b hidden/>", 3).unwrap();
    assert!(tag.self_closing);
    assert_eq!(tag.closing_name, None);
    assert_eq!(tag.attributes, parse_attributes("src=a alt=\"b\" hidden"));
}

#[test]
fn test_enclosing_tag_is_fast_on_incomplete_tags() {
    for part in [
        "<a ",
        "<a '",
        "<a \"'",
        "<!--",
        "<title>",
        "<a>",
        "</b>",
        "<a><b></a>",
        "<a b=\"<a",
    ] {
        let text = part.repeat(200_000);
        enclosing_tag(&text, text.len() / 2);
    }
}

#[test]
fn test_parse_attributes() {
    let attribute = |name: &str, value: Option<&str>| Attribute {
        name: name.to_string(),
        value: value.map(str::to_string),
    };
    assert_eq!(
        parse_attributes(" a=\"1 2\" b = 'é' c=d/e f :g.h=\"\" i= / \"j\""),
        [
            attribute("a", Some("1 2")),
            attribute("b", Some("é")),
            attribute("c", Some("d/e")),
            attribute("f", None),
            attribute(":g.h", Some("")),
            attribute("i", Some("/")),
            attribute("j", None),
        ]
    );
    assert_eq!(
        parse_attributes("a=\"b"),
        [attribute("a", None), attribute("b", None)]
    );
}

#[test]
fn test_update_tag() {
    let tag = enclosing_tag(DOCUMENT, 3).unwrap();
    let update =
        |abbreviation| update_tag_edits(&tag, abbreviation).map(|edits| apply(DOCUMENT, edits));
    assert_eq!(
        update("section.b#y[data-k=v]").unwrap(),
        "<section class=\"a b\" id=\"y\" data-k=\"v\">\n  <p>hi</p>\n</section>"
    );
    assert_eq!(
        update(".c").unwrap(),
        "<div class=\"a c\" id=\"x\">\n  <p>hi</p>\n</div>"
    );
    assert_eq!(
        update("[title=\"it's\" lang=ä>b]").unwrap(),
        "<div class=\"a\" id=\"x\" title=\"it's\" lang=\"ä>b\">\n  <p>hi</p>\n</div>"
    );
    assert_eq!(
        update("[title='say \"hi\"']").unwrap(),
        "<div class=\"a\" id=\"x\" title=\"say &quot;hi&quot;\">\n  <p>hi</p>\n</div>"
    );
    for abbreviation in ["ul>li", "", "a+b", "a*2", "p{x}", "lorem", "]"] {
        assert_eq!(update(abbreviation), Err(Error::Invalid), "{abbreviation}");
    }

    let text = "<br/>";
    let edits = update_tag_edits(&enclosing_tag(text, 1).unwrap(), ".x").unwrap();
    assert_eq!(apply(text, edits), "<br class=\"x\" />");

    let update = |text: &str, abbreviation| {
        let edits = update_tag_edits(&enclosing_tag(text, 1).unwrap(), abbreviation).unwrap();
        apply(text, edits)
    };
    assert_eq!(update("<a title='\"'>", ".x"), "<a title='\"' class=\"x\">");
    assert_eq!(
        update("<a class='\"'>", "[class=\"it's\"]"),
        "<a class=\"&quot; it's\">"
    );
    // The attributes that `a` and `img` come with do not clear those of the tag.
    assert_eq!(
        update("<b href=\"/\">x</b>", "a.y"),
        "<a href=\"/\" class=\"y\">x</a>"
    );
    assert_eq!(
        update("<img src=\"a.png\">", "img[src=b.png]"),
        "<img src=\"b.png\" alt=\"\">"
    );
    assert_eq!(update("<a href=\"/\">", "a[href='']"), "<a href=\"\">");
}
