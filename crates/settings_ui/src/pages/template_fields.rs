//! What the template pages share: text fields that are written back when left, and the saving
//! itself.

use anyhow::Result;
use editor::{Editor, EditorEvent, actions};
use gpui::{Context, Entity, Focusable, Subscription, Task, TextStyleRefinement, Window};
use live_templates::TemplateVariable;
use settings::Settings as _;
use theme_settings::ThemeSettings;
use ui::{Banner, prelude::*};
use util::ResultExt as _;

use crate::components::{SettingsCheckbox, settings_px};

pub(crate) const FUNCTIONS_HINT: &str = "Functions: className() methodName() fileName() \
     fileNameWithoutExtension() date(\"yyyy-MM-dd\") time() user() clipboard() complete() \
     suggestVariableName() commentStart() capitalize(…) camelCase(…) snakeCase(…)";

pub(crate) struct TemplateField {
    pub(crate) editor: Entity<Editor>,
    /// The text the field was last loaded with or saved as.
    saved: String,
    is_rejected: bool,
}

impl TemplateField {
    pub(crate) fn single_line(placeholder: &str, window: &mut Window, cx: &mut App) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(placeholder, window, cx);
            editor
        });
        Self {
            editor,
            saved: String::new(),
            is_rejected: false,
        }
    }

    pub(crate) fn multi_line(window: &mut Window, cx: &mut App) -> Self {
        let font_family = ThemeSettings::get_global(cx).buffer_font.family.clone();
        let editor = cx.new(|cx| {
            let mut editor = Editor::auto_height(8, 18, window, cx);
            editor.set_text_style_refinement(TextStyleRefinement {
                font_family: Some(font_family),
                ..Default::default()
            });
            editor
        });
        Self {
            editor,
            saved: String::new(),
            is_rejected: false,
        }
    }

    /// Shows `value`, unless the field holds an edit that has not been saved yet and `is_forced`
    /// is false.
    pub(crate) fn load(&mut self, value: &str, is_forced: bool, window: &mut Window, cx: &mut App) {
        let text = self.editor.read(cx).text(cx);
        if !is_forced && !self.is_rejected && (text != self.saved || value == self.saved) {
            return;
        }
        self.is_rejected = false;
        self.saved = value.to_string();
        if text != value {
            self.editor.update(cx, |editor, cx| {
                editor.set_text(value.to_string(), window, cx)
            });
        }
    }

    /// The text, if it was edited since it was loaded or last taken.
    pub(crate) fn take_change(&mut self, cx: &App) -> Option<String> {
        let text = self.editor.read(cx).text(cx);
        if text == self.saved {
            return None;
        }
        self.saved = text.clone();
        Some(text)
    }

    /// Makes the next `load` put back the saved value, for input that cannot be saved.
    pub(crate) fn reject(&mut self) {
        self.is_rejected = true;
    }
}

#[derive(Default)]
pub(crate) struct Saves {
    pub(crate) pending: usize,
    pub(crate) error: Option<SharedString>,
}

pub(crate) trait TemplatePage: Sized + 'static {
    fn saves(&mut self) -> &mut Saves;

    /// Writes the edited fields to the store.
    fn commit(&mut self, cx: &mut App) -> Option<Task<Result<()>>>;

    /// Shows the store's current state. Does nothing while saves are pending, since the store
    /// does not have their changes yet.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>);

    fn track(&mut self, task: Task<Result<()>>, window: &mut Window, cx: &mut Context<Self>) {
        self.saves().pending += 1;
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                let saves = this.saves();
                saves.pending = saves.pending.saturating_sub(1);
                saves.error = result.err().map(|error| format!("{error:#}").into());
                this.refresh(window, cx);
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    fn save_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.commit(cx) {
            Some(task) => self.track(task, window, cx),
            // Puts back what could not be saved.
            None => self.refresh(window, cx),
        }
        cx.notify();
    }

    fn save_when_left(
        field: &TemplateField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(&field.editor, window, |this, _, event, window, cx| {
            if matches!(event, EditorEvent::Blurred) {
                this.save_changes(window, cx);
            }
        })
    }
}

/// The fields for a variable that a template body uses.
pub(crate) struct VariableFields {
    pub(crate) name: String,
    pub(crate) expression: TemplateField,
    default_value: TemplateField,
    _subscriptions: [Subscription; 2],
}

/// Makes `fields` those for the variables called `names`, and shows how these are declared.
pub(crate) fn load_variables<Page: TemplatePage>(
    fields: &mut Vec<VariableFields>,
    names: Vec<String>,
    variables: &[TemplateVariable],
    is_forced: bool,
    window: &mut Window,
    cx: &mut Context<Page>,
) {
    let has_same_names = names.iter().eq(fields.iter().map(|field| &field.name));
    if !has_same_names {
        *fields = names
            .into_iter()
            .map(|name| {
                let expression = TemplateField::single_line("className()", window, cx);
                let default_value = TemplateField::single_line("\"value\"", window, cx);
                let subscriptions = [
                    Page::save_when_left(&expression, window, cx),
                    Page::save_when_left(&default_value, window, cx),
                ];
                VariableFields {
                    name,
                    expression,
                    default_value,
                    _subscriptions: subscriptions,
                }
            })
            .collect();
    }
    let is_forced = is_forced || !has_same_names;
    for field in fields {
        let variable = variables
            .iter()
            .find(|variable| variable.name == field.name);
        let expression = variable.map_or("", |variable| variable.expression.as_str());
        let default_value = variable.map_or("", |variable| variable.default_value.as_str());
        field.expression.load(expression, is_forced, window, cx);
        field
            .default_value
            .load(default_value, is_forced, window, cx);
    }
}

/// Writes the edited fields to `variables`. `names` are the ones the body uses.
pub(crate) fn take_variable_changes(
    fields: &mut [VariableFields],
    variables: &mut Vec<TemplateVariable>,
    names: &[String],
    cx: &App,
) {
    for field in fields {
        if let Some(expression) = field.expression.take_change(cx) {
            variable_mut(variables, names, &field.name).expression = expression;
        }
        if let Some(default_value) = field.default_value.take_change(cx) {
            variable_mut(variables, names, &field.name).default_value = default_value;
        }
    }
}

/// The variable called `name`. Declaring a variable must not change the order the variables are
/// visited in, so all `names` that the body uses are declared, in that order.
pub(crate) fn variable_mut<'a>(
    variables: &'a mut Vec<TemplateVariable>,
    names: &[String],
    name: &str,
) -> &'a mut TemplateVariable {
    for used in names {
        if !variables.iter().any(|variable| variable.name == *used) {
            variables.push(TemplateVariable {
                name: used.clone(),
                ..TemplateVariable::default()
            });
        }
    }
    let index = variables
        .iter()
        .position(|variable| variable.name == name)
        .unwrap_or_else(|| {
            variables.push(TemplateVariable {
                name: name.to_string(),
                ..TemplateVariable::default()
            });
            variables.len() - 1
        });
    &mut variables[index]
}

pub(crate) fn render_variables<Page: TemplatePage>(
    fields: &[VariableFields],
    variables: &[TemplateVariable],
    set_skipped: fn(&mut Page, &str, bool, &mut Window, &mut Context<Page>),
    cx: &mut Context<Page>,
) -> Option<Div> {
    if fields.is_empty() {
        return None;
    }
    let header = |title: &'static str| div().flex_1().child(hint(title));
    let mut table = v_flex().gap_1().child(
        h_flex()
            .gap_2()
            .child(div().w(settings_px(120.)).child(hint("Variable")))
            .child(header("Expression"))
            .child(header("Default value"))
            .child(div().w(settings_px(96.)).child(hint("Skip if defined"))),
    );
    for field in fields {
        let is_skipped = variables
            .iter()
            .any(|variable| variable.name == field.name && variable.skip_if_defined);
        let name = field.name.clone();
        let page = cx.weak_entity();
        let checkbox =
            SettingsCheckbox::new(SharedString::from(format!("skip-{name}")), is_skipped)
                .aria_label(format!("Skip {name} if defined"))
                .on_change(move |is_checked, window, cx| {
                    page.update(cx, |page, cx| {
                        set_skipped(page, &name, is_checked, window, cx)
                    })
                    .log_err();
                });
        table = table.child(
            h_flex()
                .gap_2()
                .child(
                    div()
                        .w(settings_px(120.))
                        .child(Label::new(field.name.clone()).truncate()),
                )
                .child(div().flex_1().child(field_box(&field.expression, cx)))
                .child(div().flex_1().child(field_box(&field.default_value, cx)))
                .child(div().w(settings_px(96.)).child(checkbox)),
        );
    }
    Some(table)
}

pub(crate) fn option_row(
    id: &'static str,
    label: &'static str,
    checkbox: SettingsCheckbox,
) -> gpui::Stateful<Div> {
    h_flex()
        .id(id)
        .gap_2()
        .child(checkbox.aria_label(label))
        .child(Label::new(label))
}

fn field_box(field: &TemplateField, cx: &App) -> Div {
    let colors = cx.theme().colors();
    div()
        .w_full()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(colors.border)
        .bg(colors.editor_background)
        .track_focus(&field.editor.focus_handle(cx))
        .focus(|style| style.border_color(colors.border_focused))
        .child(field.editor.clone())
}

fn field_label(label: &'static str) -> Label {
    Label::new(label).size(LabelSize::Small).color(Color::Muted)
}

pub(crate) fn labeled_field(label: &'static str, field: &TemplateField, cx: &App) -> Div {
    v_flex()
        .w_full()
        .min_w_0()
        .gap_0p5()
        .child(field_label(label))
        .child(field_box(field, cx))
}

/// A multi-line field, where Enter starts a new line and Tab inserts a tab character.
pub(crate) fn template_text(label: &'static str, field: &TemplateField, cx: &App) -> Div {
    let newline_editor = field.editor.clone();
    let tab_editor = field.editor.clone();
    v_flex()
        .w_full()
        .min_w_0()
        .gap_0p5()
        .child(field_label(label))
        .child(
            field_box(field, cx)
                .capture_action(move |_: &menu::Confirm, window, cx| {
                    cx.stop_propagation();
                    newline_editor.update(cx, |editor, cx| {
                        editor.newline(&actions::Newline, window, cx)
                    });
                })
                .capture_action(move |_: &actions::Tab, window, cx| {
                    cx.stop_propagation();
                    tab_editor.update(cx, |editor, cx| editor.insert("\t", window, cx));
                }),
        )
}

pub(crate) fn hint(text: impl Into<SharedString>) -> Label {
    Label::new(text.into())
        .size(LabelSize::XSmall)
        .color(Color::Muted)
}

pub(crate) fn toolbar_list(id: &'static str, cx: &App) -> gpui::Stateful<Div> {
    v_flex()
        .id(id)
        .w_full()
        .h(settings_px(260.))
        .overflow_y_scroll()
        .rounded_md()
        .border_1()
        .border_color(cx.theme().colors().border_variant)
}

pub(crate) fn error_banners(
    load_error: Option<SharedString>,
    saves: &Saves,
) -> impl Iterator<Item = Banner> {
    load_error
        .into_iter()
        .chain(saves.error.clone())
        .map(|error| {
            Banner::new()
                .severity(Severity::Warning)
                .child(Label::new(error).size(LabelSize::Small))
        })
}
