//! Interactively Rebase from Here…: the commits of a rebase, to be reordered and changed.

use crate::{branch_operations::BranchOperations, shelf_ui::confirm_button};
use collections::{HashMap, HashSet};
use editor::{Editor, EditorEvent};
use git::rebase::{
    PlanRow, RebaseAction, RebaseRange, combine_plan_rows, initial_plan, is_plan_unchanged,
    move_plan_rows, plan_problem, plan_roots, plan_steps, set_plan_action,
};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent,
    PromptLevel, ScrollStrategy, SharedString, StrikethroughStyle, StyledText, Subscription,
    TextStyle, UniformListScrollHandle, Window, uniform_list,
};
use ui::{ContextMenu, FloatingSurface as _, PopoverMenu, Tooltip, prelude::*, spec_rems};
use util::ResultExt as _;
use workspace::{DismissDecision, ModalView};

const ACTIONS: [(RebaseAction, &str); 6] = [
    (RebaseAction::Pick, "Pick"),
    (RebaseAction::Reword, "Reword"),
    (RebaseAction::Edit, "Stop to Edit"),
    (RebaseAction::Squash, "Squash"),
    (RebaseAction::Fixup, "Fixup"),
    (RebaseAction::Drop, "Drop"),
];

const HISTORY_LENGTH: usize = 50;

fn action_label(action: RebaseAction) -> &'static str {
    ACTIONS
        .iter()
        .find(|(candidate, _)| *candidate == action)
        .map_or("", |(_, label)| label)
}

fn short(sha: &str) -> String {
    sha.get(..8).unwrap_or(sha).to_string()
}

pub(crate) struct RebasePlanDialog {
    operations: BranchOperations,
    range: RebaseRange,
    history: Vec<Vec<PlanRow>>,
    position: usize,
    selected: HashSet<SharedString>,
    lead: usize,
    anchor: usize,
    message_editor: Entity<Editor>,
    /// The commit whose message the editor shows, and whether typing in it has been recorded, so
    /// that it is undone in one step.
    edited: Option<(SharedString, bool)>,
    is_discarding: bool,
    scroll_handle: UniformListScrollHandle,
    focus_handle: FocusHandle,
    _subscription: Subscription,
}

impl RebasePlanDialog {
    pub(crate) fn new(
        operations: BranchOperations,
        range: RebaseRange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let message_editor = cx.new(|cx| Editor::auto_height(5, 10, window, cx));
        let subscription = cx.subscribe(&message_editor, |this, _, event, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.message_was_edited(cx);
            }
        });
        let rows = initial_plan(&range.commits);
        let selected = rows
            .first()
            .map(|row| row.commit.sha.clone())
            .into_iter()
            .collect();
        let mut this = Self {
            operations,
            range,
            history: vec![rows],
            position: 0,
            selected,
            lead: 0,
            anchor: 0,
            message_editor,
            edited: None,
            is_discarding: false,
            scroll_handle: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _subscription: subscription,
        };
        this.show_message_of_lead(window, cx);
        this
    }

    pub(crate) fn rows(&self) -> &[PlanRow] {
        self.history.get(self.position).map_or(&[], Vec::as_slice)
    }

    fn title(&self) -> String {
        let count = self.range.commits.len();
        let commits = if count == 1 { "commit" } else { "commits" };
        match &self.range.base {
            Some(base) => format!("Rebasing {count} {commits} onto {}", short(base)),
            None => format!("Rebasing {count} {commits} from the root"),
        }
    }

    fn is_changed(&self) -> bool {
        self.history.first().map(Vec::as_slice) != Some(self.rows())
    }

    fn can_start(&self) -> bool {
        plan_problem(self.rows()).is_none() && !is_plan_unchanged(self.rows(), &self.range.commits)
    }

    /// Records `rows` as a new step that can be undone.
    fn set_rows(&mut self, rows: Vec<PlanRow>, window: &mut Window, cx: &mut Context<Self>) {
        if rows.as_slice() == self.rows() {
            return;
        }
        let lead = self.rows().get(self.lead).map(|row| row.commit.sha.clone());
        self.history.truncate(self.position + 1);
        self.history.push(rows);
        if self.history.len() > HISTORY_LENGTH {
            self.history.remove(0);
        }
        self.position = self.history.len() - 1;
        self.follow(lead, window, cx);
    }

    /// Keeps the lead on the same commit after the rows have changed.
    fn follow(&mut self, lead: Option<SharedString>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(position) =
            lead.and_then(|sha| self.rows().iter().position(|row| row.commit.sha == sha))
        {
            self.lead = position;
            self.anchor = position;
        }
        self.show_message_of_lead(window, cx);
        cx.notify();
    }

    fn step_through_history(&mut self, offset: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(position) = self
            .position
            .checked_add_signed(offset)
            .filter(|&position| position < self.history.len())
        else {
            return;
        };
        let lead = self.rows().get(self.lead).map(|row| row.commit.sha.clone());
        self.position = position;
        self.follow(lead, window, cx);
    }

    fn move_selected(&mut self, offset: isize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(rows) = move_plan_rows(self.rows(), &self.selected, offset) {
            self.set_rows(rows, window, cx);
        }
    }

    pub(crate) fn apply_action(
        &mut self,
        commits: HashSet<SharedString>,
        action: RebaseAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (rows, message_of) = if commits.len() > 1 && action.joins_previous() {
            combine_plan_rows(self.rows(), &commits, action)
        } else {
            (set_plan_action(self.rows(), &commits, action), None)
        };
        self.set_rows(rows, window, cx);
        // A new message is to be typed or checked right away.
        let message_of = message_of.or_else(|| {
            (action == RebaseAction::Reword && commits.len() == 1)
                .then(|| commits.into_iter().next())
                .flatten()
        });
        if let Some(sha) = message_of
            && let Some(position) = self.rows().iter().position(|row| row.commit.sha == sha)
        {
            self.select(position, false, false, window, cx);
            window.focus(&self.message_editor.focus_handle(cx), cx);
        }
    }

    pub(crate) fn select(
        &mut self,
        index: usize,
        extends: bool,
        toggles: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sha) = self.rows().get(index).map(|row| row.commit.sha.clone()) else {
            return;
        };
        if extends {
            let range = self.anchor.min(index)..=self.anchor.max(index);
            self.selected = self
                .rows()
                .iter()
                .enumerate()
                .filter(|(position, _)| range.contains(position))
                .map(|(_, row)| row.commit.sha.clone())
                .collect();
        } else if toggles {
            if !self.selected.remove(&sha) {
                self.selected.insert(sha);
            }
            self.anchor = index;
        } else {
            self.selected = HashSet::from_iter([sha]);
            self.anchor = index;
        }
        self.lead = index;
        self.scroll_handle
            .scroll_to_item(index, ScrollStrategy::Nearest);
        self.show_message_of_lead(window, cx);
        cx.notify();
    }

    fn show_message_of_lead(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((sha, message)) = self
            .rows()
            .get(self.lead)
            .filter(|row| row.action == RebaseAction::Reword)
            .map(|row| (row.commit.sha.clone(), row.message.clone()))
        else {
            self.edited = None;
            return;
        };
        let is_shown = self
            .edited
            .as_ref()
            .is_some_and(|(edited, _)| *edited == sha)
            && self.message_editor.read(cx).text(cx) == message;
        if !is_shown {
            // Forgotten first, so that setting the text is not taken for typing.
            self.edited = None;
            self.message_editor
                .update(cx, |editor, cx| editor.set_text(message, window, cx));
            self.edited = Some((sha, false));
        }
    }

    fn message_was_edited(&mut self, cx: &mut Context<Self>) {
        let Some((sha, is_recorded)) = self.edited.clone() else {
            return;
        };
        let message = self.message_editor.read(cx).text(cx);
        let mut rows = self.rows().to_vec();
        let Some(row) = rows.iter_mut().find(|row| row.commit.sha == sha) else {
            return;
        };
        if row.message == message {
            return;
        }
        row.message = message;
        self.history.truncate(self.position + 1);
        if is_recorded {
            if let Some(current) = self.history.last_mut() {
                *current = rows;
            }
        } else {
            self.history.push(rows);
            self.position = self.history.len() - 1;
            self.edited = Some((sha, true));
        }
        cx.notify();
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    pub(crate) fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_start() {
            return;
        }
        let steps = plan_steps(self.rows());
        self.operations
            .start_rebase(self.range.clone(), steps, window, cx);
        self.is_discarding = true;
        cx.emit(DismissEvent);
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.message_editor.focus_handle(cx).is_focused(window) {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        match event.keystroke.key.as_str() {
            "z" if modifiers.secondary(cx) => {
                self.step_through_history(if modifiers.shift { 1 } else { -1 }, window, cx)
            }
            "a" if modifiers.secondary(cx) => {
                self.selected = self
                    .rows()
                    .iter()
                    .map(|row| row.commit.sha.clone())
                    .collect();
                cx.notify();
            }
            "up" if modifiers.shift => {
                self.select(self.lead.saturating_sub(1), true, false, window, cx)
            }
            "down" if modifiers.shift => self.select(self.lead + 1, true, false, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// A button that shows the actions, and gives the chosen one to `commits`.
    fn action_menu(
        &self,
        id: ElementId,
        button: Button,
        commits: HashSet<SharedString>,
        offers_reword: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        PopoverMenu::new(id)
            .trigger(button)
            .menu(move |window, cx| {
                let this = this.clone();
                let commits = commits.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    for (action, label) in ACTIONS {
                        if action == RebaseAction::Reword && !offers_reword {
                            continue;
                        }
                        let this = this.clone();
                        let commits = commits.clone();
                        menu = menu.entry(label, None, move |window, cx| {
                            this.update(cx, |this, cx| {
                                this.apply_action(commits.clone(), action, window, cx)
                            })
                            .log_err();
                        });
                    }
                    menu
                }))
            })
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let can_move = |offset| move_plan_rows(self.rows(), &self.selected, offset).is_some();
        let button = |id: &'static str, icon, label: &'static str, is_enabled: bool| {
            IconButton::new(id, icon)
                .icon_size(IconSize::Small)
                .disabled(!is_enabled)
                .tooltip(Tooltip::text(label))
        };
        h_flex()
            .gap_1()
            .flex_wrap()
            .child(
                button("rebase-up", IconName::ArrowUp, "Move Up", can_move(-1)).on_click(
                    cx.listener(|this, _, window, cx| this.move_selected(-1, window, cx)),
                ),
            )
            .child(
                button("rebase-down", IconName::ArrowDown, "Move Down", can_move(1))
                    .on_click(cx.listener(|this, _, window, cx| this.move_selected(1, window, cx))),
            )
            .child(
                button("rebase-undo", IconName::Undo, "Undo", self.position > 0).on_click(
                    cx.listener(|this, _, window, cx| this.step_through_history(-1, window, cx)),
                ),
            )
            .child(
                button(
                    "rebase-redo",
                    IconName::RotateCw,
                    "Redo",
                    self.position + 1 < self.history.len(),
                )
                .on_click(
                    cx.listener(|this, _, window, cx| this.step_through_history(1, window, cx)),
                ),
            )
            .child(
                self.action_menu(
                    "rebase-selected-actions".into(),
                    Button::new("rebase-selected-actions-button", "Selected Commit Actions")
                        .end_icon(Icon::new(IconName::ChevronDown).size(IconSize::Small))
                        .disabled(self.selected.len() < 2),
                    self.selected.clone(),
                    false,
                    cx,
                ),
            )
            .child(
                Button::new("rebase-reset", "Reset")
                    .disabled(!self.is_changed())
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(original) = this.history.first().cloned() {
                            this.set_rows(original, window, cx);
                        }
                    })),
            )
            .child(
                Label::new("Commits are applied from top to bottom.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
    }

    fn render_row(
        &self,
        index: usize,
        root: usize,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let row = self.rows().get(index)?;
        let subject: SharedString = if row.action == RebaseAction::Reword {
            row.message
                .trim()
                .lines()
                .next()
                .unwrap_or(row.commit.subject())
                .to_string()
                .into()
        } else {
            row.commit.subject().to_string().into()
        };
        let sha = row.commit.sha.clone();
        let is_selected = self.selected.contains(&sha);
        let colors = cx.theme().colors();
        let subject = if row.action == RebaseAction::Drop {
            let style = TextStyle {
                color: colors.text_muted,
                strikethrough: Some(StrikethroughStyle {
                    thickness: px(1.),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let length = subject.len();
            StyledText::new(subject)
                .with_default_highlights(&style, [(0..length, Default::default())])
                .into_any_element()
        } else {
            Label::new(subject).truncate().into_any_element()
        };
        Some(
            h_flex()
                .id(("rebase-row", index))
                .debug_selector(|| format!("rebase-row-{index}"))
                .w_full()
                .h(spec_rems(28.))
                .gap_2()
                .px_2()
                .when(is_selected, |this| this.bg(colors.element_selected))
                .on_click(
                    cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                        let modifiers = event.modifiers();
                        this.select(index, modifiers.shift, modifiers.secondary(cx), window, cx);
                        window.focus(&this.focus_handle, cx);
                    }),
                )
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .overflow_hidden()
                        .when(root != index, |this| this.pl_4())
                        .child(subject),
                )
                .child(
                    Label::new(short(&sha))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    div().flex_none().w(spec_rems(110.)).child(
                        self.action_menu(
                            ("rebase-action", index).into(),
                            Button::new(("rebase-action-button", index), action_label(row.action))
                                .end_icon(Icon::new(IconName::ChevronDown).size(IconSize::Small)),
                            HashSet::from_iter([sha]),
                            true,
                            cx,
                        ),
                    ),
                ),
        )
    }

    fn render_details(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let header = |row: &PlanRow| {
            h_flex()
                .gap_2()
                .child(
                    Label::new(short(&row.commit.sha))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    Label::new(row.commit.author_name.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
        };
        let preview = |row: &PlanRow| {
            v_flex().children(
                row.commit
                    .message
                    .lines()
                    .map(|line| Label::new(line.to_string())),
            )
        };
        let lead = self.rows().get(self.lead);
        v_flex()
            .id("rebase-details")
            .size_full()
            .overflow_y_scroll()
            .gap_2()
            .px_2()
            .border_l_1()
            .border_color(colors.border)
            .children(lead.map(|row| {
                let details = v_flex().gap_1().child(header(row));
                if row.action == RebaseAction::Reword {
                    details.child(ui::dialog_field(cx).child(self.message_editor.clone()))
                } else {
                    details.child(preview(row))
                }
            }))
            .children(
                self.rows()
                    .iter()
                    .enumerate()
                    .filter(|(index, row)| {
                        *index != self.lead
                            && self.selected.contains(&row.commit.sha)
                            && lead.is_some_and(|lead| lead.action != RebaseAction::Reword)
                    })
                    .map(|(_, row)| v_flex().gap_1().child(header(row)).child(preview(row))),
            )
    }
}

impl EventEmitter<DismissEvent> for RebasePlanDialog {}

impl ModalView for RebasePlanDialog {
    /// A changed plan is not thrown away without a question.
    fn on_before_dismiss(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> DismissDecision {
        if self.is_discarding || !self.is_changed() {
            return DismissDecision::Dismiss(true);
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "Cancel Rebase",
            Some("Discard changes and cancel rebase?"),
            &["Discard Changes", "Continue Editing"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                this.update(cx, |this, cx| {
                    this.is_discarding = true;
                    cx.emit(DismissEvent);
                })
                .log_err();
            }
        })
        .detach();
        DismissDecision::Dismiss(false)
    }
}

impl Focusable for RebasePlanDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RebasePlanDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let width = (viewport.width * 0.9).min(px(960.));
        let height = (viewport.height * 0.6).min(px(480.));
        let problem = plan_problem(self.rows());
        v_flex()
            .dialog_surface(cx)
            .w(width)
            .track_focus(&self.focus_handle)
            .key_context("GitRebaseDialog menu")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.start(window, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, window, cx| {
                this.select(this.lead.saturating_sub(1), false, false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectNext, window, cx| {
                this.select(this.lead + 1, false, false, window, cx)
            }))
            .on_key_down(cx.listener(Self::on_key))
            .child(ui::dialog_title_bar(self.title()))
            .child(
                ui::dialog_body()
                    .child(self.render_toolbar(cx))
                    .child(
                        h_flex()
                            .h(height)
                            .w_full()
                            .items_stretch()
                            .child(
                                uniform_list(
                                    "rebase-rows",
                                    self.rows().len(),
                                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                                        let roots = plan_roots(this.rows())
                                            .into_iter()
                                            .enumerate()
                                            .collect::<HashMap<_, _>>();
                                        range
                                            .filter_map(|index| {
                                                let root =
                                                    roots.get(&index).copied().unwrap_or(index);
                                                this.render_row(index, root, cx)
                                            })
                                            .collect()
                                    }),
                                )
                                .track_scroll(&self.scroll_handle)
                                .w_3_5()
                                .h_full(),
                            )
                            .child(div().w_2_5().h_full().child(self.render_details(cx))),
                    )
                    .children(problem.map(|problem| {
                        Label::new(problem)
                            .size(LabelSize::Small)
                            .color(Color::Error)
                    })),
            )
            .child(
                ui::dialog_footer()
                    .child(ui::DialogButton::new("cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                    ))
                    .child(confirm_button(
                        "start-rebase",
                        "Start Rebasing",
                        self.can_start(),
                        cx.listener(|this, _, window, cx| this.start(window, cx)),
                    )),
            )
    }
}
