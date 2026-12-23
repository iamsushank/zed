//! IntelliJ-style live templates: the template model, its expansion to snippets, the templates that
//! ship with the editor, and the user's customizations of them. Contains no UI.

mod builtins;
mod expression;
mod index;
mod model;
mod store;
mod surrounders;

pub use builtins::builtin_templates;
pub use expression::{TemplateFunctions, called_functions, unsupported_functions};
pub use index::{TemplateIndex, language_id, retain_applicable_at};
pub use model::{
    Expansion, ExpansionContext, LiveTemplate, Segment, SurroundedText, TemplateScope,
    TemplateVariable, body_from_text, body_variables, expand, expand_each, parse_body,
    uses_selection,
};
pub use store::{ExpansionKey, LiveTemplateFile, LiveTemplateStore, init};
pub use surrounders::{
    SurroundMnemonic, SurroundSelection, Surrounder, SurrounderKind, assign_mnemonics,
    surrounders_for,
};
