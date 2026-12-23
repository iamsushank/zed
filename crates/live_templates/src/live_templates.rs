//! IntelliJ-style live templates, postfix templates and file templates: the
//! template models, their expansion, the
//! templates that ship with the editor, and the user's customizations of them. Contains no UI.

mod builtins;
mod expression;
mod file_templates;
mod index;
mod model;
mod postfix;
mod store;
mod surrounders;

pub use builtins::builtin_templates;
pub use expression::{TemplateFunctions, called_functions, unsupported_functions};
pub use file_templates::{
    FileTemplate, FileTemplateCustomizations, FileTemplateFile, FileTemplateKind,
    FileTemplateStore, FileTemplateVariables, NameStyle, PackageStyle, PlannedFile,
    ProjectFileTemplates, RenderedFile, TemplateFragment, TemplateScheme, block_scoped_namespace,
    builtin_code_templates, builtin_file_templates, builtin_includes, composer_psr4,
    csproj_file_scoped, csproj_root_namespace, detect_project_type, expand_includes, find_fragment,
    go_package_of, infer_csharp_namespace, infer_go_package, infer_jvm_package,
    infer_php_namespace, offered_in_new_menu, plan_file, render_file_template, style_name,
};
pub use index::{TemplateIndex, language_id, retain_applicable_at};
pub use model::{
    Expansion, ExpansionContext, LiveTemplate, Segment, SurroundedText, TemplateScope,
    TemplateVariable, body_from_text, body_variables, expand, expand_each, parse_body,
    uses_selection,
};
pub use postfix::{
    EXPRESSION_VARIABLE, POSTFIX_GROUPS, PostfixExpression, PostfixGroup, PostfixIndex,
    PostfixSettings, PostfixTemplate, builtin_postfix_templates, expression_start, is_compound,
    is_postfix_key, is_postfix_key_character, suggest_variable_name,
};
pub use store::{ExpansionKey, LiveTemplateFile, LiveTemplateStore, init};
pub use surrounders::{
    SurroundMnemonic, SurroundSelection, Surrounder, SurrounderKind, assign_mnemonics,
    surrounders_for,
};
