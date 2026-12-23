//! Editor › File and Code Templates.

use std::path::Path;

use anyhow::Result;
use file_icons::FileIcons;
use gpui::{ClickEvent, Context, Entity, Stateful, Subscription, Task, Window, WindowHandle};
use live_templates::{
    FileTemplate, FileTemplateKind, FileTemplateStore, NameStyle, TemplateFragment, TemplateScheme,
};
use ui::{ListItem, ListItemSpacing, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::MultiWorkspace;

use super::template_fields::{
    Saves, TemplateField, TemplatePage, error_banners, hint, labeled_field, template_text,
    toolbar_list,
};
use crate::components::{SettingsCheckbox, settings_px};

const NEW_INCLUDE: &str = "New Include";

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum TemplateTab {
    #[default]
    Files,
    Includes,
    Code,
}

pub(crate) struct FileTemplatesPage {
    store: Option<Entity<FileTemplateStore>>,
    original_window: Option<WindowHandle<MultiWorkspace>>,
    tab: TemplateTab,
    selected_template: Option<String>,
    /// The selected file template with every change made to it, including ones still being saved.
    draft: Option<FileTemplate>,
    selected_kind: usize,
    selected_include: Option<String>,
    selected_code: Option<String>,
    /// The project the fields were loaded for. Their edits are saved there, even if another
    /// project has become active since.
    fields_root: Option<String>,
    name: TemplateField,
    extension: TemplateField,
    kind_label: TemplateField,
    include_name: TemplateField,
    body: TemplateField,
    saves: Saves,
    _subscriptions: Vec<Subscription>,
}

impl FileTemplatesPage {
    pub(crate) fn new(
        original_window: Option<WindowHandle<MultiWorkspace>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = TemplateField::single_line("", window, cx);
        let extension = TemplateField::single_line("none", window, cx);
        let kind_label = TemplateField::single_line("", window, cx);
        let include_name = TemplateField::single_line("", window, cx);
        let body = TemplateField::multi_line(window, cx);

        let mut subscriptions = [&name, &extension, &kind_label, &include_name, &body]
            .map(|field| Self::save_when_left(field, window, cx))
            .into_iter()
            .collect::<Vec<_>>();
        subscriptions.push(cx.on_release(|this, cx| {
            if let Some(task) = this.commit(cx) {
                task.detach_and_log_err(cx);
            }
        }));
        let store = FileTemplateStore::try_global(cx);
        if let Some(store) = &store {
            subscriptions.push(cx.observe_in(store, window, |this, _, window, cx| {
                this.refresh(window, cx);
                cx.notify();
            }));
        }

        Self {
            store,
            original_window,
            tab: TemplateTab::default(),
            selected_template: None,
            draft: None,
            selected_kind: 0,
            selected_include: None,
            selected_code: None,
            fields_root: None,
            name,
            extension,
            kind_label,
            include_name,
            body,
            saves: Saves::default(),
            _subscriptions: subscriptions,
        }
    }

    /// The folder of the project the settings window was opened for, which the Project scheme
    /// belongs to.
    fn project_root(&self, cx: &App) -> Option<String> {
        let multi_workspace = self.original_window?.read(cx).ok()?;
        let project = multi_workspace.workspace().read(cx).project().clone();
        let worktree = project.read(cx).visible_worktrees(cx).next()?;
        Some(worktree.read(cx).abs_path().to_string_lossy().into_owned())
    }

    fn includes(&self, cx: &App) -> Vec<TemplateFragment> {
        let root = self.project_root(cx);
        self.store
            .as_ref()
            .map(|store| store.read(cx).includes(root.as_deref()))
            .unwrap_or_default()
    }

    fn code_templates(&self, cx: &App) -> Vec<TemplateFragment> {
        let root = self.project_root(cx);
        self.store
            .as_ref()
            .map(|store| store.read(cx).code_templates(root.as_deref()))
            .unwrap_or_default()
    }

    fn kind(&self) -> Option<&FileTemplateKind> {
        let draft = self.draft.as_ref()?;
        draft
            .kinds
            .get(self.selected_kind)
            .or_else(|| draft.kinds.first())
    }

    fn load_fields(&mut self, is_forced: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.fields_root = self.project_root(cx);
        match self.tab {
            TemplateTab::Files => {
                let Some(draft) = self.draft.clone() else {
                    return;
                };
                self.selected_kind = self.selected_kind.min(draft.kinds.len().saturating_sub(1));
                let (label, body) = self
                    .kind()
                    .map(|kind| (kind.label.clone(), kind.body.clone()))
                    .unwrap_or_default();
                self.name.load(&draft.name, is_forced, window, cx);
                self.extension.load(&draft.extension, is_forced, window, cx);
                self.kind_label.load(&label, is_forced, window, cx);
                self.body.load(&body, is_forced, window, cx);
            }
            TemplateTab::Includes => {
                let includes = self.includes(cx);
                let include = self
                    .selected_include
                    .as_ref()
                    .and_then(|name| includes.iter().find(|include| include.name == *name));
                let Some(include) = include else {
                    self.selected_include = None;
                    return;
                };
                self.include_name.load(&include.name, is_forced, window, cx);
                self.body.load(&include.body, is_forced, window, cx);
                let is_builtin = self
                    .store
                    .as_ref()
                    .is_some_and(|store| store.read(cx).is_builtin_include(&include.name));
                self.include_name
                    .editor
                    .update(cx, |editor, _| editor.set_read_only(is_builtin));
            }
            TemplateTab::Code => {
                let code_templates = self.code_templates(cx);
                let Some(template) = self.selected_code.as_ref().and_then(|name| {
                    code_templates
                        .iter()
                        .find(|template| template.name == *name)
                }) else {
                    self.selected_code = None;
                    return;
                };
                self.body.load(&template.body, is_forced, window, cx);
            }
        }
    }

    fn show_tab(&mut self, tab: TemplateTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.save_changes(window, cx);
        self.tab = tab;
        self.load_fields(true, window, cx);
        cx.notify();
    }

    fn select_template(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_template.as_ref() == Some(&id) {
            return;
        }
        self.save_changes(window, cx);
        let root = self.project_root(cx);
        self.draft = self
            .store
            .as_ref()
            .and_then(|store| store.read(cx).template(root.as_deref(), &id));
        self.selected_template = Some(id);
        self.selected_kind = 0;
        self.load_fields(true, window, cx);
        cx.notify();
    }

    fn select_kind(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.save_changes(window, cx);
        self.selected_kind = index;
        self.load_fields(true, window, cx);
        cx.notify();
    }

    fn select_fragment(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.save_changes(window, cx);
        match self.tab {
            TemplateTab::Includes => self.selected_include = Some(name),
            TemplateTab::Code => self.selected_code = Some(name),
            TemplateTab::Files => return,
        }
        self.load_fields(true, window, cx);
        cx.notify();
    }

    fn save_template(
        &mut self,
        template: FileTemplate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = self.store.clone() else {
            return;
        };
        if self.selected_template.as_ref() == Some(&template.id) {
            self.draft = Some(template.clone());
        }
        let root = self.project_root(cx);
        let task = store.update(cx, |store, cx| {
            store.save_template(root, None, template, cx)
        });
        self.track(task, window, cx);
    }

    /// Applies `change` to the selected file template, after the edits of the fields.
    fn change_template(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut FileTemplate),
    ) {
        self.save_changes(window, cx);
        if let Some(mut template) = self.draft.clone() {
            change(&mut template);
            self.save_template(template, window, cx);
            self.load_fields(false, window, cx);
        }
    }

    fn add_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_changes(window, cx);
        let template = FileTemplate {
            id: FileTemplateStore::new_template_id(),
            name: "New Template".to_string(),
            extension: "txt".to_string(),
            enabled: true,
            kinds: vec![FileTemplateKind {
                id: "default".to_string(),
                label: "Default".to_string(),
                body: "$END$\n".to_string(),
                ..FileTemplateKind::default()
            }],
            ..FileTemplate::default()
        };
        self.selected_template = Some(template.id.clone());
        self.draft = Some(template.clone());
        self.selected_kind = 0;
        self.load_fields(true, window, cx);
        self.save_template(template, window, cx);
    }

    fn remove_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(store), Some(id)) = (self.store.clone(), self.selected_template.take()) else {
            return;
        };
        self.draft = None;
        let root = self.project_root(cx);
        let task = store.update(cx, |store, cx| store.remove_template(root, id, cx));
        self.track(task, window, cx);
        cx.notify();
    }

    fn add_include(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = self.store.clone() else {
            return;
        };
        self.save_changes(window, cx);
        let includes = self.includes(cx);
        let is_taken = |name: &str| includes.iter().any(|include| include.name == name);
        let name = std::iter::once(NEW_INCLUDE.to_string())
            .chain((2..).map(|number| format!("{NEW_INCLUDE} {number}")))
            .find(|name| !is_taken(name))
            .unwrap_or_else(|| NEW_INCLUDE.to_string());
        let include = TemplateFragment {
            name: name.clone(),
            ..TemplateFragment::default()
        };
        self.selected_include = Some(name);
        let root = self.project_root(cx);
        let task = store.update(cx, |store, cx| store.save_include(root, None, include, cx));
        self.track(task, window, cx);
    }

    fn remove_include(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(store), Some(name)) = (self.store.clone(), self.selected_include.take()) else {
            return;
        };
        let root = self.project_root(cx);
        let task = store.update(cx, |store, cx| store.remove_include(root, name, cx));
        self.track(task, window, cx);
        cx.notify();
    }

    /// Restores the built-in version of what is selected.
    fn restore_default(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = self.store.clone() else {
            return;
        };
        let root = self.project_root(cx);
        let tab = self.tab;
        let selected = match tab {
            TemplateTab::Files => self.selected_template.clone(),
            TemplateTab::Includes => self.selected_include.clone(),
            TemplateTab::Code => self.selected_code.clone(),
        };
        let Some(selected) = selected else {
            return;
        };
        let task = store.update(cx, |store, cx| match tab {
            TemplateTab::Files => store.reset_template(root, selected.clone(), cx),
            TemplateTab::Includes => store.reset_include(root, selected.clone(), cx),
            TemplateTab::Code => store.reset_code_template(root, selected.clone(), cx),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                this.saves.error = result.err().map(|error| format!("{error:#}").into());
                // Edits made meanwhile are dropped, as they were to what is being replaced.
                if this.tab == TemplateTab::Files {
                    let root = this.project_root(cx);
                    this.draft = this
                        .store
                        .as_ref()
                        .and_then(|store| store.read(cx).template(root.as_deref(), &selected));
                }
                this.load_fields(true, window, cx);
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    fn set_scheme(&mut self, scheme: TemplateScheme, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(store), Some(root)) = (self.store.clone(), self.project_root(cx)) else {
            return;
        };
        self.save_changes(window, cx);
        // The selections may name something the other scheme does not have.
        self.selected_template = None;
        self.selected_include = None;
        self.selected_code = None;
        self.draft = None;
        let task = store.update(cx, |store, cx| store.set_scheme(root, scheme, cx));
        self.track(task, window, cx);
        cx.notify();
    }

    fn render_choices<Value: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        choices: &[(Value, &'static str)],
        selected: Value,
        is_disabled: bool,
        cx: &mut Context<Self>,
        choose: fn(&mut Self, Value, &mut Window, &mut Context<Self>),
    ) -> Div {
        h_flex()
            .gap_1()
            .children(choices.iter().enumerate().map(|(index, &(value, label))| {
                Button::new((id, index), label)
                    .style(ButtonStyle::Subtle)
                    .toggle_state(value == selected)
                    .selected_style(ButtonStyle::Tinted(ui::TintColor::Accent))
                    .disabled(is_disabled)
                    .on_click(
                        cx.listener(move |this, _, window, cx| choose(this, value, window, cx)),
                    )
            }))
    }

    fn render_list_buttons(
        &self,
        can_remove: bool,
        cx: &mut Context<Self>,
        add: fn(&mut Self, &mut Window, &mut Context<Self>),
        remove: fn(&mut Self, &mut Window, &mut Context<Self>),
    ) -> Div {
        h_flex()
            .gap_1()
            .child(
                IconButton::new("add-file-template", IconName::Plus)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Add"))
                    .on_click(cx.listener(move |this, _, window, cx| add(this, window, cx))),
            )
            .child(
                IconButton::new("remove-file-template", IconName::Dash)
                    .icon_size(IconSize::Small)
                    .disabled(!can_remove)
                    .tooltip(Tooltip::text("Remove"))
                    .on_click(cx.listener(move |this, _, window, cx| remove(this, window, cx))),
            )
    }

    fn render_template_list(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let root = self.project_root(cx);
        let Some(store) = self.store.clone() else {
            return toolbar_list("file-template-list", cx);
        };
        let templates = store.read(cx).templates(root.as_deref());
        let mut list = toolbar_list("file-template-list", cx);
        for template in templates {
            let color = if !template.enabled {
                Color::Disabled
            } else if store
                .read(cx)
                .is_modified_template(root.as_deref(), &template.id)
            {
                Color::Modified
            } else {
                Color::Default
            };
            let sample = template.sample_file_name(template.kinds.first());
            let icon = FileIcons::get_icon(Path::new(&sample), cx);
            let page = cx.weak_entity();
            let checkbox = SettingsCheckbox::new(
                SharedString::from(format!("enable-{}", template.id)),
                template.enabled,
            )
            .aria_label(format!("Enable {}", template.name))
            .on_change({
                let id = template.id.clone();
                move |is_checked, window, cx| {
                    page.update(cx, |this, cx| {
                        this.select_template(id.clone(), window, cx);
                        this.change_template(window, cx, |template| template.enabled = is_checked);
                    })
                    .log_err();
                }
            });
            let id = template.id.clone();
            list = list.child(
                ListItem::new(SharedString::from(template.id.clone()))
                    .spacing(ListItemSpacing::Sparse)
                    .toggle_state(self.selected_template.as_ref() == Some(&template.id))
                    .start_slot(
                        h_flex()
                            .gap_1p5()
                            .child(
                                div()
                                    .id(SharedString::from(format!("check-{}", template.id)))
                                    .on_click(|_, _, cx| cx.stop_propagation())
                                    .child(checkbox),
                            )
                            .children(icon.map(|icon| {
                                Icon::from_path(icon)
                                    .size(IconSize::Small)
                                    .color(Color::Muted)
                            })),
                    )
                    .child(Label::new(template.name).color(color).truncate())
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.select_template(id.clone(), window, cx)
                    })),
            );
        }
        list
    }

    fn render_fragment_list(
        &self,
        fragments: Vec<TemplateFragment>,
        selected: Option<&String>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let root = self.project_root(cx);
        let mut list = toolbar_list("file-fragment-list", cx);
        for fragment in fragments {
            let is_modified = self.store.as_ref().is_some_and(|store| {
                let store = store.read(cx);
                match self.tab {
                    TemplateTab::Includes => {
                        store.is_modified_include(root.as_deref(), &fragment.name)
                    }
                    TemplateTab::Code => {
                        store.is_modified_code_template(root.as_deref(), &fragment.name)
                    }
                    TemplateTab::Files => false,
                }
            });
            let name = fragment.name.clone();
            list = list.child(
                ListItem::new(SharedString::from(format!("fragment-{}", fragment.name)))
                    .spacing(ListItemSpacing::Sparse)
                    .toggle_state(selected == Some(&fragment.name))
                    .child(Label::new(fragment.name).color(if is_modified {
                        Color::Modified
                    } else {
                        Color::Default
                    }))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.select_fragment(name.clone(), window, cx)
                    })),
            );
        }
        list
    }

    fn restore_button(&self, cx: &mut Context<Self>) -> Div {
        h_flex().child(
            Button::new("restore-file-template", "Restore Default")
                .style(ButtonStyle::Outlined)
                .on_click(cx.listener(|this, _, window, cx| this.restore_default(window, cx))),
        )
    }

    fn render_template_editor(&self, cx: &mut Context<Self>) -> Div {
        let (Some(draft), Some(store)) = (&self.draft, &self.store) else {
            return v_flex().child(hint("Select a template to edit it"));
        };
        let root = self.project_root(cx);
        let is_modified = store
            .read(cx)
            .is_modified_template(root.as_deref(), &draft.id);
        let name_styles = self.render_choices(
            "name-style",
            &[
                (NameStyle::AsIs, "As typed"),
                (NameStyle::Snake, "snake_case"),
                (NameStyle::Pascal, "PascalCase"),
                (NameStyle::Kebab, "kebab-case"),
            ],
            draft.name_style,
            false,
            cx,
            |this, style, window, cx| {
                this.change_template(window, cx, |template| template.name_style = style)
            },
        );
        let kind_count = draft.kinds.len();
        let selected_kind = self.selected_kind;
        let kinds = h_flex()
            .flex_wrap()
            .gap_1()
            .children(draft.kinds.iter().enumerate().map(|(index, kind)| {
                Button::new(("file-template-kind", index), kind.label.clone())
                    .style(ButtonStyle::Subtle)
                    .toggle_state(index == selected_kind)
                    .selected_style(ButtonStyle::Tinted(ui::TintColor::Accent))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.select_kind(index, window, cx)),
                    )
            }))
            .child(
                IconButton::new("add-kind", IconName::Plus)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Add Kind"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.change_template(window, cx, |template| {
                            template.kinds.push(FileTemplateKind {
                                id: FileTemplateStore::new_kind_id(),
                                label: "New kind".to_string(),
                                body: "$END$\n".to_string(),
                                ..FileTemplateKind::default()
                            })
                        });
                        this.select_kind(kind_count, window, cx);
                    })),
            )
            .child(
                IconButton::new("remove-kind", IconName::Dash)
                    .icon_size(IconSize::Small)
                    .disabled(kind_count < 2)
                    .tooltip(Tooltip::text("Remove Kind"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.save_changes(window, cx);
                        this.selected_kind = 0;
                        this.change_template(window, cx, |template| {
                            if selected_kind < template.kinds.len() && template.kinds.len() > 1 {
                                template.kinds.remove(selected_kind);
                            }
                        });
                        this.load_fields(true, window, cx);
                    })),
            );
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(div().flex_1().child(labeled_field("Name", &self.name, cx)))
                    .child(div().w(settings_px(140.)).child(labeled_field(
                        "Extension",
                        &self.extension,
                        cx,
                    ))),
            )
            .child(
                v_flex()
                    .gap_0p5()
                    .child(hint("File name"))
                    .child(name_styles),
            )
            .child(v_flex().gap_0p5().child(hint("Kinds")).child(kinds))
            .child(labeled_field("Kind label", &self.kind_label, cx))
            .child(template_text("Template body", &self.body, cx))
            .child(hint(
                "Variables: $NAME$ $PACKAGE$ $FILE_NAME$ $PROJECT_NAME$ $USER$ $DATE$ $TIME$ \
                 $YEAR$ (or ${NAME}…); $END$ places the caret. A line with $PACKAGE$ is omitted \
                 (with one following blank line) when there is no package. #parse(\"File Header\") \
                 inserts a template from the Includes or Code tab.",
            ))
            .when(is_modified, |this| this.child(self.restore_button(cx)))
    }

    fn render_fragment_editor(&self, cx: &mut Context<Self>) -> Div {
        let Some(store) = self.store.clone() else {
            return v_flex();
        };
        let root = self.project_root(cx);
        match self.tab {
            TemplateTab::Includes => {
                let Some(name) = &self.selected_include else {
                    return v_flex().child(hint("Select a template to edit it"));
                };
                let is_restorable = store.read(cx).is_modified_include(root.as_deref(), name);
                v_flex()
                    .gap_2()
                    .child(labeled_field("Name", &self.include_name, cx))
                    .child(template_text("Include body", &self.body, cx))
                    .child(hint(format!(
                        "File templates insert this with #parse(\"{name}\"), indented like the \
                         directive; a directive line whose include is empty is dropped. The file \
                         template variables apply."
                    )))
                    .when(is_restorable, |this| this.child(self.restore_button(cx)))
            }
            TemplateTab::Code => {
                let Some(name) = self.selected_code.clone() else {
                    return v_flex().child(hint("Select a template to edit it"));
                };
                let is_restorable = store
                    .read(cx)
                    .is_modified_code_template(root.as_deref(), &name);
                let description = self
                    .code_templates(cx)
                    .into_iter()
                    .find(|template| template.name == name)
                    .map(|template| template.description)
                    .filter(|description| !description.is_empty());
                v_flex()
                    .gap_2()
                    .children(description.map(|description| hint(format!("Used by {description}"))))
                    .child(template_text("Code template body", &self.body, cx))
                    .child(hint(format!(
                        "Inserted where a file template says #parse(\"{name}\")."
                    )))
                    .when(is_restorable, |this| this.child(self.restore_button(cx)))
            }
            TemplateTab::Files => v_flex(),
        }
    }
}

impl TemplatePage for FileTemplatesPage {
    fn saves(&mut self) -> &mut Saves {
        &mut self.saves
    }

    fn commit(&mut self, cx: &mut App) -> Option<Task<Result<()>>> {
        let store = self.store.clone()?;
        let root = self.fields_root.clone();
        match self.tab {
            TemplateTab::Files => {
                let original = self.draft.clone()?;
                let mut template = original.clone();
                if let Some(name) = self.name.take_change(cx) {
                    match name.trim() {
                        "" => self.name.reject(),
                        name => template.name = name.to_string(),
                    }
                }
                if let Some(extension) = self.extension.take_change(cx) {
                    template.extension = extension.trim().trim_start_matches('.').to_string();
                }
                let index = if self.selected_kind < template.kinds.len() {
                    self.selected_kind
                } else {
                    0
                };
                let label = self.kind_label.take_change(cx);
                let body = self.body.take_change(cx);
                if let Some(kind) = template.kinds.get_mut(index) {
                    if let Some(label) = label {
                        kind.label = label;
                    }
                    if let Some(body) = body {
                        kind.body = body;
                    }
                }
                if template == original {
                    return None;
                }
                self.draft = Some(template.clone());
                Some(store.update(cx, |store, cx| {
                    store.save_template(root, None, template, cx)
                }))
            }
            TemplateTab::Includes => {
                let previous_name = self.selected_include.clone()?;
                let new_name = self.include_name.take_change(cx);
                let new_body = self.body.take_change(cx);
                let includes = store.read(cx).includes(root.as_deref());
                let original = includes
                    .iter()
                    .find(|include| include.name == previous_name);
                let mut include = original.cloned().unwrap_or_else(|| TemplateFragment {
                    name: previous_name.clone(),
                    ..TemplateFragment::default()
                });
                let mut is_changed = false;
                if let Some(name) = new_name {
                    let name = name.trim();
                    let is_taken = includes.iter().any(|include| include.name == name);
                    if name.is_empty()
                        || is_taken
                        || store.read(cx).is_builtin_include(&previous_name)
                    {
                        self.include_name.reject();
                    } else {
                        include.name = name.to_string();
                        is_changed = true;
                    }
                }
                if let Some(body) = new_body {
                    include.body = body;
                    is_changed = true;
                }
                if !is_changed {
                    return None;
                }
                self.selected_include = Some(include.name.clone());
                Some(store.update(cx, |store, cx| {
                    store.save_include(root, Some(previous_name), include, cx)
                }))
            }
            TemplateTab::Code => {
                let name = self.selected_code.clone()?;
                let body = self.body.take_change(cx)?;
                Some(store.update(cx, |store, cx| {
                    store.save_code_template(root, name, body, cx)
                }))
            }
        }
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = self.store.clone() else {
            return;
        };
        if self.saves.pending > 0 {
            return;
        }
        if self.tab == TemplateTab::Files {
            let root = self.project_root(cx);
            self.draft = self
                .selected_template
                .as_ref()
                .and_then(|id| store.read(cx).template(root.as_deref(), id));
            if self.draft.is_none() {
                self.selected_template = None;
            }
        }
        self.load_fields(false, window, cx);
    }
}

/// Makes the list as tall as the editor beside it. The list is taken out of the flow so that a
/// long one scrolls instead of making the page taller.
fn fill_column(list: Stateful<Div>) -> Div {
    div()
        .relative()
        .flex_1()
        .min_h(settings_px(280.))
        .debug_selector(|| "file-template-list-area".into())
        .child(
            list.absolute()
                .inset_0()
                .h_full()
                .debug_selector(|| "file-template-list".into()),
        )
}

impl Render for FileTemplatesPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = v_flex()
            .id("file-templates-page")
            .w_full()
            .px(settings_px(16.))
            .gap_2()
            .on_action(
                cx.listener(|this, _: &menu::Confirm, window, cx| this.save_changes(window, cx)),
            );
        let Some(store) = self.store.clone() else {
            return page.child(hint("File templates are not available"));
        };
        let load_error = store.read(cx).load_error().cloned();
        let root = self.project_root(cx);
        let scheme = store.read(cx).scheme(root.as_deref());
        let schemes = self.render_choices(
            "template-scheme",
            &[
                (TemplateScheme::Default, "Default"),
                (TemplateScheme::Project, "Project"),
            ],
            scheme,
            root.is_none(),
            cx,
            Self::set_scheme,
        );
        let tabs = self.render_choices(
            "template-tab",
            &[
                (TemplateTab::Files, "Files"),
                (TemplateTab::Includes, "Includes"),
                (TemplateTab::Code, "Code"),
            ],
            self.tab,
            false,
            cx,
            Self::show_tab,
        );
        let (list, editor) =
            match self.tab {
                TemplateTab::Files => {
                    let buttons = self.render_list_buttons(
                        self.draft.is_some(),
                        cx,
                        Self::add_template,
                        Self::remove_template,
                    );
                    let list = v_flex()
                        .gap_1()
                        .child(buttons)
                        .child(fill_column(self.render_template_list(cx)));
                    (list, self.render_template_editor(cx))
                }
                TemplateTab::Includes => {
                    let buttons = self.render_list_buttons(
                        self.selected_include.is_some(),
                        cx,
                        Self::add_include,
                        Self::remove_include,
                    );
                    let includes = self.includes(cx);
                    let list = v_flex().gap_1().child(buttons).child(fill_column(
                        self.render_fragment_list(includes, self.selected_include.as_ref(), cx),
                    ));
                    (list, self.render_fragment_editor(cx))
                }
                TemplateTab::Code => {
                    let code_templates = self.code_templates(cx);
                    let list = v_flex().child(fill_column(self.render_fragment_list(
                        code_templates,
                        self.selected_code.as_ref(),
                        cx,
                    )));
                    (list, self.render_fragment_editor(cx))
                }
            };
        page.children(error_banners(load_error, &self.saves))
            .child(
                h_flex()
                    .gap_2()
                    .child(Label::new("Scheme"))
                    .child(schemes)
                    .when(scheme == TemplateScheme::Project, |this| {
                        this.child(hint("Templates of this project only"))
                    }),
            )
            .child(tabs)
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_stretch()
                    .child(list.flex_none().w(settings_px(200.)))
                    .child(
                        editor
                            .flex_1()
                            .min_w_0()
                            .debug_selector(|| "file-template-editor".into()),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::{Focusable as _, TestAppContext, VisualTestContext};
    use project::Project;
    use serde_json::json;
    use workspace::AppState;

    async fn set_up(
        cx: &mut TestAppContext,
    ) -> (
        Entity<FileTemplatesPage>,
        Entity<FileTemplateStore>,
        &mut VisualTestContext,
    ) {
        let fs = FakeFs::new(cx.executor());
        cx.update(|cx| {
            AppState::test(cx);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            menu::init();
            live_templates::init(fs.clone(), cx);
        });
        fs.insert_tree("/root", json!({})).await;
        let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
        let original_window =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        cx.run_until_parked();
        let (page, cx) = cx.add_window_view(|window, cx| {
            FileTemplatesPage::new(Some(original_window), window, cx)
        });
        cx.update(|window, _| window.activate_window());
        let store = cx.update(|_, cx| FileTemplateStore::try_global(cx).unwrap());
        (page, store, cx)
    }

    fn type_into(
        page: &Entity<FileTemplatesPage>,
        field: fn(&FileTemplatesPage) -> &TemplateField,
        text: &str,
        cx: &mut VisualTestContext,
    ) {
        page.update_in(cx, |page, window, cx| {
            let editor = field(page).editor.clone();
            window.focus(&editor.focus_handle(cx), cx);
            editor.update(cx, |editor, cx| editor.set_text(text, window, cx));
        });
        cx.run_until_parked();
        cx.dispatch_action(menu::Confirm);
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn test_editing_file_templates(cx: &mut TestAppContext) {
        let (page, store, cx) = set_up(cx).await;

        page.update_in(cx, |page, window, cx| page.add_template(window, cx));
        cx.run_until_parked();
        let id = page.read_with(cx, |page, _| page.selected_template.clone().unwrap());
        type_into(&page, |page| &page.name, "Component", cx);
        type_into(&page, |page| &page.extension, ".tsx", cx);
        type_into(&page, |page| &page.kind_label, "Function", cx);
        store.read_with(cx, |store, _| {
            let template = store.template(None, &id).unwrap();
            assert_eq!(template.name, "Component");
            assert_eq!(template.extension, "tsx");
            assert_eq!(template.kinds[0].label, "Function");
        });

        page.update_in(cx, |page, window, cx| {
            page.change_template(window, cx, |template| {
                template.kinds.push(FileTemplateKind {
                    id: "second".to_string(),
                    label: "Second".to_string(),
                    ..FileTemplateKind::default()
                })
            });
            page.select_kind(1, window, cx);
        });
        cx.run_until_parked();
        // The body keeps its line break: Enter is not a save here.
        type_into(&page, |page| &page.body, "second $END$", cx);
        page.update_in(cx, |page, window, cx| page.select_kind(0, window, cx));
        cx.run_until_parked();
        store.read_with(cx, |store, _| {
            let template = store.template(None, &id).unwrap();
            assert_eq!(template.kinds[0].body, "$END$\n");
            assert!(template.kinds[1].body.contains("second $END$"));
        });

        page.update_in(cx, |page, window, cx| page.remove_template(window, cx));
        cx.run_until_parked();
        store.read_with(cx, |store, _| assert!(store.template(None, &id).is_none()));
    }

    #[gpui::test]
    async fn test_template_list_is_as_tall_as_the_editor(cx: &mut TestAppContext) {
        let (page, _store, cx) = set_up(cx).await;
        for _ in 0..30 {
            page.update_in(cx, |page, window, cx| page.add_template(window, cx));
            cx.run_until_parked();
        }

        let editor = cx.debug_bounds("file-template-editor").unwrap();
        let area = cx.debug_bounds("file-template-list-area").unwrap();
        let list = cx.debug_bounds("file-template-list").unwrap();
        assert_eq!(list, area);
        assert_eq!(area.bottom(), editor.bottom());
        assert!(
            area.size.height
                >= cx.update(|window, _| { settings_px(280.).to_pixels(window.rem_size()) })
        );
    }

    #[gpui::test]
    async fn test_includes_code_templates_and_the_project_scheme(cx: &mut TestAppContext) {
        let (page, store, cx) = set_up(cx).await;

        page.update_in(cx, |page, window, cx| {
            page.show_tab(TemplateTab::Includes, window, cx);
            page.add_include(window, cx);
        });
        cx.run_until_parked();
        type_into(&page, |page| &page.include_name, "Licence", cx);
        type_into(&page, |page| &page.include_name, "File Header", cx);
        page.read_with(cx, |page, cx| {
            assert_eq!(page.include_name.editor.read(cx).text(cx), "Licence");
        });
        store.read_with(cx, |store, _| {
            let names = store
                .includes(None)
                .into_iter()
                .map(|include| include.name)
                .collect::<Vec<_>>();
            assert_eq!(names, ["File Header", "Licence"]);
        });

        let code_name = store.read_with(cx, |store, _| store.code_templates(None)[0].name.clone());
        page.update_in(cx, |page, window, cx| {
            page.show_tab(TemplateTab::Code, window, cx);
            page.select_fragment(code_name.clone(), window, cx);
        });
        type_into(&page, |page| &page.body, "changed", cx);
        type_into(&page, |page| &page.include_name, "", cx);
        store.read_with(cx, |store, _| {
            assert!(store.is_modified_code_template(None, &code_name));
        });
        page.update_in(cx, |page, window, cx| page.restore_default(window, cx));
        cx.run_until_parked();
        store.read_with(cx, |store, _| {
            assert!(!store.is_modified_code_template(None, &code_name));
        });

        page.update_in(cx, |page, window, cx| {
            page.set_scheme(TemplateScheme::Project, window, cx)
        });
        cx.run_until_parked();
        let root = page.read_with(cx, |page, cx| page.project_root(cx).unwrap());
        assert_eq!(root, "/root");
        store.read_with(cx, |store, _| {
            assert_eq!(store.scheme(Some(&root)), TemplateScheme::Project);
            assert_eq!(store.scheme(None), TemplateScheme::Default);
        });
    }
}
