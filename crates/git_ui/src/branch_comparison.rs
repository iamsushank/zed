use crate::{branch_operations::NamedRevision, git_graph::GitGraph};
use git::repository::LogSource;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Window,
};
use project::git_store::{Repository, RepositoryId};
use ui::prelude::*;
use workspace::{
    Workspace,
    item::{Item, ItemEvent},
};

/// The commits that only one of two branches has, for both of them.
pub(crate) struct BranchComparison {
    repository: RepositoryId,
    current: NamedRevision,
    target: NamedRevision,
    incoming: Entity<GitGraph>,
    outgoing: Entity<GitGraph>,
}

impl BranchComparison {
    pub fn open(
        workspace: &mut Workspace,
        repository: Entity<Repository>,
        current: NamedRevision,
        target: NamedRevision,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let repository = repository.read(cx).id;
        let existing = workspace.items_of_type::<Self>(cx).find(|item| {
            let item = item.read(cx);
            item.repository == repository && item.current == current && item.target == target
        });
        if let Some(existing) = existing {
            workspace.activate_item(&existing, true, true, window, cx);
            return;
        }
        let git_store = workspace.project().read(cx).git_store().clone();
        let handle = workspace.weak_handle();
        let comparison = cx.new(|cx| {
            let mut log = |from: &NamedRevision, to: &NamedRevision| {
                let range = format!("{}..{}", from.reference, to.reference);
                cx.new(|cx| {
                    GitGraph::new_comparison(
                        repository,
                        git_store.clone(),
                        handle.clone(),
                        LogSource::Branch(range.into()),
                        window,
                        cx,
                    )
                })
            };
            let incoming = log(&current, &target);
            let outgoing = log(&target, &current);
            Self {
                repository,
                current,
                target,
                incoming,
                outgoing,
            }
        });
        workspace.add_item_to_active_pane(Box::new(comparison), None, true, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn logs(&self) -> [&Entity<GitGraph>; 2] {
        [&self.incoming, &self.outgoing]
    }
}

fn only_in(revision: &NamedRevision, other: &NamedRevision) -> String {
    format!("In {}, not in {}", revision.name, other.name)
}

impl EventEmitter<ItemEvent> for BranchComparison {}

impl Focusable for BranchComparison {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.incoming.focus_handle(cx)
    }
}

impl Item for BranchComparison {
    type Event = ItemEvent;

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::DiffSplit))
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        format!("Compare {} with {}", self.current.name, self.target.name).into()
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        f(*event)
    }
}

impl Render for BranchComparison {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().colors().border;
        let log = |title: String, graph: &Entity<GitGraph>| {
            v_flex()
                .flex_1()
                .min_h_0()
                .child(
                    h_flex()
                        .px_2()
                        .py_1()
                        .border_b_1()
                        .border_color(border)
                        .child(Label::new(title).size(LabelSize::Small)),
                )
                .child(div().flex_1().min_h_0().child(graph.clone()))
        };
        v_flex()
            .size_full()
            .child(log(only_in(&self.target, &self.current), &self.incoming))
            .child(
                log(only_in(&self.current, &self.target), &self.outgoing)
                    .border_t_1()
                    .border_color(border),
            )
    }
}
