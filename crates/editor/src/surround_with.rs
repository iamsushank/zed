use ::live_templates::{
    LiveTemplate, LiveTemplateStore, SurroundSelection, SurroundedText, assign_mnemonics,
    surrounders_for,
};
use gpui::{DismissEvent, KeyDownEvent, ScrollHandle};
use ui::{ListItem, ListSubHeader, prelude::*};
use workspace::ModalView;

use super::{
    live_templates::{editable_buffer_at, retain_applicable, template_language_at},
    *,
};

/// What Surround With wraps.
struct SurroundTarget {
    /// Starts after the first line's indentation, and has no trailing whitespace.
    range: Range<Anchor>,
    text: String,
    /// Indentation of the first line.
    indentation: String,
    selection: SurroundSelection,
}

struct SurroundEntry {
    label: SharedString,
    description: Option<SharedString>,
    key: Option<char>,
    template: Arc<LiveTemplate>,
}

fn surround_target(
    snapshot: &MultiBufferSnapshot,
    selection: Range<MultiBufferOffset>,
) -> SurroundTarget {
    let is_selected = !selection.is_empty();
    let range = if is_selected {
        selection
    } else {
        multi_line_statement(snapshot, selection.start).unwrap_or_else(|| {
            let row = selection.start.to_point(snapshot).row;
            let line_end = Point::new(row, snapshot.line_len(MultiBufferRow(row)));
            snapshot.point_to_offset(Point::new(row, 0))..snapshot.point_to_offset(line_end)
        })
    };

    let first_row = range.start.to_point(snapshot).row;
    let line_start = snapshot.point_to_offset(Point::new(first_row, 0));
    let indentation = snapshot
        .chars_at(line_start)
        .take_while(|character| matches!(character, ' ' | '\t'))
        .collect::<String>();
    let start = range.start.max(line_start + indentation.len());
    let mut text = snapshot
        .text_for_range(start..range.end.max(start))
        .collect::<String>();
    text.truncate(text.trim_end().len());
    let end = start + text.len();

    let starts_line = start == line_start + indentation.len();
    let ends_line = snapshot
        .chars_at(end)
        .take_while(|character| *character != '\n')
        .all(char::is_whitespace);
    SurroundTarget {
        range: snapshot.anchor_after(start)..snapshot.anchor_before(end),
        selection: SurroundSelection {
            lines: !is_selected || (starts_line && ends_line),
            inline: is_selected && !text.is_empty() && !text.contains('\n'),
        },
        text,
        indentation,
    }
}

/// The lines of the statement or declaration that the caret's line begins or ends, if there are
/// several and nothing else is on them.
fn multi_line_statement(
    snapshot: &MultiBufferSnapshot,
    caret: MultiBufferOffset,
) -> Option<Range<MultiBufferOffset>> {
    let (buffer, offset) = editable_buffer_at(snapshot, caret)?;
    let row = text::ToPoint::to_point(&offset, buffer).row;
    let first_character = |row: u32| {
        let column = buffer.indent_size_for_line(row).len;
        (column < buffer.line_len(row))
            .then(|| text::ToOffset::to_offset(&Point::new(row, column), buffer))
    };
    let line_start = first_character(row)?;
    let layer = buffer
        .syntax_layers_for_range(line_start..line_start, false)
        .last()?;
    let mut node = layer
        .node()
        .descendant_for_byte_range(line_start, line_start + 1)?;
    if matches!(node.kind(), "}" | ")" | "]" | "end") {
        loop {
            node = node.parent()?;
            let node_row = text::ToPoint::to_point(&node.start_byte(), buffer).row;
            if first_character(node_row) == Some(node.start_byte()) {
                break;
            }
        }
    }
    while let Some(parent) = node.parent() {
        let kind = parent.kind();
        let is_container = parent.parent().is_none()
            || kind.ends_with("block")
            || kind.ends_with("body")
            || kind.ends_with("list")
            || matches!(kind, "statements" | "program" | "module" | "source_file");
        if is_container || parent.start_byte() != node.start_byte() {
            break;
        }
        node = parent;
    }
    if node.parent().is_none() || node.has_error() {
        return None;
    }

    let start = text::ToPoint::to_point(&node.start_byte(), buffer);
    let end = text::ToPoint::to_point(&node.end_byte(), buffer);
    let line_end = Point::new(end.row, buffer.line_len(end.row));
    let rest = buffer.text_for_range(end..line_end).collect::<String>();
    if start.row == end.row
        || end.column == 0
        || first_character(start.row) != Some(node.start_byte())
        || !matches!(rest.trim(), "" | ";")
    {
        return None;
    }

    let buffer_range = Point::new(start.row, 0)..line_end;
    let length = buffer
        .text_for_range(buffer_range.clone())
        .map(str::len)
        .sum::<usize>();
    let range = snapshot
        .buffer_anchor_range_to_anchor_range(
            buffer.anchor_after(buffer_range.start)..buffer.anchor_before(buffer_range.end),
        )?
        .to_offset(snapshot);
    // Deleted lines may be shown in between, and are not part of the statement.
    (range.end - range.start == length).then_some(range)
}

impl Editor {
    /// Shows what the selection, or the statement at the caret, can be wrapped in.
    pub fn surround_with(&mut self, _: &SurroundWith, window: &mut Window, cx: &mut Context<Self>) {
        if !self.mode.is_full() {
            cx.propagate();
            return;
        }
        if self.read_only(cx) {
            return;
        }
        let Some(workspace) = self.workspace() else {
            return;
        };
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let selection = self.selections.newest_anchor().range().to_offset(&snapshot);
        let Some(language) = template_language_at(&snapshot, selection.start) else {
            return;
        };
        let target = surround_target(&snapshot, selection);
        let mut templates = LiveTemplateStore::try_global(cx)
            .map(|store| store.read(cx).index().surrounding(&language))
            .unwrap_or_default();
        let start = target.range.start.to_offset(&snapshot);
        retain_applicable(&mut templates, &snapshot, &language, start, start);

        let mut entries = surrounders_for(&language, target.selection)
            .map(|surrounder| SurroundEntry {
                label: surrounder.description.into(),
                description: None,
                key: None,
                template: Arc::new(surrounder.template()),
            })
            .collect::<Vec<_>>();
        let surrounder_count = entries.len();
        entries.extend(templates.iter().map(|template| SurroundEntry {
            label: template.abbreviation.clone().into(),
            description: Some(template.description.clone().into()),
            key: None,
            template: template.clone(),
        }));
        let mnemonics = assign_mnemonics(
            surrounder_count,
            templates
                .iter()
                .map(|template| template.abbreviation.as_str()),
        );
        for (entry, mnemonic) in entries.iter_mut().zip(mnemonics) {
            entry.key = mnemonic.map(|mnemonic| mnemonic.key.to_ascii_uppercase());
        }

        self.hide_context_menu(window, cx);
        let editor = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.toggle_modal(window, cx, |_, cx| {
                    SurroundWithModal::new(entries, surrounder_count, target, editor, cx)
                });
            });
        });
    }

    fn surround_target_with(
        &mut self,
        template: &LiveTemplate,
        target: &SurroundTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let range = target.range.to_offset(&snapshot);
        let is_unchanged =
            snapshot.text_for_range(range.clone()).collect::<String>() == target.text;
        if self.read_only(cx) || !is_unchanged {
            return Ok(());
        }
        let surrounded = SurroundedText {
            text: &target.text,
            indentation: &target.indentation,
        };
        self.expand_live_template(template, vec![range], Some(surrounded), window, cx)
    }
}

pub struct SurroundWithModal {
    entries: Vec<SurroundEntry>,
    /// The entries after these are live templates.
    surrounder_count: usize,
    selected_index: usize,
    target: SurroundTarget,
    editor: WeakEntity<Editor>,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
}

impl SurroundWithModal {
    fn new(
        entries: Vec<SurroundEntry>,
        surrounder_count: usize,
        target: SurroundTarget,
        editor: WeakEntity<Editor>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            entries,
            surrounder_count,
            selected_index: 0,
            target,
            editor,
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.surround(self.selected_index, window, cx);
    }

    fn select_next(&mut self, _: &menu::SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        let next = self.selected_index + 1;
        self.select(if next < self.entries.len() { next } else { 0 }, cx);
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = self
            .selected_index
            .checked_sub(1)
            .unwrap_or_else(|| self.entries.len().saturating_sub(1));
        self.select(previous, cx);
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected_index = index;
        let has_header = index >= self.surrounder_count;
        self.scroll_handle
            .scroll_to_item(index + usize::from(has_header));
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
            return;
        }
        let mut characters = event.keystroke.key.chars();
        let (Some(key), None) = (characters.next(), characters.next()) else {
            return;
        };
        let key = key.to_ascii_uppercase();
        if let Some(index) = self.entries.iter().position(|entry| entry.key == Some(key)) {
            cx.stop_propagation();
            self.surround(index, window, cx);
        }
    }

    fn surround(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
        let Some(entry) = self.entries.get(index) else {
            return;
        };
        self.editor
            .update(cx, |editor, cx| {
                editor.surround_target_with(&entry.template, &self.target, window, cx)
            })
            .flatten()
            .log_err();
    }

    fn render_entry(
        &self,
        index: usize,
        entry: &SurroundEntry,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_selected = index == self.selected_index;
        ListItem::new(index)
            .inset(true)
            .toggle_state(is_selected)
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div().w(px(14.)).flex_none().child(
                            Label::new(entry.key.map(String::from).unwrap_or_default())
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                    )
                    .child(
                        Label::new(entry.label.clone())
                            .flex_none()
                            .color(if is_selected {
                                Color::Accent
                            } else {
                                Color::Default
                            }),
                    )
                    .when_some(entry.description.clone(), |this, description| {
                        this.child(
                            h_flex().flex_1().min_w_0().justify_end().child(
                                Label::new(description)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate(),
                            ),
                        )
                    }),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.surround(index, window, cx);
            }))
    }
}

impl EventEmitter<DismissEvent> for SurroundWithModal {}
impl ModalView for SurroundWithModal {}

impl Focusable for SurroundWithModal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SurroundWithModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border_color = cx.theme().colors().border_variant;
        let mut rows = Vec::with_capacity(self.entries.len() + 1);
        for (index, entry) in self.entries.iter().enumerate() {
            if index == self.surrounder_count {
                rows.push(
                    ListSubHeader::new("Live templates")
                        .inset(true)
                        .into_any_element(),
                );
            }
            rows.push(self.render_entry(index, entry, cx).into_any_element());
        }
        if rows.is_empty() {
            rows.push(
                div()
                    .px_3()
                    .py_1()
                    .child(Label::new("Nothing to surround with here").color(Color::Muted))
                    .into_any_element(),
            );
        }

        v_flex()
            .key_context("SurroundWithModal")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_next))
            .on_key_down(cx.listener(Self::on_key_down))
            .elevation_2(cx)
            .w(rems(26.))
            .overflow_hidden()
            .child(
                h_flex()
                    .h(px(30.))
                    .px_3()
                    .border_b_1()
                    .border_color(border_color)
                    .child(
                        Label::new("Surround With")
                            .size(LabelSize::Small)
                            .weight(FontWeight::SEMIBOLD),
                    ),
            )
            .child(
                v_flex()
                    .id("surround-with-entries")
                    .max_h(rems(24.))
                    .py_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .children(rows),
            )
    }
}

#[cfg(test)]
mod tests {
    use fs::FakeFs;
    use gpui::{TestAppContext, VisualTestContext};
    use language::rust_lang;
    use project::Project;
    use workspace::MultiWorkspace;

    use super::*;
    use crate::{editor_tests::init_test, test::editor_test_context::EditorTestContext};

    async fn surround_test_context(
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, EditorTestContext) {
        init_test(cx, |_| {});
        let fs = FakeFs::new(cx.executor());
        cx.update(|cx| ::live_templates::init(fs.clone(), cx));
        let project = Project::test(fs, [], cx).await;
        let window =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let mut visual_context = VisualTestContext::from_window(*window, cx);
        let buffer = project.update(&mut visual_context, |project, cx| {
            project.create_local_buffer("", Some(rust_lang()), false, cx)
        });
        let editor = workspace.update_in(&mut visual_context, |workspace, window, cx| {
            let editor = cx.new(|cx| Editor::for_buffer(buffer, Some(project), window, cx));
            workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
            editor
        });
        let context = EditorTestContext::for_editor_in(editor, &mut visual_context).await;
        (workspace, context)
    }

    fn open_popup(
        workspace: &Entity<Workspace>,
        cx: &mut EditorTestContext,
    ) -> Entity<SurroundWithModal> {
        cx.update_editor(|editor, window, cx| editor.surround_with(&SurroundWith, window, cx));
        cx.run_until_parked();
        workspace
            .read_with(&cx.cx, |workspace, cx| {
                workspace.active_modal::<SurroundWithModal>(cx)
            })
            .expect("popup is open")
    }

    #[gpui::test]
    async fn test_surround_with(cx: &mut TestAppContext) {
        let (workspace, mut cx) = surround_test_context(cx).await;
        for (before, key, after) in [
            // A selection of whole lines.
            (
                "fn a() {\n«    one();\n    two();\nˇ»}\n",
                "1",
                "fn a() {\n    if ˇ {\n        one();\n        two();\n    }\n}\n",
            ),
            // The statement at the caret, from its first and from its last line.
            (
                "fn a() {\n    if ˇb {\n        one();\n    }\n    two();\n}\n",
                "5",
                "fn a() {\n    loop {\n        if b {\n            one();\n        }\n    }ˇ\n    two();\n}\n",
            ),
            (
                "fn a() {\n    let x = b(|| {\n        one();\n    }ˇ);\n    two();\n}\n",
                "7",
                "fn a() {\n    {\n        let x = b(|| {\n            one();\n        });\n    }ˇ\n    two();\n}\n",
            ),
            // A line that begins no statement of several lines.
            (
                "fn a() {\n    oˇne();\n    two();\n}\n",
                "8",
                "fn a() {\n    unsafe {\n        one();\n    }ˇ\n    two();\n}\n",
            ),
            // Part of a line.
            (
                "fn a() {\n    one(«b + cˇ»);\n}\n",
                "2",
                "fn a() {\n    one(!(b + c)ˇ);\n}\n",
            ),
        ] {
            cx.set_state(before);
            open_popup(&workspace, &mut cx);
            cx.simulate_keystroke(key);
            cx.run_until_parked();
            cx.assert_editor_state(after);
            workspace.read_with(&cx.cx, |workspace, cx| {
                assert!(workspace.active_modal::<SurroundWithModal>(cx).is_none())
            });
            cx.update_editor(|editor, window, cx| editor.undo(&Undo, window, cx));
            assert_eq!(cx.buffer_text(), before.replace(['«', '»', 'ˇ'], ""));
        }
    }

    #[gpui::test]
    async fn test_popup_lists_surrounding_templates(cx: &mut TestAppContext) {
        let (workspace, mut cx) = surround_test_context(cx).await;
        cx.update(|_, cx| {
            let store = LiveTemplateStore::try_global(cx).expect("initialized");
            store.update(cx, |store, cx| {
                store.save_template(
                    LiveTemplate {
                        id: "timed".into(),
                        abbreviation: "timed".into(),
                        body: "timed(|| $SELECTION$)$END$".into(),
                        contexts: vec!["rust".into()],
                        ..LiveTemplate::default()
                    },
                    cx,
                )
            })
        })
        .await
        .expect("saved");
        cx.run_until_parked();

        cx.set_state("«oneˇ»();");
        let modal = open_popup(&workspace, &mut cx);
        modal.read_with(&cx.cx, |modal, _| {
            let labels = modal
                .entries
                .iter()
                .map(|entry| (entry.key, entry.label.as_ref()))
                .collect::<Vec<_>>();
            assert_eq!(
                labels,
                [
                    (Some('1'), "(expr)"),
                    (Some('2'), "!(expr)"),
                    (Some('T'), "timed")
                ]
            );
        });
        modal.update_in(&mut cx.cx, |modal, window, cx| {
            modal.select_previous(&Default::default(), window, cx);
            modal.confirm(&Default::default(), window, cx);
        });
        cx.assert_editor_state("timed(|| one)ˇ();");
    }
}
