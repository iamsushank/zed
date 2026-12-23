//! Editor › General › Postfix Completion.

use anyhow::Result;
use collections::HashMap;
use gpui::{ClickEvent, Context, Entity, Stateful, Subscription, Task, Window};
use live_templates::{
    EXPRESSION_VARIABLE, LiveTemplateStore, POSTFIX_GROUPS, PostfixSettings, PostfixTemplate,
    body_variables, is_postfix_key,
};
use ui::{ListItem, ListItemSpacing, Tooltip, prelude::*};
use util::ResultExt as _;

use super::template_fields::{
    FUNCTIONS_HINT, Saves, TemplateField, TemplatePage, VariableFields, error_banners, hint,
    labeled_field, load_variables, option_row, render_variables, take_variable_changes,
    template_text, toolbar_list, variable_mut,
};
use crate::components::{SettingsCheckbox, settings_px};

const EXAMPLE_EXPRESSION: &str = "expr";

/// The variables of a body that the template declares, unlike the expression.
fn declared_variables(body: &str) -> Vec<String> {
    let mut names = body_variables(body);
    names.retain(|name| name != EXPRESSION_VARIABLE);
    names
}

pub(crate) struct PostfixTemplatesPage {
    store: Option<Entity<LiveTemplateStore>>,
    /// Id of the group whose templates are listed.
    group: &'static str,
    /// The template last selected in each group.
    selections: HashMap<&'static str, String>,
    /// The selected template with every change made to it, if it is one that can be edited.
    draft: Option<PostfixTemplate>,
    key: TemplateField,
    description: TemplateField,
    body: TemplateField,
    variables: Vec<VariableFields>,
    saves: Saves,
    _subscriptions: Vec<Subscription>,
}

impl PostfixTemplatesPage {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let key = TemplateField::single_line("key", window, cx);
        let description = TemplateField::single_line("", window, cx);
        let body = TemplateField::multi_line(window, cx);

        let mut subscriptions = [&key, &description, &body]
            .map(|field| Self::save_when_left(field, window, cx))
            .into_iter()
            .collect::<Vec<_>>();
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

        let mut this = Self {
            store,
            group: POSTFIX_GROUPS.first().map_or("", |group| group.id),
            selections: HashMap::default(),
            draft: None,
            key,
            description,
            body,
            variables: Vec::new(),
            saves: Saves::default(),
            _subscriptions: subscriptions,
        };
        this.refresh(window, cx);
        this
    }

    fn templates(&self, cx: &App) -> Vec<PostfixTemplate> {
        self.store.as_ref().map_or_else(Vec::new, |store| {
            store.read(cx).postfix_templates(self.group)
        })
    }

    fn selected(&self, cx: &App) -> Option<PostfixTemplate> {
        if self.draft.is_some() {
            return self.draft.clone();
        }
        let id = self.selections.get(self.group)?;
        self.templates(cx)
            .into_iter()
            .find(|template| template.id == *id)
    }

    fn load_fields(&mut self, is_forced: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.draft.clone() else {
            self.variables.clear();
            return;
        };
        self.key.load(&draft.key, is_forced, window, cx);
        self.description
            .load(&draft.description, is_forced, window, cx);
        self.body.load(&draft.body, is_forced, window, cx);
        load_variables(
            &mut self.variables,
            declared_variables(&draft.body),
            &draft.variables,
            is_forced,
            window,
            cx,
        );
    }

    /// Makes the draft the selected template as it is in the store, selecting the first one if
    /// there is no such template.
    fn load_draft(&mut self, is_forced: bool, window: &mut Window, cx: &mut Context<Self>) {
        let templates = self.templates(cx);
        let selected = self.selections.get(self.group);
        let template = templates
            .iter()
            .find(|template| Some(&template.id) == selected)
            .or(templates.first());
        let is_other = template.map(|template| &template.id) != selected;
        if let Some(template) = template {
            self.selections.insert(self.group, template.id.clone());
        }
        self.draft = template
            .filter(|template| {
                self.store.as_ref().is_some_and(|store| {
                    let settings = store.read(cx).postfix_settings();
                    settings.templates.contains_key(&template.id)
                })
            })
            .cloned();
        self.load_fields(is_forced || is_other, window, cx);
        cx.notify();
    }

    fn select(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.selections.get(self.group) == Some(&id) {
            return;
        }
        self.save_changes(window, cx);
        self.selections.insert(self.group, id);
        self.load_draft(true, window, cx);
    }

    fn show_group(&mut self, group: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        if self.group == group {
            return;
        }
        self.save_changes(window, cx);
        self.group = group;
        self.load_draft(true, window, cx);
    }

    fn change_settings(
        &mut self,
        change: impl FnOnce(&mut PostfixSettings) + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(store) = self.store.clone() {
            let task = store.update(cx, |store, cx| store.change_postfix_settings(cx, change));
            self.track(task, window, cx);
        }
    }

    fn save(&mut self, template: PostfixTemplate, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(store) = self.store.clone() {
            self.draft = Some(template.clone());
            let task = store.update(cx, |store, cx| store.save_postfix_template(template, cx));
            self.track(task, window, cx);
        }
    }

    fn add_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_changes(window, cx);
        let template = PostfixTemplate {
            id: LiveTemplateStore::new_postfix_template_id(self.group),
            group: self.group.to_string(),
            key: "key".to_string(),
            body: "$EXPR$$END$".to_string(),
            ..PostfixTemplate::default()
        };
        self.selections.insert(self.group, template.id.clone());
        self.draft = Some(template.clone());
        self.load_fields(true, window, cx);
        self.save(template, window, cx);
    }

    fn remove_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(store), Some(draft)) = (self.store.clone(), self.draft.take()) else {
            return;
        };
        self.variables.clear();
        let templates = self.templates(cx);
        let neighbor = templates
            .iter()
            .position(|template| template.id == draft.id)
            .and_then(|index| {
                templates
                    .get(index + 1)
                    .or_else(|| templates.get(index.checked_sub(1)?))
            });
        if let Some(neighbor) = neighbor {
            self.selections.insert(self.group, neighbor.id.clone());
            self.load_draft(true, window, cx);
        }
        let task = store.update(cx, |store, cx| store.remove_postfix_template(draft.id, cx));
        self.track(task, window, cx);
        cx.notify();
    }

    fn set_enabled(
        &mut self,
        id: String,
        is_enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select(id.clone(), window, cx);
        if let Some(store) = self.store.clone() {
            let task = store.update(cx, |store, cx| {
                store.set_postfix_template_enabled(id, is_enabled, cx)
            });
            self.track(task, window, cx);
        }
    }

    fn set_variable_skipped(
        &mut self,
        name: &str,
        is_skipped: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_changes(window, cx);
        if let Some(mut template) = self.draft.clone() {
            let names = declared_variables(&template.body);
            variable_mut(&mut template.variables, &names, name).skip_if_defined = is_skipped;
            self.save(template, window, cx);
        }
    }

    fn render_options(&self, settings: &PostfixSettings, cx: &mut Context<Self>) -> Div {
        let option = |id: &'static str,
                      label: &'static str,
                      is_checked: bool,
                      is_disabled: bool,
                      change: fn(&mut PostfixSettings, bool)| {
            let page = cx.weak_entity();
            let checkbox =
                SettingsCheckbox::new(SharedString::from(format!("{id}-check")), is_checked)
                    .disabled(is_disabled)
                    .on_change(move |is_checked, window, cx| {
                        page.update(cx, |this, cx| {
                            this.change_settings(
                                move |settings| change(settings, is_checked),
                                window,
                                cx,
                            )
                        })
                        .log_err();
                    });
            option_row(id, label, checkbox)
        };
        v_flex()
            .gap_1()
            .child(option(
                "enable-postfix-completion",
                "Enable postfix completion",
                settings.enabled,
                false,
                |settings, is_checked| settings.enabled = is_checked,
            ))
            .child(
                v_flex()
                    .gap_1()
                    .pl(settings_px(24.))
                    .child(option(
                        "show-postfix-in-completion",
                        "Show postfix templates in code completion",
                        settings.show_in_completion,
                        !settings.enabled,
                        |settings, is_checked| settings.show_in_completion = is_checked,
                    ))
                    .child(option(
                        "expand-postfix-with-tab",
                        "Expand templates with Tab",
                        settings.expand_with_tab,
                        !settings.enabled,
                        |settings, is_checked| settings.expand_with_tab = is_checked,
                    )),
            )
            .when(settings.enabled && settings.expand_with_tab, |this| {
                this.child(hint(
                    "Type an expression followed by .key, e.g. user.name.nn or items.for, then \
                     press Tab.",
                ))
            })
    }

    fn render_groups(&self, cx: &mut Context<Self>) -> Div {
        h_flex()
            .gap_1()
            .flex_wrap()
            .children(POSTFIX_GROUPS.iter().map(|group| {
                Button::new(
                    SharedString::from(format!("postfix-group-{}", group.id)),
                    group.title,
                )
                .style(ButtonStyle::Subtle)
                .toggle_state(group.id == self.group)
                .selected_style(ButtonStyle::Tinted(ui::TintColor::Accent))
                .on_click(
                    cx.listener(move |this, _, window, cx| this.show_group(group.id, window, cx)),
                )
            }))
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> Div {
        h_flex()
            .gap_1()
            .child(
                IconButton::new("add-postfix-template", IconName::Plus)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Add Template"))
                    .on_click(cx.listener(|this, _, window, cx| this.add_template(window, cx))),
            )
            .child(
                IconButton::new("remove-postfix-template", IconName::Dash)
                    .icon_size(IconSize::Small)
                    .disabled(self.draft.is_none())
                    .tooltip(Tooltip::text("Remove Template"))
                    .on_click(cx.listener(|this, _, window, cx| this.remove_template(window, cx))),
            )
    }

    fn render_list(&self, settings: &PostfixSettings, cx: &mut Context<Self>) -> Stateful<Div> {
        let selected = self.selections.get(self.group);
        toolbar_list("postfix-template-list", cx).children(self.templates(cx).into_iter().map(
            |template| {
                let is_enabled = !settings.disabled.contains(&template.id);
                let page = cx.weak_entity();
                let checkbox = SettingsCheckbox::new(
                    SharedString::from(format!("enable-{}", template.id)),
                    is_enabled,
                )
                .disabled(!settings.enabled)
                .aria_label(format!("Enable .{}", template.key))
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
                    .toggle_state(selected == Some(&template.id))
                    .start_slot(
                        div()
                            .id(SharedString::from(format!("check-{}", template.id)))
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(checkbox),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .min_w_0()
                            .child(Label::new(format!(".{}", template.key)).color(
                                if is_enabled && settings.enabled {
                                    Color::Default
                                } else {
                                    Color::Disabled
                                },
                            ))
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
            },
        ))
    }

    fn render_editor(&self, draft: &PostfixTemplate, cx: &mut Context<Self>) -> Div {
        let page = cx.weak_entity();
        let statement_checkbox =
            SettingsCheckbox::new("postfix-only-statements", draft.is_statement).on_change(
                move |is_checked, window, cx| {
                    page.update(cx, |this, cx| {
                        this.save_changes(window, cx);
                        if let Some(mut template) = this.draft.clone() {
                            template.is_statement = is_checked;
                            this.save(template, window, cx);
                        }
                    })
                    .log_err();
                },
            );
        let variables = render_variables(
            &self.variables,
            &draft.variables,
            Self::set_variable_skipped,
            cx,
        );
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(
                        div()
                            .w(settings_px(180.))
                            .child(labeled_field("Key", &self.key, cx)),
                    )
                    .child(div().flex_1().child(labeled_field(
                        "Description",
                        &self.description,
                        cx,
                    ))),
            )
            .child(template_text("Template text", &self.body, cx))
            .child(hint(
                "$EXPR$ the expression before the dot, $END$ caret, $NAME$ other variables \
                 (repeated ones are linked).",
            ))
            .child(option_row(
                "postfix-only-statements-option",
                "Only for an expression at the start of a statement",
                statement_checkbox,
            ))
            .when_some(variables, |this, variables| {
                this.child(variables).child(hint(FUNCTIONS_HINT))
            })
    }

    fn render_preview(&self, template: &PostfixTemplate, cx: &App) -> Div {
        let code = |title: &'static str, text: String| {
            v_flex().gap_0p5().child(hint(title)).child(
                div()
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().colors().border_variant)
                    .font_buffer(cx)
                    .text_ui_sm(cx)
                    .child(text),
            )
        };
        let after = template.preview(EXAMPLE_EXPRESSION).map_or_else(
            |error| format!("{error:#}"),
            |expansion| expansion.snippet.text,
        );
        v_flex()
            .gap_2()
            .child(code(
                "Before",
                format!("{EXAMPLE_EXPRESSION}.{}", template.key),
            ))
            .child(code("After", after))
    }
}

impl TemplatePage for PostfixTemplatesPage {
    fn saves(&mut self) -> &mut Saves {
        &mut self.saves
    }

    fn commit(&mut self, cx: &mut App) -> Option<Task<Result<()>>> {
        let store = self.store.clone()?;
        let original = self.draft.clone()?;
        let mut template = original.clone();
        if let Some(key) = self.key.take_change(cx) {
            let key = key.trim();
            if is_postfix_key(key) {
                template.key = key.to_string();
            } else {
                self.key.reject();
            }
        }
        if let Some(description) = self.description.take_change(cx) {
            template.description = description;
        }
        if let Some(body) = self.body.take_change(cx) {
            template.body = body;
        }
        let names = declared_variables(&template.body);
        take_variable_changes(&mut self.variables, &mut template.variables, &names, cx);
        if template == original {
            return None;
        }
        self.draft = Some(template.clone());
        Some(store.update(cx, |store, cx| store.save_postfix_template(template, cx)))
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saves.pending == 0 {
            self.load_draft(false, window, cx);
        }
    }
}

impl Render for PostfixTemplatesPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = v_flex()
            .id("postfix-templates-page")
            .w_full()
            .px(settings_px(16.))
            .gap_2()
            .on_action(
                cx.listener(|this, _: &menu::Confirm, window, cx| this.save_changes(window, cx)),
            );
        let Some(store) = self.store.clone() else {
            return page.child(hint("Postfix templates are not available"));
        };
        let settings = store.read(cx).postfix_settings().clone();
        let load_error = store.read(cx).load_error().cloned();
        let editor = self
            .draft
            .clone()
            .map(|draft| self.render_editor(&draft, cx));
        let preview = self
            .selected(cx)
            .map(|template| self.render_preview(&template, cx));
        page.children(error_banners(load_error, &self.saves))
            .child(self.render_options(&settings, cx))
            .child(self.render_groups(cx))
            .child(self.render_toolbar(cx))
            .child(self.render_list(&settings, cx))
            .children(editor)
            .children(preview)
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
        Entity<PostfixTemplatesPage>,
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
        let (page, cx) = cx.add_window_view(PostfixTemplatesPage::new);
        cx.update(|window, _| window.activate_window());
        let store = cx.update(|_, cx| LiveTemplateStore::try_global(cx).unwrap());
        (page, store, cx)
    }

    fn type_into(
        page: &Entity<PostfixTemplatesPage>,
        field: fn(&PostfixTemplatesPage) -> &TemplateField,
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
    fn test_adding_editing_and_removing(cx: &mut TestAppContext) {
        let (page, store, cx) = set_up(cx);
        page.update_in(cx, |page, window, cx| {
            page.show_group("rust", window, cx);
            assert!(page.draft.is_none(), "built-in templates are not edited");
            assert!(page.selected(cx).is_some());
            page.add_template(window, cx);
        });
        cx.run_until_parked();
        let id = page.read_with(cx, |page, _| page.draft.clone().unwrap().id);
        store.read_with(cx, |store, _| {
            let template = &store.postfix_settings().templates[&id];
            assert_eq!(template.group, "rust");
            assert_eq!(template.key, "key");
            assert_eq!(template.body, "$EXPR$$END$");
        });

        type_into(&page, |page| &page.key, " neu ", cx);
        type_into(&page, |page| &page.body, "$NAME$($EXPR$)$END$", cx);
        type_into(&page, |page| &page.description, "made", cx);
        page.read_with(cx, |page, _| {
            let names = page.variables.iter().map(|variable| &variable.name);
            assert_eq!(names.collect::<Vec<_>>(), ["NAME"]);
        });
        type_into(
            &page,
            |page| &page.variables[0].expression,
            "suggestVariableName()",
            cx,
        );
        // Not a key that can be typed after a dot.
        type_into(&page, |page| &page.key, "a b", cx);
        cx.dispatch_action(menu::Confirm);
        cx.run_until_parked();
        page.update_in(cx, |page, window, cx| {
            page.set_variable_skipped("NAME", true, window, cx)
        });
        cx.run_until_parked();
        store.read_with(cx, |store, _| {
            let template = &store.postfix_settings().templates[&id];
            assert_eq!(template.key, "neu");
            assert_eq!(template.description, "made");
            assert_eq!(template.body, "$NAME$($EXPR$)$END$");
            assert_eq!(template.variables.len(), 1);
            assert_eq!(template.variables[0].expression, "suggestVariableName()");
            assert!(template.variables[0].skip_if_defined);
            assert!(store.postfix_index().has_key("neu"));
        });
        page.read_with(cx, |page, cx| {
            assert_eq!(page.key.editor.read(cx).text(cx), "neu");
        });

        page.update_in(cx, |page, window, cx| page.remove_template(window, cx));
        cx.run_until_parked();
        store.read_with(cx, |store, _| {
            assert!(store.postfix_settings().templates.is_empty());
        });
        page.read_with(cx, |page, cx| {
            let last = page.templates(cx).pop();
            assert!(last.is_some());
            assert_eq!(page.selected(cx), last);
            assert!(page.draft.is_none());
        });
    }

    #[gpui::test]
    fn test_options_and_check_boxes(cx: &mut TestAppContext) {
        let (page, store, cx) = set_up(cx);
        page.update_in(cx, |page, window, cx| {
            page.show_group("rust", window, cx);
            page.set_enabled("rust.not".to_string(), false, window, cx);
        });
        cx.run_until_parked();
        store.read_with(cx, |store, _| {
            assert_eq!(store.postfix_settings().disabled, ["rust.not"]);
            let is_offered = |key: &str| {
                let templates = store.postfix_index().templates("rust");
                templates.iter().any(|template| template.key == key)
            };
            assert!(!is_offered("not"));
            assert!(is_offered("if"));
        });
        page.read_with(cx, |page, cx| {
            assert_eq!(page.selected(cx).unwrap().id, "rust.not");
        });

        page.update_in(cx, |page, window, cx| {
            page.set_enabled("rust.not".to_string(), true, window, cx);
            page.change_settings(|settings| settings.enabled = false, window, cx);
        });
        cx.run_until_parked();
        store.read_with(cx, |store, _| {
            assert!(store.postfix_settings().disabled.is_empty());
            assert!(!store.postfix_index().has_key("if"));
        });
    }
}
