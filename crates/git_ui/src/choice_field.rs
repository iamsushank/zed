//! A field of a dialog whose value is chosen from a list that typing filters.

use editor::{Editor, EditorEvent};
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, ScrollStrategy, SharedString,
    Subscription, UniformListScrollHandle, Window, deferred, uniform_list,
};
use ui::{prelude::*, spec_rems};
use zed_actions::editor::{MoveDown, MoveUp};

const ROW_HEIGHT: f32 = 24.;
const VISIBLE_ROWS: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Choice {
    pub value: SharedString,
    pub label: SharedString,
    pub detail: Option<SharedString>,
}

impl Choice {
    pub fn new(value: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            detail: None,
        }
    }

    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

/// The user chose another value.
pub(crate) struct ChoiceMade;

pub(crate) struct ChoiceField {
    editor: Entity<Editor>,
    choices: Vec<Choice>,
    value: Option<SharedString>,
    /// Whether what is typed is a value of its own, such as a commit hash.
    accepts_typed: bool,
    is_open: bool,
    query: String,
    highlighted: usize,
    scroll_handle: UniformListScrollHandle,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<ChoiceMade> for ChoiceField {}

impl ChoiceField {
    pub fn new(placeholder: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(placeholder, window, cx);
            editor
        });
        let edits = cx.subscribe_in(&editor, window, |this, editor, event, _, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                let text = editor.read(cx).text(cx);
                // Showing the value edits the buffer as well.
                if text != this.shown_text().as_ref() {
                    this.query = text;
                    this.is_open = true;
                    this.highlighted = 0;
                    cx.notify();
                }
            }
        });
        let focus_handle = editor.focus_handle(cx);
        let blur = cx.on_blur(&focus_handle, window, |this, window, cx| {
            if this.is_open {
                if this.accepts_typed && !this.query.trim().is_empty() {
                    this.choose(this.typed_value(), window, cx);
                } else {
                    this.close(window, cx);
                }
            }
        });
        Self {
            editor,
            choices: Vec::new(),
            value: None,
            accepts_typed: false,
            is_open: false,
            query: String::new(),
            highlighted: 0,
            scroll_handle: UniformListScrollHandle::new(),
            _subscriptions: [edits, blur],
        }
    }

    pub fn accepting_typed(mut self) -> Self {
        self.accepts_typed = true;
        self
    }

    pub fn value(&self) -> Option<&SharedString> {
        self.value.as_ref()
    }

    pub fn label(&self) -> Option<SharedString> {
        self.value.is_some().then(|| self.shown_text())
    }

    pub fn set_choices(
        &mut self,
        choices: Vec<Choice>,
        value: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choices = choices;
        self.set_value(value, window, cx);
    }

    pub fn set_value(
        &mut self,
        value: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.value = value;
        self.close(window, cx);
    }

    fn shown_text(&self) -> SharedString {
        let Some(value) = &self.value else {
            return SharedString::default();
        };
        self.choices
            .iter()
            .find(|choice| &choice.value == value)
            .map_or_else(|| value.clone(), |choice| choice.label.clone())
    }

    fn typed_value(&self) -> SharedString {
        let typed = self.query.trim();
        self.choices
            .iter()
            .find(|choice| choice.label.as_ref() == typed)
            .map_or_else(
                || SharedString::from(typed.to_string()),
                |choice| choice.value.clone(),
            )
    }

    fn matches(&self) -> Vec<Choice> {
        let query = self.query.trim().to_lowercase();
        let mut matches = self
            .choices
            .iter()
            .filter(|choice| choice.label.to_lowercase().contains(&query))
            .cloned()
            .collect::<Vec<_>>();
        let typed = self.query.trim();
        if self.accepts_typed
            && !typed.is_empty()
            && !self
                .choices
                .iter()
                .any(|choice| choice.label.as_ref() == typed)
        {
            matches.push(Choice::new(typed.to_string(), typed.to_string()));
        }
        matches
    }

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_open {
            return;
        }
        self.is_open = true;
        self.query.clear();
        self.highlighted = self
            .choices
            .iter()
            .position(|choice| Some(&choice.value) == self.value.as_ref())
            .unwrap_or(0);
        self.scroll_handle
            .scroll_to_item(self.highlighted, ScrollStrategy::Center);
        self.editor.update(cx, |editor, cx| {
            editor.select_all(&Default::default(), window, cx)
        });
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_open = false;
        self.query.clear();
        let text = self.shown_text();
        self.editor.update(cx, |editor, cx| {
            if editor.text(cx) != text.as_ref() {
                editor.set_text(text, window, cx);
            }
        });
        cx.notify();
    }

    pub fn choose(&mut self, value: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let is_new = self.value.as_ref() != Some(&value);
        self.value = Some(value);
        self.close(window, cx);
        if is_new {
            cx.emit(ChoiceMade);
        }
    }

    fn move_highlight(&mut self, offset: isize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_open {
            self.open(window, cx);
            return;
        }
        let count = self.matches().len();
        if count > 0 {
            self.highlighted =
                (self.highlighted as isize + offset).rem_euclid(count as isize) as usize;
            self.scroll_handle
                .scroll_to_item(self.highlighted, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    /// Enter picks from the open list; otherwise it is the dialog's.
    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_open {
            cx.propagate();
            return;
        }
        match self.matches().into_iter().nth(self.highlighted) {
            Some(choice) => self.choose(choice.value, window, cx),
            None => self.close(window, cx),
        }
    }

    /// Escape closes the open list; otherwise it is the dialog's.
    fn cancel(&mut self, _: &menu::Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_open {
            self.close(window, cx);
        } else {
            cx.propagate();
        }
    }

    fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let matches = self.matches();
        let rows = matches.len().clamp(1, VISIBLE_ROWS);
        let is_empty = matches.is_empty();
        div().absolute().top_full().left_0().w_full().child(
            deferred(
                v_flex()
                    .occlude()
                    .w_full()
                    .mt_1()
                    .p_1()
                    .elevation_2(cx)
                    .when(is_empty, |this| {
                        this.child(Label::new("Nothing found").color(Color::Muted))
                    })
                    .when(!is_empty, |this| {
                        this.child(
                            uniform_list(
                                "choices",
                                matches.len(),
                                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                                    let matches = this.matches();
                                    range
                                        .filter_map(|index| {
                                            let choice = matches.get(index)?.clone();
                                            Some(this.render_row(index, choice, cx))
                                        })
                                        .collect()
                                }),
                            )
                            .track_scroll(&self.scroll_handle)
                            .h(spec_rems(ROW_HEIGHT * rows as f32)),
                        )
                    }),
            )
            .with_priority(1),
        )
    }

    fn render_row(&self, index: usize, choice: Choice, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors();
        h_flex()
            .id(("choice", index))
            .w_full()
            .h(spec_rems(ROW_HEIGHT))
            .px(spec_rems(8.))
            .gap_2()
            .rounded(px(4.))
            .when(index == self.highlighted, |this| {
                this.bg(colors.element_selected)
            })
            .hover(|this| this.bg(colors.element_hover))
            // Before the field loses the focus, which closes the list.
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    window.prevent_default();
                    this.choose(choice.value.clone(), window, cx)
                }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Label::new(choice.label.clone()).truncate()),
            )
            .children(choice.detail.clone().map(|detail| {
                Label::new(detail)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
            }))
            .into_any_element()
    }
}

impl Focusable for ChoiceField {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for ChoiceField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .relative()
            .w_full()
            .key_context("ChoiceField menu")
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, window, cx| {
                this.move_highlight(-1, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectNext, window, cx| {
                this.move_highlight(1, window, cx)
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                cx.stop_propagation();
                this.move_highlight(-1, window, cx)
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                cx.stop_propagation();
                this.move_highlight(1, window, cx)
            }))
            .child(
                ui::dialog_field(cx)
                    .id("choice-field")
                    .flex_none()
                    .w_full()
                    .gap_1()
                    .on_click(cx.listener(|this, _, window, cx| {
                        window.focus(&this.editor.focus_handle(cx), cx);
                        this.open(window, cx);
                    }))
                    .child(div().flex_1().min_w_0().child(self.editor.clone()))
                    .child(
                        Icon::new(IconName::ChevronDown)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    ),
            )
            .when(self.is_open, |this| this.child(self.render_list(cx)))
    }
}
