//! Editor › Live Templates.

use anyhow::Result;
use collections::HashSet;
use editor::{Editor, EditorEvent};
use gpui::{ClickEvent, Context, Entity, Stateful, Subscription, Task, Window};
use live_templates::{
    ExpansionKey, LiveTemplate, LiveTemplateStore, TemplateScope, TemplateVariable, body_variables,
};
use ui::{ListItem, ListItemSpacing, Tooltip, prelude::*};
use util::ResultExt as _;

use super::template_fields::{
    Saves, TemplateField, TemplatePage, error_banners, field_box, hint, labeled_field,
    template_text, toolbar_list,
};
use crate::components::{SettingsCheckbox, settings_px};

const USER_GROUP: &str = "User";

struct VariableFields {
    name: String,
    expression: TemplateField,
    default_value: TemplateField,
    _subscriptions: [Subscription; 2],
}

pub(crate) struct LiveTemplatesPage {
    store: Option<Entity<LiveTemplateStore>>,
    selected: Option<String>,
    /// The selected template with every change made to it, including ones still being saved.
    draft: Option<LiveTemplate>,
    folded: HashSet<String>,
    filter: Entity<Editor>,
    abbreviation: TemplateField,
    description: TemplateField,
    group: TemplateField,
    body: TemplateField,
    contexts: TemplateField,
    variables: Vec<VariableFields>,
    saves: Saves,
    _subscriptions: Vec<Subscription>,
}

impl LiveTemplatesPage {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Filter", window, cx);
            editor
        });
        let abbreviation = TemplateField::single_line("abbreviation", window, cx);
        let description = TemplateField::single_line("", window, cx);
        let group = TemplateField::single_line(USER_GROUP, window, cx);
        let body = TemplateField::multi_line(window, cx);
        let contexts = TemplateField::single_line("any, rust, typescript…", window, cx);

        let mut subscriptions = [&abbreviation, &description, &group, &body, &contexts]
            .map(|field| Self::save_when_left(field, window, cx))
            .into_iter()
            .collect::<Vec<_>>();
        subscriptions.push(cx.subscribe(&filter, |_, _, event, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                cx.notify();
            }
        }));
        subscriptions.push(cx.on_release(|this, cx| {
            if let Some(task) = this.commit(cx) {
                task.detach_and_log_err(cx);
            }
        }));
        let store = LiveTemplateStore::try_global(cx);
        if let Some(store) = &store {
            subscriptions.push(cx.observe_in(store, window, |this, _, window, cx| {
                this.refresh(window, cx);
                cx.notify();
            }));
        }

        Self {
            store,
            selected: None,
            draft: None,
            folded: HashSet::default(),
            filter,
            abbreviation,
            description,
            group,
            body,
            contexts,
            variables: Vec::new(),
            saves: Saves::default(),
            _subscriptions: subscriptions,
        }
    }

    fn load_fields(&mut self, is_forced: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.draft.clone() else {
            self.variables.clear();
            return;
        };
        self.abbreviation
            .load(&draft.abbreviation, is_forced, window, cx);
        self.description
            .load(&draft.description, is_forced, window, cx);
        self.group.load(&draft.group, is_forced, window, cx);
        self.body.load(&draft.body, is_forced, window, cx);
        self.contexts
            .load(&draft.contexts.join(", "), is_forced, window, cx);

        let names = body_variables(&draft.body);
        let has_same_names = names
            .iter()
            .eq(self.variables.iter().map(|variable| &variable.name));
        if !has_same_names {
            self.variables = names
                .into_iter()
                .map(|name| {
                    let expression = TemplateField::single_line("className()", window, cx);
                    let default_value = TemplateField::single_line("\"value\"", window, cx);
                    let subscriptions = [
                        Self::save_when_left(&expression, window, cx),
                        Self::save_when_left(&default_value, window, cx),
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
        for fields in &mut self.variables {
            let variable = draft
                .variables
                .iter()
                .find(|variable| variable.name == fields.name);
            let expression = variable.map_or("", |variable| variable.expression.as_str());
            let default_value = variable.map_or("", |variable| variable.default_value.as_str());
            fields
                .expression
                .load(expression, is_forced || !has_same_names, window, cx);
            fields
                .default_value
                .load(default_value, is_forced || !has_same_names, window, cx);
        }
    }

    fn select(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.as_ref() == Some(&id) {
            return;
        }
        self.save_changes(window, cx);
        self.draft = self.store.as_ref().and_then(|store| {
            let template = store.read(cx).template(&id)?;
            Some(template.as_ref().clone())
        });
        self.selected = Some(id);
        self.load_fields(true, window, cx);
        cx.notify();
    }

    fn save(&mut self, template: LiveTemplate, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = self.store.clone() else {
            return;
        };
        if self.selected.as_ref() == Some(&template.id) {
            self.draft = Some(template.clone());
        }
        let task = store.update(cx, |store, cx| store.save_template(template, cx));
        self.track(task, window, cx);
    }

    /// Saves `template` as a new one and selects it.
    fn add(&mut self, template: LiveTemplate, window: &mut Window, cx: &mut Context<Self>) {
        self.filter
            .update(cx, |filter, cx| filter.set_text("", window, cx));
        self.folded.remove(&template.group);
        self.selected = Some(template.id.clone());
        self.draft = Some(template.clone());
        self.load_fields(true, window, cx);
        self.save(template, window, cx);
    }

    fn add_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_changes(window, cx);
        let selected = self.draft.as_ref();
        let group = selected
            .filter(|template| {
                self.store
                    .as_ref()
                    .is_some_and(|store| !store.read(cx).is_builtin(&template.id))
            })
            .map_or_else(|| USER_GROUP.to_string(), |template| template.group.clone());
        let contexts = selected.map_or_else(
            || vec!["any".to_string()],
            |template| template.contexts.clone(),
        );
        let template = LiveTemplate {
            id: LiveTemplateStore::new_template_id(),
            group,
            abbreviation: "abbr".to_string(),
            body: "$END$".to_string(),
            contexts,
            ..LiveTemplate::default()
        };
        self.add(template, window, cx);
    }

    fn duplicate_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_changes(window, cx);
        let Some(draft) = &self.draft else {
            return;
        };
        let template = LiveTemplate {
            id: LiveTemplateStore::new_template_id(),
            ..draft.clone()
        };
        self.add(template, window, cx);
    }

    fn remove_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(store), Some(id)) = (self.store.clone(), self.selected.take()) else {
            return;
        };
        self.draft = None;
        self.variables.clear();
        let task = store.update(cx, |store, cx| store.remove_template(id, cx));
        self.track(task, window, cx);
        cx.notify();
    }

    fn restore_default(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(store), Some(id)) = (self.store.clone(), self.selected.clone()) else {
            return;
        };
        // Drops unsaved edits, which would otherwise keep the fields from showing the default.
        self.draft = None;
        self.selected = None;
        let task = store.update(cx, |store, cx| store.reset_template(id.clone(), cx));
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                this.saves.error = result.err().map(|error| format!("{error:#}").into());
                this.select(id, window, cx);
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    fn set_enabled(
        &mut self,
        id: String,
        is_enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select(id, window, cx);
        self.save_changes(window, cx);
        if let Some(mut template) = self.draft.clone() {
            template.enabled = is_enabled;
            self.save(template, window, cx);
        }
    }

    fn set_group_enabled(
        &mut self,
        ids: Vec<String>,
        is_enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = self.store.clone() else {
            return;
        };
        self.save_changes(window, cx);
        if let Some(draft) = &mut self.draft
            && ids.contains(&draft.id)
        {
            draft.enabled = is_enabled;
        }
        let task = store.update(cx, |store, cx| {
            store.set_templates_enabled(&ids, is_enabled, cx)
        });
        self.track(task, window, cx);
    }

    /// The templates that match the filter, by group, in the order the groups first appear.
    fn groups(&self, cx: &App) -> Vec<(String, Vec<LiveTemplate>)> {
        let Some(store) = &self.store else {
            return Vec::new();
        };
        let filter = self.filter.read(cx).text(cx).trim().to_lowercase();
        let mut groups: Vec<(String, Vec<LiveTemplate>)> = Vec::new();
        for template in store.read(cx).templates() {
            let is_match = filter.is_empty()
                || format!(
                    "{} {} {}",
                    template.abbreviation, template.description, template.group
                )
                .to_lowercase()
                .contains(&filter);
            if !is_match {
                continue;
            }
            let template = template.as_ref().clone();
            match groups
                .iter_mut()
                .find(|(group, _)| *group == template.group)
            {
                Some((_, templates)) => templates.push(template),
                None => groups.push((template.group.clone(), vec![template])),
            }
        }
        groups
    }

    fn render_options(&self, store: &Entity<LiveTemplateStore>, cx: &mut Context<Self>) -> Div {
        let expands_with_tab = store.read(cx).expansion_key() == ExpansionKey::Tab;
        let shows_in_completion = store.read(cx).show_in_completion();
        let option = |id: &'static str, label: &'static str, checkbox: SettingsCheckbox| {
            h_flex()
                .id(id)
                .gap_2()
                .child(checkbox.aria_label(label))
                .child(Label::new(label))
        };
        v_flex()
            .gap_1()
            .child(option(
                "expand-with-tab-option",
                "Expand abbreviations with Tab",
                SettingsCheckbox::new("expand-with-tab", expands_with_tab).on_change({
                    let page = cx.weak_entity();
                    move |is_checked, window, cx| {
                        page.update(cx, |this, cx| {
                            let Some(store) = this.store.clone() else {
                                return;
                            };
                            let key = if is_checked {
                                ExpansionKey::Tab
                            } else {
                                ExpansionKey::None
                            };
                            let task =
                                store.update(cx, |store, cx| store.set_expansion_key(key, cx));
                            this.track(task, window, cx);
                        })
                        .log_err();
                    }
                }),
            ))
            .child(option(
                "show-in-completion-option",
                "Show live templates in code completion",
                SettingsCheckbox::new("show-in-completion", shows_in_completion).on_change({
                    let page = cx.weak_entity();
                    move |is_checked, window, cx| {
                        page.update(cx, |this, cx| {
                            let Some(store) = this.store.clone() else {
                                return;
                            };
                            let task = store.update(cx, |store, cx| {
                                store.set_show_in_completion(is_checked, cx)
                            });
                            this.track(task, window, cx);
                        })
                        .log_err();
                    }
                }),
            ))
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let has_selection = self.draft.is_some();
        h_flex()
            .gap_1()
            .child(
                IconButton::new("add-live-template", IconName::Plus)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Add Template"))
                    .on_click(cx.listener(|this, _, window, cx| this.add_template(window, cx))),
            )
            .child(
                IconButton::new("duplicate-live-template", IconName::Copy)
                    .icon_size(IconSize::Small)
                    .disabled(!has_selection)
                    .tooltip(Tooltip::text("Duplicate Template"))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.duplicate_template(window, cx)),
                    ),
            )
            .child(
                IconButton::new("remove-live-template", IconName::Dash)
                    .icon_size(IconSize::Small)
                    .disabled(!has_selection)
                    .tooltip(Tooltip::text("Remove Template"))
                    .on_click(cx.listener(|this, _, window, cx| this.remove_template(window, cx))),
            )
            .child(
                div()
                    .flex_1()
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(self.filter.clone()),
            )
    }

    fn render_list(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let is_filtering = !self.filter.read(cx).text(cx).trim().is_empty();
        let mut list = toolbar_list("live-template-list", cx);
        for (group, templates) in self.groups(cx) {
            // A filter shows what it matched, whether or not the group was folded.
            let is_expanded = is_filtering || !self.folded.contains(&group);
            let ids = templates
                .iter()
                .map(|template| template.id.clone())
                .collect::<Vec<_>>();
            let is_group_enabled = templates.iter().all(|template| template.enabled);
            let page = cx.weak_entity();
            let checkbox = SettingsCheckbox::new(
                SharedString::from(format!("enable-group-{group}")),
                is_group_enabled,
            )
            .aria_label(format!("Enable group {group}"))
            .on_change(move |is_checked, window, cx| {
                page.update(cx, |this, cx| {
                    this.set_group_enabled(ids.clone(), is_checked, window, cx)
                })
                .log_err();
            });
            list = list.child(
                ListItem::new(SharedString::from(format!("group-{group}")))
                    .spacing(ListItemSpacing::Sparse)
                    .start_slot(
                        h_flex()
                            .gap_1()
                            .child(
                                Icon::new(if is_expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size(IconSize::Small)
                                .color(Color::Muted),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("group-check-{group}")))
                                    .on_click(|_, _, cx| cx.stop_propagation())
                                    .child(checkbox),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Label::new(group.clone()))
                            .child(hint(templates.len().to_string())),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if !this.folded.remove(&group) {
                            this.folded.insert(group.clone());
                        }
                        cx.notify();
                    })),
            );
            if !is_expanded {
                continue;
            }
            for template in templates {
                list = list.child(self.render_row(template, cx));
            }
        }
        list
    }

    fn render_row(&self, template: LiveTemplate, cx: &mut Context<Self>) -> ListItem {
        let is_modified = self
            .store
            .as_ref()
            .is_some_and(|store| store.read(cx).is_modified_builtin(&template.id));
        let color = if !template.enabled {
            Color::Disabled
        } else if is_modified {
            Color::Modified
        } else {
            Color::Default
        };
        let page = cx.weak_entity();
        let checkbox = SettingsCheckbox::new(
            SharedString::from(format!("enable-{}", template.id)),
            template.enabled,
        )
        .aria_label(format!("Enable {}", template.abbreviation))
        .on_change({
            let id = template.id.clone();
            move |is_checked, window, cx| {
                page.update(cx, |this, cx| {
                    this.set_enabled(id.clone(), is_checked, window, cx)
                })
                .log_err();
            }
        });
        let id = template.id.clone();
        ListItem::new(SharedString::from(template.id.clone()))
            .spacing(ListItemSpacing::Sparse)
            .toggle_state(self.selected.as_ref() == Some(&template.id))
            .start_slot(
                div()
                    .id(SharedString::from(format!("check-{}", template.id)))
                    .pl(settings_px(36.))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(checkbox),
            )
            .child(
                h_flex()
                    .gap_2()
                    .min_w_0()
                    .child(Label::new(template.abbreviation).color(color))
                    .child(
                        Label::new(template.description)
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    ),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.select(id.clone(), window, cx)
            }))
    }

    fn render_variables(&self, cx: &mut Context<Self>) -> Option<Div> {
        let draft = self.draft.as_ref()?;
        if self.variables.is_empty() {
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
        for fields in &self.variables {
            let is_skipped = draft
                .variables
                .iter()
                .any(|variable| variable.name == fields.name && variable.skip_if_defined);
            let name = fields.name.clone();
            let page = cx.weak_entity();
            let checkbox =
                SettingsCheckbox::new(SharedString::from(format!("skip-{name}")), is_skipped)
                    .aria_label(format!("Skip {name} if defined"))
                    .on_change(move |is_checked, window, cx| {
                        page.update(cx, |this, cx| {
                            this.save_changes(window, cx);
                            if let Some(mut template) = this.draft.clone() {
                                variable_mut(&mut template, &name).skip_if_defined = is_checked;
                                this.save(template, window, cx);
                            }
                        })
                        .log_err();
                    });
            table = table.child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .w(settings_px(120.))
                            .child(Label::new(fields.name.clone()).truncate()),
                    )
                    .child(div().flex_1().child(field_box(&fields.expression, cx)))
                    .child(div().flex_1().child(field_box(&fields.default_value, cx)))
                    .child(div().w(settings_px(96.)).child(checkbox)),
            );
        }
        Some(table)
    }

    fn render_editor(&self, cx: &mut Context<Self>) -> Div {
        let (Some(draft), Some(store)) = (&self.draft, &self.store) else {
            return v_flex().child(hint("Select a template to edit it"));
        };
        let is_modified = store.read(cx).is_modified_builtin(&draft.id);
        let expands_anywhere = draft.scope == TemplateScope::Any;
        let page = cx.weak_entity();
        let scope_checkbox = SettingsCheckbox::new("expand-in-comments", expands_anywhere)
            .aria_label("Also expand in comments and strings")
            .on_change(move |is_checked, window, cx| {
                page.update(cx, |this, cx| {
                    this.save_changes(window, cx);
                    if let Some(mut template) = this.draft.clone() {
                        template.scope = if is_checked {
                            TemplateScope::Any
                        } else {
                            TemplateScope::Code
                        };
                        this.save(template, window, cx);
                    }
                })
                .log_err();
            });
        let variables = self.render_variables(cx);
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(div().w(settings_px(180.)).child(labeled_field(
                        "Abbreviation",
                        &self.abbreviation,
                        cx,
                    )))
                    .child(div().flex_1().child(labeled_field(
                        "Description",
                        &self.description,
                        cx,
                    ))),
            )
            .child(labeled_field("Group", &self.group, cx))
            .child(template_text("Template text", &self.body, cx))
            .child(hint(
                "$NAME$ variables (repeated ones are linked), $END$ caret, $SELECTION$ surrounded \
                 text, $$ a dollar sign. Leading tabs are indent units.",
            ))
            .child(labeled_field("Contexts", &self.contexts, cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(scope_checkbox)
                    .child(Label::new("Also expand in comments and strings")),
            )
            .children(variables)
            .child(hint(
                "Functions: className() methodName() fileName() fileNameWithoutExtension() \
                 date(\"yyyy-MM-dd\") time() user() clipboard() complete() suggestVariableName() \
                 commentStart() capitalize(…) camelCase(…) snakeCase(…)",
            ))
            .when(is_modified, |this| {
                this.child(
                    h_flex().child(
                        Button::new("restore-live-template", "Restore Default")
                            .style(ButtonStyle::Outlined)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.restore_default(window, cx)),
                            ),
                    ),
                )
            })
    }
}

/// The variable of `template` called `name`. Declaring a variable must not change the order the
/// variables are visited in, so all of them are declared, in that order.
fn variable_mut<'a>(template: &'a mut LiveTemplate, name: &str) -> &'a mut TemplateVariable {
    for used in body_variables(&template.body) {
        if !template
            .variables
            .iter()
            .any(|variable| variable.name == used)
        {
            template.variables.push(TemplateVariable {
                name: used,
                ..TemplateVariable::default()
            });
        }
    }
    let index = template
        .variables
        .iter()
        .position(|variable| variable.name == name)
        .unwrap_or_else(|| {
            template.variables.push(TemplateVariable {
                name: name.to_string(),
                ..TemplateVariable::default()
            });
            template.variables.len() - 1
        });
    &mut template.variables[index]
}

impl TemplatePage for LiveTemplatesPage {
    fn saves(&mut self) -> &mut Saves {
        &mut self.saves
    }

    fn commit(&mut self, cx: &mut App) -> Option<Task<Result<()>>> {
        let store = self.store.clone()?;
        let original = self.draft.clone()?;
        let mut template = original.clone();
        if let Some(abbreviation) = self.abbreviation.take_change(cx) {
            match abbreviation.trim() {
                "" => self.abbreviation.reject(),
                abbreviation => template.abbreviation = abbreviation.to_string(),
            }
        }
        if let Some(description) = self.description.take_change(cx) {
            template.description = description;
        }
        if let Some(group) = self.group.take_change(cx) {
            template.group = match group.trim() {
                "" => USER_GROUP.to_string(),
                group => group.to_string(),
            };
        }
        if let Some(body) = self.body.take_change(cx) {
            template.body = body;
        }
        if let Some(contexts) = self.contexts.take_change(cx) {
            template.contexts = contexts
                .split(|character: char| character == ',' || character.is_whitespace())
                .filter(|context| !context.is_empty())
                .map(str::to_string)
                .collect();
        }
        for fields in &mut self.variables {
            if let Some(expression) = fields.expression.take_change(cx) {
                variable_mut(&mut template, &fields.name).expression = expression;
            }
            if let Some(default_value) = fields.default_value.take_change(cx) {
                variable_mut(&mut template, &fields.name).default_value = default_value;
            }
        }
        if template == original {
            return None;
        }
        self.draft = Some(template.clone());
        Some(store.update(cx, |store, cx| store.save_template(template, cx)))
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = self.store.clone() else {
            return;
        };
        if self.saves.pending > 0 {
            return;
        }
        let template = self
            .selected
            .as_ref()
            .and_then(|id| store.read(cx).template(id))
            .map(|template| template.as_ref().clone());
        if template.is_none() {
            self.selected = None;
        }
        self.draft = template;
        self.load_fields(false, window, cx);
    }
}

impl Render for LiveTemplatesPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = v_flex()
            .id("live-templates-page")
            .w_full()
            .px(settings_px(16.))
            .gap_2()
            .on_action(
                cx.listener(|this, _: &menu::Confirm, window, cx| this.save_changes(window, cx)),
            );
        let Some(store) = self.store.clone() else {
            return page.child(hint("Live templates are not available"));
        };
        let load_error = store.read(cx).load_error().cloned();
        let options = self.render_options(&store, cx);
        let toolbar = self.render_toolbar(cx);
        let list = self.render_list(cx);
        let editor = self.render_editor(cx);
        page.children(error_banners(load_error, &self.saves))
            .child(options)
            .child(toolbar)
            .child(list)
            .child(editor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::{Focusable as _, TestAppContext, VisualTestContext};
    use settings::SettingsStore;

    fn set_up(
        cx: &mut TestAppContext,
    ) -> (
        Entity<LiveTemplatesPage>,
        Entity<LiveTemplateStore>,
        &mut VisualTestContext,
    ) {
        let fs = FakeFs::new(cx.executor());
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            menu::init();
            live_templates::init(fs.clone(), cx);
        });
        cx.run_until_parked();
        let (page, cx) = cx.add_window_view(LiveTemplatesPage::new);
        cx.update(|window, _| window.activate_window());
        let store = cx.update(|_, cx| LiveTemplateStore::try_global(cx).unwrap());
        (page, store, cx)
    }

    fn type_into(
        page: &Entity<LiveTemplatesPage>,
        field: fn(&LiveTemplatesPage) -> &TemplateField,
        text: &str,
        cx: &mut VisualTestContext,
    ) {
        page.update_in(cx, |page, window, cx| {
            let editor = field(page).editor.clone();
            window.focus(&editor.focus_handle(cx), cx);
            editor.update(cx, |editor, cx| editor.set_text(text, window, cx));
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn test_fields_are_saved_on_enter_and_when_left(cx: &mut TestAppContext) {
        let (page, store, cx) = set_up(cx);
        let (id, abbreviation) = store.read_with(cx, |store, _| {
            let template = &store.templates()[0];
            (template.id.clone(), template.abbreviation.clone())
        });
        page.update_in(cx, |page, window, cx| page.select(id.clone(), window, cx));

        type_into(&page, |page| &page.abbreviation, "renamed", cx);
        store.read_with(cx, |store, _| {
            assert_eq!(store.template(&id).unwrap().abbreviation, abbreviation);
        });
        cx.dispatch_action(menu::Confirm);
        cx.run_until_parked();
        store.read_with(cx, |store, _| {
            assert_eq!(store.template(&id).unwrap().abbreviation, "renamed");
            assert!(store.is_modified_builtin(&id));
        });

        type_into(&page, |page| &page.body, "$VALUE$ $END$", cx);
        type_into(&page, |page| &page.description, "changed", cx);
        store.read_with(cx, |store, _| {
            assert_eq!(store.template(&id).unwrap().body, "$VALUE$ $END$");
        });
        page.read_with(cx, |page, _| {
            assert_eq!(page.variables.len(), 1);
            assert_eq!(page.variables[0].name, "VALUE");
        });
        type_into(
            &page,
            |page| &page.variables[0].expression,
            "complete()",
            cx,
        );
        type_into(&page, |page| &page.abbreviation, "  ", cx);
        cx.dispatch_action(menu::Confirm);
        cx.run_until_parked();
        store.read_with(cx, |store, _| {
            let template = store.template(&id).unwrap();
            assert_eq!(template.description, "changed");
            assert_eq!(template.variables[0].expression, "complete()");
            assert_eq!(template.abbreviation, "renamed");
        });
        page.read_with(cx, |page, cx| {
            assert_eq!(page.abbreviation.editor.read(cx).text(cx), "renamed");
        });

        page.update_in(cx, |page, window, cx| page.restore_default(window, cx));
        cx.run_until_parked();
        store.read_with(cx, |store, _| assert!(!store.is_modified_builtin(&id)));
        page.read_with(cx, |page, cx| {
            assert_eq!(page.abbreviation.editor.read(cx).text(cx), abbreviation);
        });
    }

    #[gpui::test]
    fn test_adding_copying_disabling_and_removing(cx: &mut TestAppContext) {
        let (page, store, cx) = set_up(cx);
        let count = store.read_with(cx, |store, _| store.templates().len());

        page.update_in(cx, |page, window, cx| page.add_template(window, cx));
        cx.run_until_parked();
        let added = page.read_with(cx, |page, _| page.selected.clone().unwrap());
        store.read_with(cx, |store, _| {
            let template = store.template(&added).unwrap();
            assert_eq!(template.group, "User");
            assert_eq!(template.contexts, ["any"]);
        });

        page.update_in(cx, |page, window, cx| page.duplicate_template(window, cx));
        cx.run_until_parked();
        let copy = page.read_with(cx, |page, _| page.selected.clone().unwrap());
        assert_ne!(copy, added);

        page.update_in(cx, |page, window, cx| {
            page.set_enabled(copy.clone(), false, window, cx)
        });
        cx.run_until_parked();
        store.read_with(cx, |store, _| {
            assert!(!store.template(&copy).unwrap().enabled);
            assert_eq!(store.templates().len(), count + 2);
        });

        page.update_in(cx, |page, window, cx| {
            page.set_group_enabled(vec![added.clone(), copy.clone()], true, window, cx)
        });
        cx.run_until_parked();
        store.read_with(cx, |store, _| {
            assert!(store.template(&copy).unwrap().enabled);
        });

        page.update_in(cx, |page, window, cx| page.remove_template(window, cx));
        cx.run_until_parked();
        store.read_with(cx, |store, _| {
            assert!(store.template(&copy).is_none());
            assert!(store.template(&added).is_some());
        });
    }
}
