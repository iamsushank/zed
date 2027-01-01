//! The counts of the problems of a file at the top right of its editor, with buttons that go
//! from one problem to the next.

use std::sync::Arc;

use gpui::{
    Action as _, Bounds, Entity, FontFeatureTag, FontFeatures, MouseButton, Task, relative, size,
};
use language::{Buffer, BufferSnapshot};
use lsp::DiagnosticSeverity;
use settings::Settings as _;
use theme_settings::ThemeSettings;
use ui::{Tooltip, prelude::*};
use util::ResultExt as _;

use crate::{
    Editor,
    actions::{GoToDiagnostic, GoToPreviousDiagnostic},
};

/// Below this width of the editor, one total stands for the counts.
const COMPACT_BELOW_WIDTH: Pixels = px(360.);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ProblemCounts {
    pub(super) errors: usize,
    pub(super) warnings: usize,
    pub(super) weak_warnings: usize,
    pub(super) typos: usize,
}

impl ProblemCounts {
    fn of_diagnostics(snapshot: &BufferSnapshot) -> Self {
        let mut counts = Self::default();
        for entry in snapshot.diagnostic_entries_in_range(0..snapshot.len(), false) {
            let diagnostic = &entry.diagnostic;
            // The other entries of a group only add information to its primary one.
            if !diagnostic.is_primary || diagnostic.is_unnecessary {
                continue;
            }
            match diagnostic.severity {
                DiagnosticSeverity::ERROR => counts.errors += 1,
                DiagnosticSeverity::WARNING => counts.warnings += 1,
                DiagnosticSeverity::INFORMATION => counts.weak_warnings += 1,
                _ => {}
            }
        }
        counts
    }

    fn total(&self) -> usize {
        self.errors + self.warnings + self.weak_warnings + self.typos
    }
}

pub(super) struct ProblemCounter {
    /// `None` until the first count, and in editors that show no counts.
    pub(super) counts: Option<ProblemCounts>,
    task: Task<()>,
}

impl Default for ProblemCounter {
    fn default() -> Self {
        Self {
            counts: None,
            task: Task::ready(()),
        }
    }
}

impl Editor {
    /// The file whose problems are counted: the one of a full editor that shows nothing else.
    fn problem_counted_buffer(&self, cx: &App) -> Option<Entity<Buffer>> {
        if !self.mode.is_full() {
            return None;
        }
        let buffer = self.buffer.read(cx).as_singleton()?;
        buffer.read(cx).file()?;
        Some(buffer)
    }

    pub(super) fn refresh_problem_counts(&mut self, cx: &mut Context<Self>) {
        let Some(buffer) = self.problem_counted_buffer(cx) else {
            self.problem_counter.task = Task::ready(());
            if self.problem_counter.counts.take().is_some() {
                cx.notify();
            }
            return;
        };
        let snapshot = buffer.read(cx).snapshot();
        let count_typos = self.spell_check.typo_counter();
        self.problem_counter.task = cx.spawn(async move |editor, cx| {
            let counts = cx
                .background_spawn(async move {
                    ProblemCounts {
                        typos: count_typos(&snapshot),
                        ..ProblemCounts::of_diagnostics(&snapshot)
                    }
                })
                .await;
            editor
                .update(cx, |editor, cx| {
                    if editor.problem_counter.counts != Some(counts) {
                        editor.problem_counter.counts = Some(counts);
                        cx.notify();
                    }
                })
                .log_err();
        });
    }

    fn render_inspection_widget(
        &self,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let counts = self.problem_counter.counts?;
        if !self.mode.is_full()
            || !self.diagnostics_enabled()
            || self.diagnostics_max_severity == project::project_settings::DiagnosticSeverity::Off
        {
            return None;
        }

        let colors = cx.theme().colors();
        let status = cx.theme().status();
        let (background, text_color, divider, hover_background) = (
            colors.editor_background,
            colors.text_muted,
            colors.border_variant,
            colors.ghost_element_hover,
        );
        let mut font = ThemeSettings::get_global(cx).ui_font.clone();
        if let Ok(tabular_numbers) = "tnum".parse::<FontFeatureTag>() {
            font.features = FontFeatures::new([(tabular_numbers, 1)]);
        }

        let icon = |name: IconName, color: Color| {
            Icon::new(name)
                .size(IconSize::Custom(rems(14. / 15.)))
                .color(color)
        };
        let count = |name: IconName, color: Color, number: usize| {
            h_flex()
                .gap(rems(2. / 15.))
                .child(icon(name, color))
                .child(number.to_string())
        };
        let button = |id: &'static str| {
            h_flex()
                .id(id)
                .justify_center()
                .h(rems(22. / 15.))
                .min_w(rems(22. / 15.))
                .rounded(px(4.))
                .hover(move |style| style.bg(hover_background))
        };

        let total = counts.total();
        let label: SharedString = if total == 0 {
            "No problems found".into()
        } else {
            format!(
                "{} errors, {} warnings, {} weak warnings, {} typos — open Problems",
                counts.errors, counts.warnings, counts.weak_warnings, counts.typos
            )
            .into()
        };
        let summary = button("inspection-summary")
            .px(rems(4. / 15.))
            .tooltip(Tooltip::text(label))
            .on_click(cx.listener(|editor, _, window, cx| {
                // The action closes the panel if the focus is in it, which a click on the
                // counts must not do.
                editor.focus_handle.focus(window, cx);
                if let Some(action) = cx.build_action("diagnostics::ToggleFocus", None).log_err() {
                    window.dispatch_action(action, cx);
                }
            }))
            .map(|this| {
                if total == 0 {
                    this.child(icon(IconName::Check, Color::Success))
                } else if compact {
                    this.child(count(IconName::Warning, Color::Muted, total))
                } else {
                    this.child(
                        h_flex().gap(rems(6. / 15.)).children(
                            [
                                (
                                    IconName::XCircle,
                                    Color::Custom(status.error),
                                    counts.errors,
                                ),
                                (
                                    IconName::Warning,
                                    Color::Custom(status.warning),
                                    counts.warnings,
                                ),
                                (
                                    IconName::Warning,
                                    Color::Custom(status.unreachable),
                                    counts.weak_warnings,
                                ),
                                (IconName::Info, Color::Custom(status.info), counts.typos),
                            ]
                            .into_iter()
                            .filter(|(_, _, number)| *number > 0)
                            .map(|(name, color, number)| count(name, color, number)),
                        ),
                    )
                }
            });

        let focus_handle = self.focus_handle.clone();
        let navigation_button = |id: &'static str,
                                 name: IconName,
                                 title: &'static str,
                                 action: Arc<dyn gpui::Action>| {
            let focus_handle = focus_handle.clone();
            button(id)
                .child(icon(name, Color::Custom(text_color)))
                .tooltip(move |_, cx| {
                    Tooltip::for_action_in(title, action.as_ref(), &focus_handle, cx)
                })
        };
        let navigation = (total > 0).then(|| {
            h_flex()
                .pl(rems(4. / 15.))
                .border_l_1()
                .border_color(divider)
                .child(
                    navigation_button(
                        "inspection-previous",
                        IconName::ChevronUp,
                        "Previous Highlighted Error",
                        Arc::from(GoToPreviousDiagnostic::default().boxed_clone()),
                    )
                    .on_click(cx.listener(|editor, _, window, cx| {
                        editor.focus_handle.focus(window, cx);
                        editor.go_to_prev_diagnostic(
                            &GoToPreviousDiagnostic::default(),
                            window,
                            cx,
                        );
                    })),
                )
                .child(
                    navigation_button(
                        "inspection-next",
                        IconName::ChevronDown,
                        "Next Highlighted Error",
                        Arc::from(GoToDiagnostic::default().boxed_clone()),
                    )
                    .on_click(cx.listener(|editor, _, window, cx| {
                        editor.focus_handle.focus(window, cx);
                        editor.go_to_diagnostic(&GoToDiagnostic::default(), window, cx);
                    })),
                )
        });

        Some(
            h_flex()
                .id(("inspections", cx.entity_id()))
                .debug_selector(|| "INSPECTIONS".into())
                .block_mouse_except_scroll()
                .cursor_default()
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .gap(rems(4. / 15.))
                .p(px(1.))
                .rounded(px(4.))
                .bg(background)
                .font(font)
                .text_size(rems(12. / 15.))
                .line_height(relative(1.4))
                .text_color(text_color)
                .child(summary)
                .children(navigation)
                .into_any_element(),
        )
    }
}

/// Places the widget left of the scrollbar and the minimap, which take `right_margin`.
pub(super) fn layout_inspection_widget(
    editor: &Entity<Editor>,
    bounds: Bounds<Pixels>,
    right_margin: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    let compact = bounds.size.width < COMPACT_BELOW_WIDTH;
    let mut widget = editor.update(cx, |editor, cx| {
        editor.render_inspection_widget(compact, cx)
    })?;
    let widget_size = widget.layout_as_root(
        size(
            gpui::AvailableSpace::MinContent,
            gpui::AvailableSpace::MinContent,
        ),
        window,
        cx,
    );
    let margin = px(4.);
    let origin = gpui::point(
        bounds.right() - right_margin - margin - widget_size.width,
        bounds.top() + margin,
    );
    widget.prepaint_at(origin, window, cx);
    Some(widget)
}

#[cfg(test)]
pub(crate) mod tests {
    use fs::FakeFs;
    use gpui::{TestAppContext, VisualTestContext};
    use language::{Capability, Diagnostic, DiagnosticEntry, DiagnosticSet};
    use lsp::LanguageServerId;
    use multi_buffer::{MultiBuffer, PathKey};
    use project::Project;
    use serde_json::json;
    use text::{Point, PointUtf16};
    use util::path;
    use workspace::Workspace;

    use super::*;
    use crate::editor_tests::init_test;

    pub(crate) async fn open(
        cx: &mut TestAppContext,
        text: &str,
    ) -> (Entity<Editor>, Entity<Project>, VisualTestContext) {
        init_test(cx, |_| {});
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/project"), json!({ "main.rs": text }))
            .await;
        let project = Project::test(fs, [path!("/project").as_ref()], cx).await;
        project.read_with(cx, |project, _| {
            project.languages().add(languages::language(
                "rust",
                tree_sitter_rust::LANGUAGE.into(),
            ));
        });
        let (workspace, visual) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));
        let mut cx = visual.clone();
        let worktree_id = project.read_with(&cx, |project, cx| {
            project
                .worktrees(cx)
                .next()
                .expect("a worktree")
                .read(cx)
                .id()
        });
        let editor = workspace
            .update_in(&mut cx, |workspace, window, cx| {
                workspace.open_path(
                    (worktree_id, util::rel_path::rel_path("main.rs")),
                    None,
                    true,
                    window,
                    cx,
                )
            })
            .await
            .expect("the file opens")
            .downcast::<Editor>()
            .expect("the file opens in an editor");
        settle(&mut cx);
        (editor, project, cx)
    }

    pub(crate) fn settle(cx: &mut VisualTestContext) {
        for _ in 0..3 {
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(1));
        }
        cx.run_until_parked();
    }

    fn counts(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> Option<ProblemCounts> {
        editor.read_with(cx, |editor, _| editor.problem_counter.counts)
    }

    fn set_diagnostics(
        editor: &Entity<Editor>,
        severities: &[(DiagnosticSeverity, bool)],
        cx: &mut VisualTestContext,
    ) {
        let buffer = editor.read_with(cx, |editor, cx| {
            editor.buffer().read(cx).as_singleton().expect("one buffer")
        });
        buffer.update(cx, |buffer, cx| {
            let entries =
                severities
                    .iter()
                    .enumerate()
                    .map(|(group_id, (severity, is_unnecessary))| {
                        DiagnosticEntry::new(
                            PointUtf16::new(0, 0)..PointUtf16::new(0, 2),
                            Diagnostic {
                                severity: *severity,
                                is_unnecessary: *is_unnecessary,
                                is_primary: true,
                                group_id,
                                message: "a problem".into(),
                                ..Diagnostic::default()
                            },
                        )
                    });
            let diagnostics = DiagnosticSet::new(entries, &buffer.text_snapshot());
            buffer.update_diagnostics(LanguageServerId(0), diagnostics, cx);
        });
        settle(cx);
    }

    #[gpui::test]
    async fn test_counts_problems_and_recounts_after_fixes(cx: &mut TestAppContext) {
        let (editor, _, mut cx) = open(cx, "fn run() {}\n// a mesage\n").await;
        assert_eq!(
            counts(&editor, &mut cx),
            Some(ProblemCounts {
                typos: 1,
                ..ProblemCounts::default()
            })
        );

        set_diagnostics(
            &editor,
            &[
                (DiagnosticSeverity::ERROR, false),
                (DiagnosticSeverity::ERROR, false),
                (DiagnosticSeverity::WARNING, false),
                (DiagnosticSeverity::INFORMATION, false),
                (DiagnosticSeverity::HINT, false),
                (DiagnosticSeverity::WARNING, true),
            ],
            &mut cx,
        );
        assert_eq!(
            counts(&editor, &mut cx),
            Some(ProblemCounts {
                errors: 2,
                warnings: 1,
                weak_warnings: 1,
                typos: 1,
            })
        );

        let widget = cx.debug_bounds("INSPECTIONS").expect("the widget is drawn");
        let editor_bounds = editor.read_with(&cx, |editor, _| {
            *editor.last_bounds().expect("the editor is drawn")
        });
        assert!(widget.right() < editor_bounds.right());
        assert!(widget.left() > editor_bounds.center().x);
        assert_eq!(widget.top(), editor_bounds.top() + px(4.));

        set_diagnostics(&editor, &[], &mut cx);
        editor.update_in(&mut cx, |editor, window, cx| {
            let text = editor.text(cx).replace("mesage", "message");
            editor.set_text(text, window, cx);
        });
        settle(&mut cx);
        assert_eq!(counts(&editor, &mut cx), Some(ProblemCounts::default()));
    }

    #[gpui::test]
    async fn test_counts_only_in_a_full_editor_of_one_file(cx: &mut TestAppContext) {
        let (editor, project, mut cx) = open(cx, "fn run() {}\n").await;
        let buffer = editor.read_with(&cx, |editor, cx| {
            editor.buffer().read(cx).as_singleton().expect("one buffer")
        });
        if let Some(minimap) = editor.read_with(&cx, |editor, _| editor.minimap().cloned()) {
            assert_eq!(counts(&minimap, &mut cx), None);
        }

        let others = cx.update(|window, cx| {
            let multi_buffer = cx.new(|cx| {
                let mut multi_buffer = MultiBuffer::new(Capability::ReadWrite);
                multi_buffer.set_excerpts_for_path(
                    PathKey::for_buffer(&buffer, cx),
                    buffer.clone(),
                    [Point::zero()..Point::new(0, 3)],
                    0,
                    cx,
                );
                multi_buffer
            });
            [
                cx.new(|cx| {
                    Editor::for_multibuffer(multi_buffer, Some(project.clone()), window, cx)
                }),
                cx.new(|cx| Editor::single_line(window, cx)),
                cx.new(|cx| Editor::auto_height(1, 4, window, cx)),
                // A full editor whose text is not a file, like a commit message or a console.
                cx.new(|cx| Editor::multi_line(window, cx)),
            ]
        });
        for other in others {
            other.update(&mut cx, |editor, cx| editor.refresh_problem_counts(cx));
            settle(&mut cx);
            assert_eq!(counts(&other, &mut cx), None);
        }
    }
}
