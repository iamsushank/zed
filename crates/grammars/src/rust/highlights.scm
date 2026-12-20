(identifier) @variable

(metavariable) @variable

(type_identifier) @type.rust

(fragment_specifier) @type.rust

(primitive_type) @type.builtin

(self) @variable.special.rust

(field_identifier) @property

(shorthand_field_identifier) @property

; Reading a field is plain text; declaring or initializing one is not
(field_expression
  field: (field_identifier) @variable)

(scoped_identifier
  path: (identifier) @namespace.rust)

(scoped_identifier
  path: (scoped_identifier
    name: (identifier) @namespace.rust))

(scoped_type_identifier
  path: (identifier) @namespace.rust)

(scoped_type_identifier
  path: (scoped_identifier
    name: (identifier) @namespace.rust))

(use_declaration
  argument: (scoped_identifier
    path: (identifier) @namespace.rust))

(mod_item
  name: (identifier) @namespace.rust)

(use_declaration
  argument: (identifier) @namespace.rust)

(extern_crate_declaration
  name: (identifier) @namespace.rust)

(trait_item
  name: (type_identifier) @type.trait.rust)

(impl_item
  trait: (type_identifier) @type.trait.rust)

(abstract_type
  trait: (type_identifier) @type.trait.rust)

(dynamic_type
  trait: (type_identifier) @type.trait.rust)

(trait_bounds
  (type_identifier) @type.trait.rust)

(call_expression
  function: [
    (identifier) @function
    (scoped_identifier
      name: (identifier) @function)
    (field_expression
      field: (field_identifier) @function)
  ])

(generic_function
  function: [
    (identifier) @function
    (scoped_identifier
      name: (identifier) @function)
    (field_expression
      field: (field_identifier) @function.method)
  ])

(function_item
  name: (identifier) @function.definition)

(function_signature_item
  name: (identifier) @function.definition)

(trait_item
  body: (declaration_list
    (function_signature_item
      name: (identifier) @function.trait.rust)))

(trait_item
  body: (declaration_list
    (function_item
      name: (identifier) @function.trait.rust)))

(impl_item
  trait: (_)
  body: (declaration_list
    (function_item
      name: (identifier) @function.trait.rust)))

(macro_invocation
  macro: [
    (identifier) @function.macro.rust
    (scoped_identifier
      name: (identifier) @function.macro.rust)
  ])

(macro_invocation
  "!" @function.macro.rust)

(macro_definition
  name: (identifier) @function.macro.rust)

; Identifier conventions
; Assume uppercase names are types/enum-constructors
((identifier) @type.rust
  (#match? @type.rust "^[A-Z]"))

; Single capital letters are almost always generic type parameters
((type_identifier) @type.parameter.rust
  (#match? @type.parameter.rust "^[A-Z]$"))

(enum_item
  name: (type_identifier) @type.enum.rust)

; Variants named through their enum: `Kind::Square`
(scoped_identifier
  path: (identifier) @type.rust
  name: (identifier) @variant.rust
  (#match? @variant.rust "^[A-Z]"))

(scoped_type_identifier
  path: (identifier) @type.rust
  name: (type_identifier) @variant.rust
  (#match? @type.rust "^[A-Z]"))

; Ensure enum variants are highlighted correctly regardless of naming convention
(enum_variant
  name: (identifier) @variant.rust)

[
  "("
  ")"
  "{"
  "}"
  "["
  "]"
] @punctuation.bracket

(_
  .
  "<" @punctuation.bracket
  ">" @punctuation.bracket)

[
  "."
  ";"
  ","
  "::"
] @punctuation.delimiter

"#" @punctuation.special

[
  "as"
  "async"
  "const"
  "default"
  "dyn"
  "enum"
  "extern"
  "fn"
  "impl"
  "let"
  "macro_rules!"
  "mod"
  "move"
  "pub"
  "raw"
  "ref"
  "static"
  "struct"
  "for"
  "trait"
  "type"
  "union"
  "unsafe"
  "use"
  "where"
  (crate)
  (mutable_specifier)
  (super)
] @keyword

[
  "await"
  "break"
  "continue"
  "else"
  "if"
  "in"
  "loop"
  "match"
  "return"
  "while"
  "yield"
] @keyword.control

(for_expression
  "for" @keyword.control)

[
  (string_literal)
  (raw_string_literal)
  (char_literal)
] @string

(escape_sequence) @string.escape

[
  (integer_literal)
  (float_literal)
] @number

(boolean_literal) @boolean

[
  (line_comment)
  (block_comment)
] @comment

[
  (line_comment
    (doc_comment))
  (block_comment
    (doc_comment))
] @comment.doc

[
  "!="
  "%"
  "%="
  "&"
  "&="
  "&&"
  "*"
  "*="
  "+"
  "+="
  "-"
  "-="
  "->"
  ".."
  "..="
  "..."
  "/="
  ":"
  "<<"
  "<<="
  "<"
  "<="
  "="
  "=="
  "=>"
  ">"
  ">="
  ">>"
  ">>="
  "@"
  "^"
  "^="
  "|"
  "|="
  "||"
  "?"
] @operator

; Avoid highlighting these as operators when used in doc comments.
(unary_expression
  "!" @operator)

operator: "/" @operator

(lifetime
  "'" @lifetime.rust
  (identifier) @lifetime.rust)

(parameter
  (identifier) @variable.parameter)

(attribute_item
  (attribute
    [
      (identifier) @attribute
      (scoped_identifier
        name: (identifier) @attribute)
      (token_tree
        (identifier) @attribute
        (#match? @attribute "^[a-z\\d_]*$"))
      (token_tree
        (identifier) @none
        "::"
        (#match? @none "^[a-z\\d_]*$"))
    ]))

(inner_attribute_item
  (attribute
    [
      (identifier) @attribute
      (scoped_identifier
        name: (identifier) @attribute)
      (token_tree
        (identifier) @attribute
        (#match? @attribute "^[a-z\\d_]*$"))
      (token_tree
        (identifier) @none
        "::"
        (#match? @none "^[a-z\\d_]*$"))
    ]))
