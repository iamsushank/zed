//! The templates that ship with the editor.

use crate::model::{LiveTemplate, TemplateScope, TemplateVariable};

struct TemplateGroup {
    name: &'static str,
    key: &'static str,
    contexts: &'static [&'static str],
    templates: &'static [Definition],
}

struct Definition {
    /// Completes the template's id. Differs from the abbreviation where that is not unique or not
    /// descriptive.
    id: &'static str,
    abbreviation: &'static str,
    description: &'static str,
    body: &'static str,
    variables: &'static [Variable],
    scope: TemplateScope,
}

pub(crate) struct Variable {
    name: &'static str,
    expression: &'static str,
    default_value: &'static str,
    skip_if_defined: bool,
}

const fn template(
    abbreviation: &'static str,
    description: &'static str,
    body: &'static str,
    variables: &'static [Variable],
) -> Definition {
    Definition {
        id: abbreviation,
        abbreviation,
        description,
        body,
        variables,
        scope: TemplateScope::Code,
    }
}

impl Definition {
    const fn id(mut self, id: &'static str) -> Self {
        self.id = id;
        self
    }

    const fn anywhere(mut self) -> Self {
        self.scope = TemplateScope::Any;
        self
    }
}

pub(crate) const fn variable(name: &'static str) -> Variable {
    Variable {
        name,
        expression: "",
        default_value: "",
        skip_if_defined: false,
    }
}

impl Variable {
    pub(crate) fn to_template_variable(&self) -> TemplateVariable {
        TemplateVariable {
            name: self.name.to_string(),
            expression: self.expression.to_string(),
            default_value: self.default_value.to_string(),
            skip_if_defined: self.skip_if_defined,
            ..TemplateVariable::default()
        }
    }

    pub(crate) const fn expression(mut self, expression: &'static str) -> Self {
        self.expression = expression;
        self
    }

    pub(crate) const fn default(mut self, default_value: &'static str) -> Self {
        self.default_value = default_value;
        self
    }

    const fn skip_if_defined(mut self) -> Self {
        self.skip_if_defined = true;
        self
    }
}

pub fn builtin_templates() -> Vec<LiveTemplate> {
    GROUPS
        .iter()
        .flat_map(|group| {
            group.templates.iter().map(|definition| LiveTemplate {
                id: format!("{}.{}", group.key, definition.id),
                group: group.name.to_string(),
                abbreviation: definition.abbreviation.to_string(),
                description: definition.description.to_string(),
                body: definition.body.to_string(),
                contexts: group
                    .contexts
                    .iter()
                    .map(|context| context.to_string())
                    .collect(),
                variables: definition
                    .variables
                    .iter()
                    .map(Variable::to_template_variable)
                    .collect(),
                scope: definition.scope,
                ..LiveTemplate::default()
            })
        })
        .collect()
}

#[rustfmt::skip]
const GROUPS: &[TemplateGroup] = &[
    TemplateGroup {
        name: "Rust",
        key: "rust",
        contexts: &["rust"],
        templates: &[
            template("fn", "Function", "fn $NAME$($PARAMS$) {\n\t$END$\n}", &[]),
            template("pfn", "Public function", "pub fn $NAME$($PARAMS$) {\n\t$END$\n}", &[]),
            template("afn", "Async function", "async fn $NAME$($PARAMS$) {\n\t$END$\n}", &[]),
            template("fnr", "Function with return type", "fn $NAME$($PARAMS$) -> $RET$ {\n\t$END$\n}", &[]),
            template("main", "main function", "fn main() {\n\t$END$\n}", &[]),
            template("test", "Test function", "#[test]\nfn $NAME$() {\n\t$END$\n}", &[variable("NAME").default("\"it_works\"")]),
            template("tmod", "Test module", "#[cfg(test)]\nmod tests {\n\tuse super::*;\n\n\t#[test]\n\tfn $NAME$() {\n\t\t$END$\n\t}\n}", &[variable("NAME").default("\"it_works\"")]),
            template("impl", "impl block", "impl $TYPE$ {\n\t$END$\n}", &[]),
            template("implt", "Trait implementation", "impl $TRAIT$ for $TYPE$ {\n\t$END$\n}", &[]),
            template("st", "Struct", "struct $NAME$ {\n\t$END$\n}", &[]),
            template("en", "Enum", "enum $NAME$ {\n\t$END$\n}", &[]),
            template("tr", "Trait", "trait $NAME$ {\n\t$END$\n}", &[]),
            template("match", "match expression", "match $EXPR$ {\n\t$PAT$ => $END$,\n}", &[]),
            template("ifl", "if let", "if let $PAT$ = $EXPR$ {\n\t$END$\n}", &[]),
            template("whilel", "while let", "while let $PAT$ = $EXPR$ {\n\t$END$\n}", &[]),
            template("for", "for loop", "for $ITEM$ in $ITER$ {\n\t$END$\n}", &[]),
            template("loop", "loop", "loop {\n\t$END$\n}", &[]),
            template("let", "let binding", "let $NAME$ = $END$;", &[]),
            template("letm", "let mut binding", "let mut $NAME$ = $END$;", &[]),
            template("derive", "#[derive(...)]", "#[derive($TRAITS$)]", &[variable("TRAITS").default("\"Debug, Clone\"")]),
            template("p", "println!", "println!(\"$END$\");", &[]),
            template("pd", "println! with Debug", "println!(\"{:?}\", $END$);", &[]),
            template("ep", "eprintln!", "eprintln!(\"$END$\");", &[]),
            template("mod", "Module", "mod $NAME$ {\n\t$END$\n}", &[]),
        ],
    },
    TemplateGroup {
        name: "JavaScript / TypeScript",
        key: "ts",
        contexts: &["typescript", "typescriptreact", "javascript", "javascriptreact", "vue", "svelte"],
        templates: &[
            template("log", "console.log", "console.log($END$);", &[]),
            template("logv", "console.log a value with its name", "console.log(\"$EXPR$:\", $EXPR$);", &[]),
            template("fori", "Indexed for loop", "for (let $I$ = 0; $I$ < $ARR$.length; $I$++) {\n\t$END$\n}", &[variable("I").default("\"i\"")]),
            template("iter", "for…of loop", "for (const $ITEM$ of $ITER$) {\n\t$END$\n}", &[variable("ITER"), variable("ITEM").expression("suggestVariableName()").default("\"item\"")]),
            template("itin", "for…in loop", "for (const $KEY$ in $OBJ$) {\n\t$END$\n}", &[variable("OBJ"), variable("KEY").default("\"key\"")]),
            template("arrow", "Arrow function", "($PARAMS$) => {\n\t$END$\n}", &[]),
            template("fun", "Function", "function $NAME$($PARAMS$) {\n\t$END$\n}", &[]),
            template("afun", "Async function", "async function $NAME$($PARAMS$) {\n\t$END$\n}", &[]),
            template("imp", "import { … } from", "import { $NAMES$ } from \"$MODULE$\";$END$", &[variable("MODULE"), variable("NAMES")]),
            template("impd", "import default", "import $NAME$ from \"$MODULE$\";$END$", &[variable("MODULE"), variable("NAME")]),
            template("describe", "Test suite", "describe(\"$NAME$\", () => {\n\t$END$\n});", &[]),
            template("it", "Test case", "it(\"$NAME$\", () => {\n\t$END$\n});", &[]),
            template("ita", "Async test case", "it(\"$NAME$\", async () => {\n\t$END$\n});", &[]),
            template("test", "Test case (test)", "test(\"$NAME$\", () => {\n\t$END$\n});", &[]),
            template("cls", "Class", "class $NAME$ {\n\tconstructor($PARAMS$) {\n\t\t$END$\n\t}\n}", &[]),
            template("try", "try / catch", "try {\n\t$END$\n} catch (e) {\n\t\n}", &[]),
            template("if", "if statement", "if ($COND$) {\n\t$END$\n}", &[]),
            template("ife", "if / else", "if ($COND$) {\n\t$END$\n} else {\n\t\n}", &[]),
            template("const", "const declaration", "const $NAME$ = $END$;", &[]),
            template("useState", "React useState hook", "const [$NAME$, set$SETTER$] = useState($INIT$);$END$", &[]),
            template("useEffect", "React useEffect hook", "useEffect(() => {\n\t$END$\n}, [$DEPS$]);", &[]),
        ],
    },
    TemplateGroup {
        name: "JavaScript / TypeScript",
        key: "ts",
        contexts: &["javascriptreact"],
        templates: &[
            template("rfc", "React function component", "export default function $NAME$() {\n\treturn (\n\t\t<div>\n\t\t\t$END$\n\t\t</div>\n\t);\n}", &[variable("NAME").expression("componentName(fileNameWithoutExtension())").default("\"Component\"").skip_if_defined()]).id("rfc.jsx"),
            template("rfce", "React function component with export default", "function $NAME$() {\n\treturn (\n\t\t<div>\n\t\t\t$END$\n\t\t</div>\n\t);\n}\n\nexport default $NAME$;", &[variable("NAME").expression("componentName(fileNameWithoutExtension())").default("\"Component\"").skip_if_defined()]).id("rfce.jsx"),
            template("rafce", "React arrow function component with export default", "const $NAME$ = () => {\n\treturn (\n\t\t<div>\n\t\t\t$END$\n\t\t</div>\n\t);\n};\n\nexport default $NAME$;", &[variable("NAME").expression("componentName(fileNameWithoutExtension())").default("\"Component\"").skip_if_defined()]).id("rafce.jsx"),
            template("rcc", "React class component", "import React from \"react\";\n\nexport default class $NAME$ extends React.Component {\n\trender() {\n\t\treturn (\n\t\t\t<div>\n\t\t\t\t$END$\n\t\t\t</div>\n\t\t);\n\t}\n}", &[variable("NAME").expression("componentName(fileNameWithoutExtension())").default("\"Component\"").skip_if_defined()]).id("rcc.jsx"),
        ],
    },
    TemplateGroup {
        name: "JavaScript / TypeScript",
        key: "ts",
        contexts: &["typescriptreact"],
        templates: &[
            template("rfc", "React function component with Props", "type Props = {};\n\nexport default function $NAME$({}: Props) {\n\treturn (\n\t\t<div>\n\t\t\t$END$\n\t\t</div>\n\t);\n}", &[variable("NAME").expression("componentName(fileNameWithoutExtension())").default("\"Component\"").skip_if_defined()]).id("rfc.tsx"),
            template("rfce", "React function component with Props and export default", "type Props = {};\n\nfunction $NAME$({}: Props) {\n\treturn (\n\t\t<div>\n\t\t\t$END$\n\t\t</div>\n\t);\n}\n\nexport default $NAME$;", &[variable("NAME").expression("componentName(fileNameWithoutExtension())").default("\"Component\"").skip_if_defined()]).id("rfce.tsx"),
            template("rafce", "React arrow function component with Props and export default", "type Props = {};\n\nconst $NAME$ = ({}: Props) => {\n\treturn (\n\t\t<div>\n\t\t\t$END$\n\t\t</div>\n\t);\n};\n\nexport default $NAME$;", &[variable("NAME").expression("componentName(fileNameWithoutExtension())").default("\"Component\"").skip_if_defined()]).id("rafce.tsx"),
            template("rcc", "React class component with Props", "import React from \"react\";\n\ntype Props = {};\n\nexport default class $NAME$ extends React.Component<Props> {\n\trender() {\n\t\treturn (\n\t\t\t<div>\n\t\t\t\t$END$\n\t\t\t</div>\n\t\t);\n\t}\n}", &[variable("NAME").expression("componentName(fileNameWithoutExtension())").default("\"Component\"").skip_if_defined()]).id("rcc.tsx"),
        ],
    },
    TemplateGroup {
        name: "Python",
        key: "py",
        contexts: &["python"],
        templates: &[
            template("main", "main function with __main__ guard", "def main():\n\t$END$\n\n\nif __name__ == \"__main__\":\n\tmain()", &[]),
            template("ifmain", "if __name__ == '__main__'", "if __name__ == \"__main__\":\n\t$END$", &[]),
            template("def", "Function", "def $NAME$($PARAMS$):\n\t$END$", &[]),
            template("adef", "Async function", "async def $NAME$($PARAMS$):\n\t$END$", &[]),
            template("defs", "Method", "def $NAME$(self$PARAMS$):\n\t$END$", &[]),
            template("class", "Class", "class $NAME$:\n\tdef __init__(self$PARAMS$):\n\t\t$END$", &[]),
            template("with", "with statement", "with $EXPR$ as $NAME$:\n\t$END$", &[]),
            template("try", "try / except", "try:\n\t$END$\nexcept $EXC$ as e:\n\traise", &[variable("EXC").default("\"Exception\"")]),
            template("for", "for loop", "for $ITEM$ in $ITER$:\n\t$END$", &[]),
            template("fori", "for i in range", "for $I$ in range($N$):\n\t$END$", &[variable("I").default("\"i\""), variable("N")]),
            template("prop", "Property", "@property\ndef $NAME$(self):\n\treturn self._$NAME$$END$", &[]),
            template("p", "print", "print($END$)", &[]),
            template("test", "pytest test function", "def test_$NAME$():\n\t$END$", &[]),
        ],
    },
    TemplateGroup {
        name: "Go",
        key: "go",
        contexts: &["go"],
        templates: &[
            template("iferr", "if err != nil { return … }", "if err != nil {\n\treturn $RET$err\n}$END$", &[]),
            template("fori", "Indexed for loop", "for $I$ := 0; $I$ < $N$; $I$++ {\n\t$END$\n}", &[variable("I").default("\"i\""), variable("N")]),
            template("forr", "for range loop", "for $K$, $V$ := range $X$ {\n\t$END$\n}", &[variable("X"), variable("K").default("\"_\""), variable("V").default("\"v\"")]),
            template("func", "Function", "func $NAME$($PARAMS$) $RET$ {\n\t$END$\n}", &[]),
            template("meth", "Method", "func ($R$ $TYPE$) $NAME$($PARAMS$) $RET$ {\n\t$END$\n}", &[]),
            template("main", "main function", "func main() {\n\t$END$\n}", &[]),
            template("test", "Test function", "func Test$NAME$(t *testing.T) {\n\t$END$\n}", &[]),
            template("bench", "Benchmark function", "func Benchmark$NAME$(b *testing.B) {\n\tfor i := 0; i < b.N; i++ {\n\t\t$END$\n\t}\n}", &[]),
            template("st", "Struct type", "type $NAME$ struct {\n\t$END$\n}", &[]),
            template("inf", "Interface type", "type $NAME$ interface {\n\t$END$\n}", &[]),
            template("p", "fmt.Println", "fmt.Println($END$)", &[]),
            template("pf", "fmt.Printf", "fmt.Printf(\"$FMT$\\n\", $END$)", &[]),
            template("go", "goroutine", "go func() {\n\t$END$\n}()", &[]),
        ],
    },
    TemplateGroup {
        name: "Zig",
        key: "zig",
        contexts: &["zig"],
        templates: &[
            template("fn", "Function", "fn $NAME$($PARAMS$) $RET$ {\n\t$END$\n}", &[variable("RET").default("\"void\"")]),
            template("pfn", "Public function", "pub fn $NAME$($PARAMS$) $RET$ {\n\t$END$\n}", &[variable("RET").default("\"void\"")]),
            template("main", "main function", "pub fn main() !void {\n\t$END$\n}", &[]),
            template("test", "Test block", "test \"$NAME$\" {\n\t$END$\n}", &[variable("NAME").default("\"it works\"")]),
            template("st", "Struct type", "pub const $NAME$ = struct {\n\t$END$\n};", &[]),
            template("en", "Enum type", "pub const $NAME$ = enum {\n\t$END$\n};", &[]),
            template("un", "Tagged union type", "pub const $NAME$ = union(enum) {\n\t$END$\n};", &[]),
            template("if", "if statement", "if ($COND$) {\n\t$END$\n}", &[]),
            template("ife", "if / else", "if ($COND$) {\n\t$END$\n} else {\n\t\n}", &[]),
            template("iferr", "if result / error", "if ($EXPR$) |$VAL$| {\n\t$END$\n} else |$ERR$| {\n\t\n}", &[variable("VAL").default("\"value\""), variable("ERR").default("\"err\"")]),
            template("while", "while loop", "while ($COND$) {\n\t$END$\n}", &[]),
            template("for", "for loop", "for ($ITER$) |$ITEM$| {\n\t$END$\n}", &[variable("ITER"), variable("ITEM").default("\"item\"")]),
            template("defer", "defer block", "defer {\n\t$END$\n}", &[]),
            template("const", "const declaration", "const $NAME$ = $END$;", &[]),
            template("var", "var declaration", "var $NAME$ = $END$;", &[]),
            template("try", "try expression", "try $END$;", &[]),
            template("catch", "catch block", "$EXPR$ catch {\n\t$END$\n}", &[]),
            template("sw", "switch expression", "switch ($EXPR$) {\n\t$END$\n}", &[]),
            template("p", "std.debug.print", "std.debug.print(\"{any}\\n\", .{$END$});", &[]),
        ],
    },
    TemplateGroup {
        name: "C / C++",
        key: "c",
        contexts: &["c", "cpp", "objective-c", "objective-cpp"],
        templates: &[
            template("main", "main function", "int main(int argc, char *argv[]) {\n\t$END$\n\treturn 0;\n}", &[]),
            template("fori", "Indexed for loop", "for (int $I$ = 0; $I$ < $N$; ++$I$) {\n\t$END$\n}", &[variable("N"), variable("I").default("\"i\"")]),
            template("if", "if statement", "if ($COND$) {\n\t$END$\n}", &[]),
            template("ife", "if / else", "if ($COND$) {\n\t$END$\n} else {\n\t\n}", &[]),
            template("while", "while loop", "while ($COND$) {\n\t$END$\n}", &[]),
            template("do", "do / while loop", "do {\n\t$END$\n} while ($COND$);", &[]),
            template("sw", "switch statement", "switch ($EXPR$) {\n\tcase $VAL$:\n\t\t$END$\n\t\tbreak;\n\tdefault:\n\t\tbreak;\n}", &[]),
            template("st", "struct", "struct $NAME$ {\n\t$END$\n};", &[]),
            template("tds", "typedef struct", "typedef struct $NAME$ {\n\t$END$\n} $NAME$;", &[]),
            template("en", "enum", "enum $NAME$ {\n\t$END$\n};", &[]),
            template("inc", "#include <…>", "#include <$END$>", &[]),
            template("incl", "#include \"…\"", "#include \"$END$\"", &[]),
            template("incg", "Include guard", "#ifndef $GUARD$\n#define $GUARD$\n\n$END$\n\n#endif // $GUARD$", &[variable("GUARD").expression("capitalizeAndUnderscore(fileName())").default("\"HEADER_H\"").skip_if_defined()]),
            template("ifdef", "#ifdef … #endif", "#ifdef $NAME$\n$END$\n#endif", &[]),
            template("ifndef", "#ifndef … #endif", "#ifndef $NAME$\n$END$\n#endif", &[]),
            template("pf", "printf", "printf(\"$FMT$\\n\"$END$);", &[variable("FMT").default("\"%d\"")]),
        ],
    },
    TemplateGroup {
        name: "C++",
        key: "cpp",
        contexts: &["cpp", "objective-cpp"],
        templates: &[
            template("iter", "Range-based for loop", "for ($TYPE$ $ITEM$ : $RANGE$) {\n\t$END$\n}", &[variable("RANGE"), variable("TYPE").default("\"auto &\""), variable("ITEM").expression("suggestVariableName()").default("\"item\"")]),
            template("itit", "Iterate with begin() / end()", "for (auto $IT$ = $C$.begin(); $IT$ != $C$.end(); ++$IT$) {\n\t$END$\n}", &[variable("C"), variable("IT").default("\"it\"")]),
            template("ritit", "Iterate with rbegin() / rend()", "for (auto $IT$ = $C$.rbegin(); $IT$ != $C$.rend(); ++$IT$) {\n\t$END$\n}", &[variable("C"), variable("IT").default("\"it\"")]),
            template("cl", "class", "class $NAME$ {\npublic:\n\t$END$\n};", &[]),
            template("cls", "class with constructor and virtual destructor", "class $NAME$ {\npublic:\n\t$NAME$();\n\tvirtual ~$NAME$();\n\t$END$\n};", &[]),
            template("nsp", "namespace", "namespace $NAME$ {\n$END$\n} // namespace $NAME$", &[]),
            template("tmpl", "template <typename T>", "template <typename $T$>\n$END$", &[variable("T").default("\"T\"")]),
            template("lam", "Lambda", "[$CAPTURE$]($PARAMS$) {\n\t$END$\n}", &[variable("CAPTURE").default("\"&\"")]),
            template("try", "try / catch", "try {\n\t$END$\n} catch (const $EXC$ &$E$) {\n\t\n}", &[variable("EXC").default("\"std::exception\""), variable("E").default("\"e\"")]),
            template("cout", "std::cout", "std::cout << $END$ << std::endl;", &[]),
            template("cerr", "std::cerr", "std::cerr << $END$ << std::endl;", &[]),
            template("cin", "std::cin", "std::cin >> $END$;", &[]),
            template("uptr", "std::make_unique", "auto $NAME$ = std::make_unique<$TYPE$>($END$);", &[]),
            template("sptr", "std::make_shared", "auto $NAME$ = std::make_shared<$TYPE$>($END$);", &[]),
            template("sc", "static_cast", "static_cast<$TYPE$>($END$)", &[]),
            template("test", "GoogleTest test", "TEST($SUITE$, $NAME$) {\n\t$END$\n}", &[variable("SUITE").default("\"Suite\""), variable("NAME").default("\"Works\"")]),
            template("tc", "Catch2 / doctest test case", "TEST_CASE(\"$NAME$\") {\n\t$END$\n}", &[variable("NAME").default("\"it works\"")]),
        ],
    },
    TemplateGroup {
        name: "Java",
        key: "java",
        contexts: &["java"],
        templates: &[
            template("psvm", "main() method", "public static void main(String[] args) {\n\t$END$\n}", &[]),
            template("main", "main() method", "public static void main(String[] args) {\n\t$END$\n}", &[]),
            template("sout", "System.out.println", "System.out.println($END$);", &[]),
            template("soutc", "System.out::println", "System.out::println", &[]),
            template("souf", "System.out.printf", "System.out.printf(\"$END$\");", &[]),
            template("serr", "System.err.println", "System.err.println($END$);", &[]),
            template("serrc", "System.err::println", "System.err::println", &[]),
            template("soutm", "Print class and method name", "System.out.println(\"$CLASS$.$METHOD$\");", &[variable("CLASS").expression("className()").skip_if_defined(), variable("METHOD").expression("methodName()").skip_if_defined()]),
            template("fori", "Indexed for loop", "for (int $I$ = 0; $I$ < $N$; $I$++) {\n\t$END$\n}", &[variable("I").default("\"i\""), variable("N")]),
            template("iter", "Enhanced for loop", "for ($TYPE$ $ITEM$ : $ITER$) {\n\t$END$\n}", &[variable("ITER"), variable("TYPE").default("\"var\""), variable("ITEM").expression("suggestVariableName()").default("\"item\"")]),
            template("St", "String", "String $END$", &[]),
            template("psf", "public static final", "public static final $END$", &[]),
            template("psfi", "public static final int", "public static final int $END$", &[]),
            template("psfs", "public static final String", "public static final String $END$", &[]),
            template("prsf", "private static final", "private static final $END$", &[]),
            template("else-if", "Add else-if branch", "else if ($CONDITION$) {\n\t$END$\n}", &[]),
            template("ifn", "if (x == null)", "if ($VAR$ == null) {\n\t$END$\n}", &[]),
            template("inn", "if (x != null)", "if ($VAR$ != null) {\n\t$END$\n}", &[]),
            template("thr", "throw new", "throw new $END$", &[]),
            template("try", "try / catch", "try {\n\t$END$\n} catch ($EXC$ e) {\n\tthrow new RuntimeException(e);\n}", &[variable("EXC").default("\"Exception\"")]),
        ],
    },
    TemplateGroup {
        name: "Kotlin",
        key: "kt",
        contexts: &["kotlin"],
        templates: &[
            template("main", "main() function", "fun main() {\n\t$END$\n}", &[]),
            template("maina", "main(args) function", "fun main(args: Array<String>) {\n\t$END$\n}", &[]),
            template("psvma", "main(args) function", "fun main(args: Array<String>) {\n\t$END$\n}", &[]),
            template("maino", "main(args) function", "@JvmStatic\nfun main(args: Array<String>) {\n\t$END$\n}", &[]),
            template("psvmo", "main(args) function", "@JvmStatic\nfun main(args: Array<String>) {\n\t$END$\n}", &[]),
            template("fun", "Function", "fun $NAME$($PARAMS$) {\n\t$END$\n}", &[]),
            template("void", "Function returning nothing", "fun $NAME$($PARAMS$) {\n\t$END$\n}", &[]),
            template("fun0", "Function with no parameters", "fun $NAME$(): $RETURN$ {\n\t$END$\n}", &[variable("NAME"), variable("RETURN").default("\"Unit\"")]),
            template("fun1", "Function with return type", "fun $NAME$($PARAMS$): $RET$ {\n\t$END$\n}", &[]),
            template("fun2", "Function with two parameters", "fun $NAME$($PARAM1$: $PARAM1TYPE$, $PARAM2$: $PARAM2TYPE$): $RETURN$ {\n\t$END$\n}", &[variable("NAME"), variable("PARAM1").default("\"x\""), variable("PARAM1TYPE").default("\"Any\""), variable("PARAM2").default("\"y\""), variable("PARAM2TYPE").default("\"Any\""), variable("RETURN").default("\"Unit\"")]),
            template("closure", "Closure (function without name)", "{ $PARAM$ -> $PARAM_COPY$ }", &[variable("PARAM").default("\"x\""), variable("PARAM_COPY").expression("PARAM")]),
            template("exfun", "Extension function", "fun $RECEIVER$.$NAME$($PARAMS$): $RETURN$ {\n\t$END$\n}", &[variable("RECEIVER").default("\"Any\""), variable("NAME").default("\"f\""), variable("PARAMS"), variable("RETURN").default("\"Unit\"")]),
            template("exval", "Extension read-only property", "val $RECEIVER$.$NAME$: $TYPE$\n\tget() {\n\t\t$END$\n\t}", &[variable("RECEIVER").default("\"Any\""), variable("NAME").default("\"v\""), variable("TYPE").default("\"Any\"")]),
            template("exvar", "Extension read-write property", "var $RECEIVER$.$NAME$: $TYPE$\n\tget() {\n\t\t$END$\n\t}\n\tset(value) {\n\t\t\n\t}", &[variable("RECEIVER").default("\"Any\""), variable("NAME").default("\"v\""), variable("TYPE").default("\"Any\"")]),
            template("val", "val declaration", "val $NAME$ = $END$", &[]),
            template("var", "var declaration", "var $NAME$ = $END$", &[]),
            template("sout", "println", "println($END$)", &[]),
            template("serr", "System.err.println", "System.err.println($END$)", &[]),
            template("fori", "for (i in 0 until n)", "for ($I$ in 0 until $N$) {\n\t$END$\n}", &[variable("I").default("\"i\""), variable("N")]),
            template("iter", "for (item in items)", "for ($ITEM$ in $ITER$) {\n\t$END$\n}", &[variable("ITER"), variable("ITEM").expression("suggestVariableName()").default("\"item\"")]),
            template("ifn", "if (x == null)", "if ($VAR$ == null) {\n\t$END$\n}", &[]),
            template("inn", "if (x != null)", "if ($VAR$ != null) {\n\t$END$\n}", &[]),
            template("cls", "Class", "class $NAME$ {\n\t$END$\n}", &[]),
            template("interface", "Interface", "interface $NAME$ {\n\t$END$\n}", &[]),
            template("singleton", "Singleton", "object $NAME$ {\n\t$END$\n}", &[]),
            template("dcls", "Data class", "data class $NAME$($PARAMS$)$END$", &[]),
            template("obj", "Object", "object $NAME$ {\n\t$END$\n}", &[]),
            template("comp", "Companion object", "companion object {\n\t$END$\n}", &[]),
            template("test", "JUnit test", "@Test\nfun $NAME$() {\n\t$END$\n}", &[]),
        ],
    },
    TemplateGroup {
        name: "PHP",
        key: "php",
        contexts: &["php"],
        templates: &[
            template("fore", "foreach (iterable as value)", "foreach ($ITERABLE$ as $$$VALUE$) {\n\t$END$\n}", &[variable("ITERABLE"), variable("VALUE").default("\"value\"")]),
            template("forek", "foreach (iterable as key => value)", "foreach ($ITERABLE$ as $$$KEY$ => $$$VALUE$) {\n\t$END$\n}", &[variable("ITERABLE"), variable("KEY").default("\"key\""), variable("VALUE").default("\"value\"")]),
            template("pubf", "public function", "public function $NAME$($PARAMETERS$)\n{\n\t$END$\n}", &[]),
            template("prof", "protected function", "protected function $NAME$($PARAMETERS$)\n{\n\t$END$\n}", &[]),
            template("prif", "private function", "private function $NAME$($PARAMETERS$)\n{\n\t$END$\n}", &[]),
            template("pubsf", "public static function", "public static function $NAME$($PARAMETERS$)\n{\n\t$END$\n}", &[]),
            template("prosf", "protected static function", "protected static function $NAME$($PARAMETERS$)\n{\n\t$END$\n}", &[]),
            template("prisf", "private static function", "private static function $NAME$($PARAMETERS$)\n{\n\t$END$\n}", &[]),
            template("thr", "throw new", "throw new $END$;", &[]),
            template("eco", "echo", "echo \"$END$\";", &[]),
            template("inc", "include", "include '$END$';", &[]),
            template("inco", "include_once", "include_once '$END$';", &[]),
            template("rqr", "require", "require '$END$';", &[]),
            template("rqro", "require_once", "require_once '$END$';", &[]),
        ],
    },
    TemplateGroup {
        name: "SQL",
        key: "sql",
        contexts: &["sql-query"],
        templates: &[
            template("sel", "select all rows from a table", "select *\nfrom $table$$END$;", &[variable("table").expression("dbObjectName()")]),
            template("selw", "select specific rows from a table", "select *\nfrom $table$ $alias$\nwhere $alias$.$END$;", &[variable("table").expression("complete()"), variable("alias").expression("complete()").default("\"alias\"")]),
            template("selc", "select the number of specific rows in a table", "select count(*)\nfrom $table$ $alias$\nwhere $alias$.$END$;", &[variable("table").expression("complete()"), variable("alias").expression("complete()").default("\"alias\"")]),
            template("lim", "select a limited number of rows from a table", "select *\nfrom $table$\nlimit $size$$END$;", &[variable("table").expression("dbObjectName()"), variable("size").default("\"100\"")]),
        ],
    },
    TemplateGroup {
        name: "SQL",
        key: "sql",
        contexts: &["sql-statement"],
        templates: &[
            template("ins", "insert rows into a table", "insert into $table$ ($columns$)\nvalues ($END$);", &[variable("table").expression("dbObjectName()"), variable("columns").expression("dbColumns()")]),
            template("upd", "update values in a table", "update $table$\nset $col$ = $value$\nwhere $END$;", &[variable("table").expression("dbObjectName()"), variable("col").expression("complete()"), variable("value")]),
            template("del", "delete specific rows from a table", "delete\nfrom $table$\nwhere $END$;", &[variable("table").expression("dbObjectName()")]),
            template("tab", "new table definition", "create table $table$\n(\n    $col$ $type$ $null$$END$\n);", &[variable("table").default("\"new_table\""), variable("col").default("\"col\""), variable("type").default("\"int\""), variable("null").default("\"not null\"")]),
            template("view", "new view definition", "create view $view$ as\nselect *\nfrom $table$$END$;", &[variable("view").default("\"new_view\""), variable("table").expression("dbObjectName()")]),
        ],
    },
    TemplateGroup {
        name: "SQL",
        key: "sql",
        contexts: &["sql-code"],
        templates: &[
            template("col", "new column definition", "$col$ $type$ $null$$END$", &[variable("col").default("\"col\""), variable("type").default("\"int\""), variable("null").default("\"not null\"")]),
        ],
    },
    TemplateGroup {
        name: "General",
        key: "any",
        contexts: &["any"],
        templates: &[
            template("todo", "TODO comment", "$C$TODO: $END$$CE$", &[variable("C").expression("commentStart()").skip_if_defined(), variable("CE").expression("commentEnd()").skip_if_defined()]).anywhere(),
            template("fixme", "FIXME comment", "$C$FIXME: $END$$CE$", &[variable("C").expression("commentStart()").skip_if_defined(), variable("CE").expression("commentEnd()").skip_if_defined()]).anywhere(),
            template("hack", "HACK comment", "$C$HACK: $END$$CE$", &[variable("C").expression("commentStart()").skip_if_defined(), variable("CE").expression("commentEnd()").skip_if_defined()]).anywhere(),
            template("date", "Current date", "$D$$END$", &[variable("D").expression("date()").skip_if_defined()]).anywhere(),
        ],
    },
    TemplateGroup {
        name: "Surround",
        key: "surround.html",
        contexts: &["html", "jinja-html", "xml", "axaml", "vue", "svelte", "markdown", "mdx"],
        templates: &[
            template("T", "Surround with <tag></tag>", "<$TAG$>$SELECTION$</$TAG$>$END$", &[variable("TAG").default("\"div\"")]).id("tag"),
        ],
    },
    TemplateGroup {
        name: "Surround",
        key: "surround.java",
        contexts: &["java"],
        templates: &[
            template("C", "Surround with Callable", "java.util.concurrent.Callable<$RET$> callable = new java.util.concurrent.Callable<$RET$>() {\n\tpublic $RET$ call() throws Exception {\n\t\t$SELECTION$\n\t\t$END$\n\t}\n};", &[variable("RET").default("\"Object\"")]).id("callable"),
            template("RL", "Surround with ReadWriteLock.readLock", "$LOCK$.readLock().lock();\ntry {\n\t$SELECTION$\n} finally {\n\t$LOCK$.readLock().unlock();\n}$END$", &[variable("LOCK")]).id("readLock"),
            template("WL", "Surround with ReadWriteLock.writeLock", "$LOCK$.writeLock().lock();\ntry {\n\t$SELECTION$\n} finally {\n\t$LOCK$.writeLock().unlock();\n}$END$", &[variable("LOCK")]).id("writeLock"),
            template("I", "Iterate Iterable or array", "for ($ELEMENT_TYPE$ $VAR$ : $SELECTION$) {\n\t$END$\n}", &[variable("ELEMENT_TYPE").default("\"var\""), variable("VAR").expression("suggestVariableName()").default("\"item\"")]).id("iterate"),
        ],
    },
];
