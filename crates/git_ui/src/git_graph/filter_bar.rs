use super::*;
use theme_settings::ThemeSettings;
use ui::ButtonLike;

const FILTER_GAP: f32 = 4.;
const TEXT_FILTER_MIN_WIDTH: f32 = 100.;
const OVERFLOW_BUTTON_WIDTH: f32 = 20.;
/// Longer values are cut off.
const VALUE_MAX_WIDTH: f32 = 130.;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Filter {
    Branch,
    User,
    Date,
    Paths,
}

impl Filter {
    fn name(self) -> &'static str {
        match self {
            Self::Branch => "Branch",
            Self::User => "User",
            Self::Date => "Date",
            Self::Paths => "Paths",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Branch => "git-log-branch-filter",
            Self::User => "git-log-user-filter",
            Self::Date => "git-log-date-filter",
            Self::Paths => "git-log-paths-filter",
        }
    }

    fn menu(self, graph: &WeakEntity<GitGraph>, menu: ContextMenu, cx: &mut App) -> ContextMenu {
        match self {
            Self::Branch => branch_menu(graph, menu, cx),
            Self::User => user_menu(graph, menu, cx),
            Self::Date => date_menu(graph, menu, cx),
            Self::Paths => paths_menu(graph, menu, cx),
        }
    }
}

/// How many filters, from the first, stay in a row `available` wide. The others go behind the
/// button for more filters, which needs room of its own.
fn fitting_filters(widths: &[f32], available: f32) -> usize {
    let width_of = |count: usize| {
        widths
            .iter()
            .take(count)
            .map(|width| width + FILTER_GAP)
            .sum::<f32>()
    };
    if width_of(widths.len()) <= available {
        return widths.len();
    }
    let available = available - OVERFLOW_BUTTON_WIDTH - FILTER_GAP;
    (0..widths.len())
        .rev()
        .find(|&count| width_of(count) <= available)
        .unwrap_or_default()
}

fn branch_menu(graph: &WeakEntity<GitGraph>, menu: ContextMenu, cx: &mut App) -> ContextMenu {
    let Ok((branches, current_source)) = graph.read_with(cx, |this, cx| {
        let branches = this
            .get_repository(cx)
            .map(|repository| {
                repository
                    .read(cx)
                    .branch_list
                    .iter()
                    .filter(|branch| !branch.is_remote())
                    .map(|branch| branch.name().to_string())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        (branches, this.log_source.clone())
    }) else {
        return menu;
    };
    let entry = |menu: ContextMenu, label: SharedString, source: LogSource| {
        let graph = graph.clone();
        menu.toggleable_entry(
            label,
            current_source == source,
            IconPosition::Start,
            None,
            move |_, cx| {
                graph
                    .update(cx, |this, cx| this.set_log_source(source.clone(), cx))
                    .log_err();
            },
        )
    };
    let menu = entry(menu, "All Branches".into(), LogSource::All);
    let mut menu = entry(menu, "HEAD".into(), LogSource::Branch("HEAD".into()));
    if !branches.is_empty() {
        menu = menu.separator();
    }
    for name in branches {
        let source = LogSource::Branch(name.clone().into());
        menu = entry(menu, name.into(), source);
    }
    menu
}

fn user_menu(graph: &WeakEntity<GitGraph>, menu: ContextMenu, cx: &mut App) -> ContextMenu {
    let Ok((authors, selected_user)) = graph.update(cx, |this, cx| {
        (this.collect_loaded_authors(cx), this.user_filter.clone())
    }) else {
        return menu;
    };
    let entry = |menu: ContextMenu, label: SharedString, user: Option<SharedString>| {
        let graph = graph.clone();
        menu.toggleable_entry(
            label,
            selected_user == user,
            IconPosition::Start,
            None,
            move |_, cx| {
                graph
                    .update(cx, |this, cx| this.set_user_filter(user.clone(), cx))
                    .log_err();
            },
        )
    };
    let mut menu = entry(menu, "All Users".into(), None);
    if !authors.is_empty() {
        menu = menu.separator();
    }
    for author in authors {
        menu = entry(menu, author.clone(), Some(author));
    }
    menu
}

fn date_menu(graph: &WeakEntity<GitGraph>, menu: ContextMenu, cx: &mut App) -> ContextMenu {
    let Ok(selected_date) = graph.read_with(cx, |this, _| this.date_filter) else {
        return menu;
    };
    let entry = |menu: ContextMenu, label: &'static str, date: Option<DateFilter>| {
        let graph = graph.clone();
        menu.toggleable_entry(
            label,
            selected_date == date,
            IconPosition::Start,
            None,
            move |_, cx| {
                graph
                    .update(cx, |this, cx| this.set_date_filter(date, cx))
                    .log_err();
            },
        )
    };
    let mut menu = entry(menu, "Any Date", None).separator();
    for filter in DateFilter::ALL {
        menu = entry(menu, filter.label(), Some(filter));
    }
    menu
}

fn paths_menu(graph: &WeakEntity<GitGraph>, menu: ContextMenu, cx: &mut App) -> ContextMenu {
    let Ok((selected_path, current_files)) = graph.read_with(cx, |this, _| {
        let selected_path = match &this.log_source {
            LogSource::Path(path) => Some(path.as_unix_str().to_string()),
            _ => None,
        };
        let current_files = this
            .selected_commit_diff
            .as_ref()
            .map(|diff| {
                diff.files
                    .iter()
                    .take(20)
                    .map(|file| file.path.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        (selected_path, current_files)
    }) else {
        return menu;
    };
    let mut menu = menu.toggleable_entry(
        "All Paths",
        selected_path.is_none(),
        IconPosition::Start,
        None,
        {
            let graph = graph.clone();
            move |_, cx| {
                graph
                    .update(cx, |this, cx| this.clear_path_filter(cx))
                    .log_err();
            }
        },
    );
    if !current_files.is_empty() {
        menu = menu.separator();
    }
    for path in current_files {
        let label = path.as_unix_str().to_string();
        let is_selected = selected_path.as_deref() == Some(label.as_str());
        let graph = graph.clone();
        menu = menu.toggleable_entry(
            label,
            is_selected,
            IconPosition::Start,
            None,
            move |_, cx| {
                graph
                    .update(cx, |this, cx| {
                        if !matches!(this.log_source, LogSource::Path(_)) {
                            this.paths_restore_source = Some(this.log_source.clone());
                        }
                        this.set_log_source(LogSource::Path(path.clone()), cx);
                    })
                    .log_err();
            },
        );
    }
    menu
}

impl GitGraph {
    fn set_user_filter(&mut self, user: Option<SharedString>, cx: &mut Context<Self>) {
        self.user_filter = user;
        self.recompute_filtered_indices(cx);
        self.remember_filters(cx);
        cx.notify();
    }

    fn set_date_filter(&mut self, date: Option<DateFilter>, cx: &mut Context<Self>) {
        self.date_filter = date;
        self.recompute_filtered_indices(cx);
        self.remember_filters(cx);
        cx.notify();
    }

    fn clear_path_filter(&mut self, cx: &mut Context<Self>) {
        let restore = self.paths_restore_source.take().unwrap_or(LogSource::All);
        self.set_log_source(restore, cx);
    }

    fn clear_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        match filter {
            Filter::Branch => self.set_log_source(LogSource::All, cx),
            Filter::User => self.set_user_filter(None, cx),
            Filter::Date => self.set_date_filter(None, cx),
            Filter::Paths => self.clear_path_filter(cx),
        }
    }

    fn filter_value(&self, filter: Filter) -> Option<SharedString> {
        match filter {
            Filter::Branch => self.branch_filter_label(),
            Filter::User => self.user_filter.clone(),
            Filter::Date => self.date_filter.map(|date| date.label().into()),
            Filter::Paths => match &self.log_source {
                LogSource::Path(path) => Some(path.as_unix_str().to_string().into()),
                _ => None,
            },
        }
    }

    fn filter_menu_handle(&self, filter: Filter) -> PopoverMenuHandle<ContextMenu> {
        match filter {
            Filter::Branch => self.branch_filter_menu_handle.clone(),
            Filter::User => self.user_filter_menu_handle.clone(),
            Filter::Date => self.date_filter_menu_handle.clone(),
            Filter::Paths => self.paths_filter_menu_handle.clone(),
        }
    }

    /// The fill of a filter in use: the selected toolbar button of the reference design, for
    /// which the themes have no colour of its own.
    fn filter_fill(cx: &App) -> Hsla {
        if cx.theme().appearance().is_light() {
            cx.theme().colors().element_selected
        } else {
            cx.theme().colors().border_selected
        }
    }

    fn render_filter_button(
        &self,
        filter: Filter,
        value: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let graph = cx.weak_entity();
        let label = h_flex()
            .pl(spec_rems(4.))
            .pr(spec_rems(2.))
            .gap(spec_rems(3.))
            .map(|this| match &value {
                Some(value) => this
                    .child(Label::new(format!("{}:", filter.name())).single_line())
                    .child(
                        div()
                            .max_w(spec_rems(VALUE_MAX_WIDTH))
                            .child(Label::new(value.clone()).truncate()),
                    ),
                None => this.child(Label::new(filter.name()).single_line()).child(
                    Icon::new(IconName::ChevronDown)
                        .size(IconSize::Custom(spec_rems(12.)))
                        .color(Color::Muted),
                ),
            });
        h_flex()
            .flex_none()
            .h(spec_rems(24.))
            .rounded(px(4.))
            .when(value.is_some(), |this| this.bg(Self::filter_fill(cx)))
            .child(
                PopoverMenu::new(filter.id())
                    .with_handle(self.filter_menu_handle(filter))
                    .trigger(
                        ButtonLike::new(SharedString::from(format!("{}-trigger", filter.id())))
                            .child(label),
                    )
                    .menu({
                        let graph = graph.clone();
                        move |window, cx| {
                            let graph = graph.clone();
                            Some(ContextMenu::build(window, cx, move |menu, _, cx| {
                                filter.menu(&graph, menu, cx)
                            }))
                        }
                    })
                    .anchor(Anchor::TopLeft),
            )
            .when(value.is_some(), |this| {
                this.child(
                    IconButton::new(
                        SharedString::from(format!("{}-clear", filter.id())),
                        IconName::Close,
                    )
                    .shape(ui::IconButtonShape::Square)
                    .size(ButtonSize::Compact)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Muted)
                    .on_click(cx.listener(move |this, _, _, cx| this.clear_filter(filter, cx))),
                )
            })
            .into_any_element()
    }

    /// The text filter and as many of the other filters as the row has room for.
    fn render_filter_controls(
        &mut self,
        width: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let filters: &[Filter] = if self.is_comparison {
            &[Filter::User, Filter::Date]
        } else {
            &[Filter::Branch, Filter::User, Filter::Date, Filter::Paths]
        };
        let values = filters
            .iter()
            .map(|&filter| (filter, self.filter_value(filter)))
            .collect::<Vec<_>>();

        let pixel = spec_rems(1.).to_pixels(window.rem_size());
        let font = ThemeSettings::get_global(cx).ui_font.clone();
        let font_size = TextSize::Default.rems(cx).to_pixels(window.rem_size());
        let text_width = |text: String, window: &Window| {
            let run = gpui::TextRun {
                len: text.len(),
                font: font.clone(),
                color: gpui::black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            window
                .text_system()
                .shape_line(text.into(), font_size, &[run], None)
                .width
                / pixel
        };
        let widths = values
            .iter()
            .map(|(filter, value)| match value {
                // Paddings, the gap and the button that clears the filter.
                Some(value) => {
                    text_width(format!("{}:", filter.name()), window)
                        + text_width(value.to_string(), window).min(VALUE_MAX_WIDTH)
                        + 37.
                }
                // Paddings, the gap and the chevron.
                None => text_width(filter.name().to_string(), window) + 29.,
            })
            .collect::<Vec<_>>();
        let shown = fitting_filters(&widths, width / pixel - TEXT_FILTER_MIN_WIDTH);
        let (visible, hidden) = values.split_at(shown.min(values.len()));

        let overflow = (!hidden.is_empty()).then(|| {
            let graph = cx.weak_entity();
            let hidden = hidden.to_vec();
            let holds_filter_in_use = hidden.iter().any(|(_, value)| value.is_some());
            div()
                .flex_none()
                .rounded(px(4.))
                .when(holds_filter_in_use, |this| this.bg(Self::filter_fill(cx)))
                .child(
                    PopoverMenu::new("git-log-more-filters")
                        .trigger_with_tooltip(
                            IconButton::new("git-log-more-filters-trigger", IconName::ChevronRight)
                                .shape(ui::IconButtonShape::Square)
                                .size(ButtonSize::Compact)
                                .icon_size(IconSize::Medium),
                            Tooltip::text("More Filters"),
                        )
                        .menu(move |window, cx| {
                            let graph = graph.clone();
                            let hidden = hidden.clone();
                            Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                                for (filter, value) in hidden {
                                    let label = match value {
                                        Some(value) => format!("{}: {value}", filter.name()),
                                        None => filter.name().to_string(),
                                    };
                                    let graph = graph.clone();
                                    menu = menu.submenu(label, move |menu, _, cx| {
                                        filter.menu(&graph, menu, cx)
                                    });
                                }
                                menu
                            }))
                        })
                        .anchor(Anchor::TopLeft),
                )
        });

        let visible = visible.to_vec();
        h_flex()
            .size_full()
            .gap(spec_rems(FILTER_GAP))
            .child(self.render_text_filter(window, cx))
            .children(
                visible
                    .into_iter()
                    .map(|(filter, value)| self.render_filter_button(filter, value, cx)),
            )
            .children(overflow)
            .into_any_element()
    }

    fn render_text_filter(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let query_focus_handle = self
            .search_state
            .editor
            .focus_handle(cx)
            .tab_index(1)
            .tab_stop(true);
        let focused = query_focus_handle.is_focused(window);
        h_flex()
            .h(spec_rems(27.))
            .flex_1()
            .max_w(spec_rems(260.))
            .min_w(spec_rems(TEXT_FILTER_MIN_WIDTH))
            .px_1p5()
            .gap_1()
            .items_center()
            .track_focus(&query_focus_handle)
            .border_1()
            .border_color(if focused {
                colors.border_focused
            } else {
                colors.border_variant
            })
            .rounded(px(4.))
            .bg(colors.toolbar_background)
            .on_action(cx.listener(Self::confirm_search))
            .child(
                Icon::new(IconName::MagnifyingGlass)
                    .size(IconSize::Medium)
                    .color(Color::Muted),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(self.search_state.editor.clone()),
            )
            .child(
                IconButton::new("git-log-search-regex", IconName::Regex)
                    .shape(ui::IconButtonShape::Square)
                    .icon_size(IconSize::Small)
                    .toggle_state(self.search_regex)
                    .tooltip(Tooltip::text("Regex"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.search_regex = !this.search_regex;
                        this.recompute_filtered_indices(cx);
                        cx.notify();
                    })),
            )
            .child(
                IconButton::new("git-log-search-case-sensitive", IconName::CaseSensitive)
                    .shape(ui::IconButtonShape::Square)
                    .icon_size(IconSize::Small)
                    .toggle_state(self.search_state.case_sensitive)
                    .tooltip(Tooltip::text("Match Case"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.search_state.case_sensitive = !this.search_state.case_sensitive;
                        if this.search_regex {
                            this.recompute_filtered_indices(cx);
                        } else {
                            this.search_state.state.next_state();
                        }
                        cx.notify();
                    })),
            )
    }

    pub(super) fn render_embedded_filter_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let graph = cx.weak_entity();
        h_flex()
            .key_context("GitGraphSearchBar")
            .tab_index(1)
            .tab_group()
            .tab_stop(false)
            .w_full()
            .flex_none()
            .flex_wrap()
            .min_h(spec_rems(32.))
            .py(spec_rems(2.))
            .pl(spec_rems(6.))
            .pr(spec_rems(8.))
            .gap_x(spec_rems(FILTER_GAP))
            .gap_y(spec_rems(2.))
            .items_center()
            .child(
                // The filters are chosen by the width that this row gets.
                container_query(move |size, window, cx| {
                    graph
                        .update(cx, |graph, cx| {
                            graph.render_filter_controls(size.width, window, cx)
                        })
                        .unwrap_or_else(|_| gpui::Empty.into_any_element())
                })
                .h(spec_rems(28.))
                .w_auto()
                .flex_grow(1.)
                .flex_basis(spec_rems(260.))
                .min_w_0(),
            )
            .child(self.render_filter_actions(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_that_do_not_fit_make_room_for_the_button_for_more() {
        let widths = [100., 60., 60., 60.];
        assert_eq!(fitting_filters(&widths, 296.), 4);
        assert_eq!(fitting_filters(&widths, 295.), 3);
        assert_eq!(fitting_filters(&widths, 192.), 2);
        assert_eq!(fitting_filters(&widths, 191.), 1);
        assert_eq!(fitting_filters(&widths, 50.), 0);
        assert_eq!(fitting_filters(&[], 0.), 0);
    }
}
