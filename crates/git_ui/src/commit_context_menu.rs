use crate::{
    branch_operations::{BranchOperations, NamedRevision},
    commit_view::CommitView,
    git_graph::{CommitRelation, GitGraph},
};
use git::{
    BuildCommitPermalinkParams, GitHostingProviderRegistry, Oid, operation::CommitOperation,
    parse_git_remote_url, rebase::RebaseAction, repository::Branch,
};
use gpui::{
    Action, ClipboardItem, Entity, FocusHandle, KeyContext, SharedString, WeakEntity, Window,
    actions,
};
use project::{GIT_COMMAND_TASK_TAG, git_store::Repository};
use std::sync::Arc;
use task::{TaskContext, TaskVariables, VariableName};
use ui::{Color, ContextMenu, ContextMenuEntry, IconName, IconPosition, prelude::*};
use util::ResultExt as _;
use workspace::Workspace;

actions!(
    git_graph,
    [
        /// Copies the SHA of the selected commit to the clipboard.
        CopyCommitSha,
        /// Copies a tag from the selected commit to the clipboard.
        CopyCommitTag,
        /// Opens the commit view for the selected commit.
        OpenCommitView,
    ]
);

const COMMIT_TAG_LIST_WIDTH_IN_REMS: Rems = rems(10.);
pub(crate) const CUSTOM_GIT_COMMANDS_DOCS_SLUG: &str = "tasks#custom-git-commands";

pub(crate) struct CommitContextMenuData {
    pub(crate) sha: Oid,
    pub(crate) parents: Vec<Oid>,
    pub(crate) tag_names: Vec<SharedString>,
}

#[derive(Clone)]
pub(crate) enum CommitContextMenuSource {
    GitGraph(WeakEntity<GitGraph>),
    GitPanel,
}

/// An entry that does something with the repository.
fn operation_entry(
    label: impl Into<SharedString>,
    operations: &BranchOperations,
    run: impl Fn(&BranchOperations, &mut Window, &mut App) + 'static,
) -> ContextMenuEntry {
    let operations = operations.clone();
    ContextMenuEntry::new(label).handler(move |window, cx| run(&operations, window, cx))
}

/// The branches other than the current one that point to `commit`, local ones first.
fn branches_at(repository: &Repository, commit: Oid) -> Vec<Branch> {
    let commit = commit.to_string();
    let mut branches = repository
        .branch_list
        .iter()
        .filter(|branch| {
            !branch.is_head
                && !(branch.is_remote() && branch.name().ends_with("/HEAD"))
                && branch
                    .most_recent_commit
                    .as_ref()
                    .is_some_and(|tip| tip.sha.as_ref() == commit)
        })
        .cloned()
        .collect::<Vec<_>>();
    branches.sort_by(|left, right| {
        (left.is_remote(), left.name()).cmp(&(right.is_remote(), right.name()))
    });
    branches
}

/// The page of the commit on the site that hosts the repository.
fn commit_url(
    repository: &Repository,
    commit: Oid,
    hosts: Arc<GitHostingProviderRegistry>,
) -> Option<String> {
    let (host, remote) = parse_git_remote_url(hosts, &repository.default_remote_url()?)?;
    let sha = commit.to_string();
    let url = host.build_commit_permalink(&remote, BuildCommitPermalinkParams { sha: &sha });
    Some(url.to_string())
}

fn branch_menu(
    menu: ContextMenu,
    branch: &Branch,
    current: &str,
    operations: &BranchOperations,
) -> ContextMenu {
    let revision = NamedRevision::branch(branch);
    let name = revision.name.clone();
    let entry = |label: String,
                 run: fn(&BranchOperations, NamedRevision, &mut Window, &mut App)| {
        let revision = revision.clone();
        operation_entry(label, operations, move |operations, window, cx| {
            run(operations, revision.clone(), window, cx)
        })
    };
    menu.when(!branch.is_remote(), |menu| {
        menu.item(entry(
            "Checkout".into(),
            |operations, branch, window, cx| {
                operations.checkout_local_branch(branch.name.to_string(), window, cx)
            },
        ))
        .separator()
    })
    .item(entry(
        format!("Compare with '{current}'"),
        BranchOperations::compare_with_current,
    ))
    .item(entry(
        "Show Diff with Working Tree".into(),
        BranchOperations::show_working_tree_diff,
    ))
    .separator()
    .item(entry(
        format!("Rebase '{current}' onto '{name}'"),
        BranchOperations::rebase_current_onto,
    ))
    .item(entry(
        format!("Merge '{name}' into '{current}'"),
        BranchOperations::merge_into_current,
    ))
    .when(!branch.is_remote(), |menu| {
        let branch = branch.clone();
        menu.separator().item(operation_entry(
            "Push…",
            operations,
            move |operations, window, cx| operations.push_branch(branch.clone(), window, cx),
        ))
    })
}

fn add_branch_menus(
    mut menu: ContextMenu,
    branches: Vec<Branch>,
    current: &str,
    operations: &BranchOperations,
) -> ContextMenu {
    for branch in branches {
        let operations = operations.clone();
        let current = current.to_string();
        menu = menu.submenu(format!("Branch '{}'", branch.name()), move |menu, _, _| {
            branch_menu(menu, &branch, &current, &operations)
        });
    }
    menu
}

fn is_local_project(workspace: &WeakEntity<Workspace>, cx: &App) -> bool {
    workspace
        .upgrade()
        .is_some_and(|workspace| workspace.read(cx).project().read(cx).is_local())
}

pub(crate) struct SelectedCommit {
    pub(crate) sha: Oid,
    pub(crate) is_merge: bool,
}

/// The menu for several commits, newest first. What works on one commit only is disabled, and
/// what edits one commit is left out.
pub(crate) fn commits_context_menu(
    commits: Vec<SelectedCommit>,
    focus_handle: FocusHandle,
    repository: Option<WeakEntity<Repository>>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    let is_local = is_local_project(&workspace, cx);
    let operations = repository
        .as_ref()
        .and_then(WeakEntity::upgrade)
        .map(|repository| BranchOperations {
            workspace,
            repository,
        });
    let has_merge = commits.iter().any(|commit| commit.is_merge);
    let shas = commits.iter().map(|commit| commit.sha).collect::<Vec<_>>();

    ContextMenu::build(window, cx, move |menu, _, _| {
        let revisions = shas
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" ");
        let menu = menu.context(focus_handle).entry(
            "Copy Revision Number",
            Some(CopyCommitSha.boxed_clone()),
            move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(revisions.clone())),
        );
        let Some(operations) = operations.clone() else {
            return menu;
        };
        let entry =
            |label: &'static str, run: fn(&BranchOperations, Vec<Oid>, &mut Window, &mut App)| {
                let shas = shas.clone();
                operation_entry(label, &operations, move |operations, window, cx| {
                    run(operations, shas.clone(), window, cx)
                })
            };
        let unavailable = |label: &'static str| ContextMenuEntry::new(label).disabled(true);
        menu.item(entry(
            "Copy Commit Message",
            BranchOperations::copy_messages,
        ))
        .when(is_local, |menu| {
            menu.item(entry(
                "Create Patch…",
                BranchOperations::show_create_patch_dialog,
            ))
            .item(
                entry("Cherry-Pick", |operations, commits, window, cx| {
                    operations.apply_several(CommitOperation::CherryPick, commits, window, cx)
                })
                .icon(IconName::GitCherryPick)
                .disabled(has_merge),
            )
            .separator()
            .item(unavailable("Show Repository at Revision"))
            .item(unavailable("Compare with Local"))
            .separator()
            .item(unavailable("Reset Current Branch to Here…"))
            .item(
                entry("Revert Commit", |operations, commits, window, cx| {
                    operations.apply_several(CommitOperation::Revert, commits, window, cx)
                })
                .disabled(has_merge),
            )
            .separator()
            .item(entry("Drop Commits", BranchOperations::drop_commits))
            .item(entry(
                "Squash Commits…",
                BranchOperations::show_squash_dialog,
            ))
            .item(unavailable("Push All up to Here…"))
        })
        .separator()
        .item(unavailable("New Branch…"))
        .item(unavailable("New Tag…"))
    })
}

pub(crate) fn commit_context_menu(
    commit: CommitContextMenuData,
    source: CommitContextMenuSource,
    ref_name: Option<SharedString>,
    focus_handle: FocusHandle,
    key_context: Option<KeyContext>,
    repository: Option<WeakEntity<Repository>>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    let sha = commit.sha;
    let sha_short = sha.display_short();
    let git_tasks = git_context_menu_tasks(
        git_task_context(&repository, sha, ref_name.as_deref(), cx),
        &workspace,
        cx,
    );
    let operations = repository
        .as_ref()
        .and_then(WeakEntity::upgrade)
        .map(|repository| BranchOperations {
            workspace: workspace.clone(),
            repository,
        });
    let is_merge = commit.parents.len() > 1;
    // Rewriting history and reading old files are not sent to a remote host yet.
    let is_local = is_local_project(&workspace, cx);
    let mut branches = Vec::new();
    let mut current_branch = None;
    let mut can_undo = false;
    let mut url = None;
    if let Some(operations) = &operations {
        let hosts = GitHostingProviderRegistry::default_global(cx);
        let repository = operations.repository.read(cx);
        branches = branches_at(repository, sha);
        current_branch = repository
            .branch
            .as_ref()
            .map(|branch| branch.name().to_string());
        can_undo = !is_merge
            && repository.operation.is_none()
            && repository
                .head_commit
                .as_ref()
                .is_some_and(|head| head.sha.as_ref() == sha.to_string());
        url = commit_url(repository, sha, hosts);
    }
    let graph = match &source {
        CommitContextMenuSource::GitGraph(graph) => Some(graph.clone()),
        CommitContextMenuSource::GitPanel => None,
    };

    ContextMenu::build(window, cx, move |context_menu, _, _| {
        context_menu
            .when_some(key_context.clone(), |menu, key_context| {
                menu.parent_key_context(key_context)
            })
            .context(focus_handle)
            .when_some(ref_name.clone(), |menu, ref_name| {
                menu.header(format!("Ref {ref_name}"))
            })
            .entry("View Diff", Some(OpenCommitView.boxed_clone()), {
                let repository = repository.clone();
                let workspace = workspace.clone();
                move |window, cx| {
                    let Some(repository) = repository.clone() else {
                        return;
                    };
                    CommitView::open(
                        sha.to_string(),
                        repository,
                        workspace.clone(),
                        Default::default(),
                        window,
                        cx,
                    );
                }
            })
            .entry(
                "Copy Revision Number",
                Some(CopyCommitSha.boxed_clone()),
                move |_window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(sha.to_string()));
                },
            )
            .when_some(operations.clone(), |menu, operations| {
                menu.item(operation_entry(
                    "Copy Commit Message",
                    &operations,
                    move |operations, window, cx| operations.copy_message(sha, window, cx),
                ))
            })
            .when_some(ref_name.clone(), |menu, ref_name| {
                menu.entry("Copy Ref Name", None, move |_window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(ref_name.to_string()));
                })
            })
            .when(ref_name.is_none(), |menu| {
                let copy_tag_label = "Copy Tag";
                match commit.tag_names.as_slice() {
                    [] => menu,
                    [tag_name] => {
                        let tag_name = tag_name.clone();
                        menu.entry(
                            format!("{copy_tag_label}: {tag_name}"),
                            Some(CopyCommitTag.boxed_clone()),
                            move |_window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    tag_name.to_string(),
                                ));
                            },
                        )
                    }
                    tag_names => {
                        let tag_names = tag_names.to_vec();
                        menu.submenu(copy_tag_label, move |menu, _window, _cx| {
                            let mut menu = menu.fixed_width(COMMIT_TAG_LIST_WIDTH_IN_REMS.into());

                            for tag_name in tag_names.clone() {
                                let tag_name_to_copy = tag_name.clone();
                                menu = menu.entry(tag_name, None, move |_window, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        tag_name_to_copy.to_string(),
                                    ));
                                });
                            }
                            menu
                        })
                    }
                }
            })
            .when_some(operations.clone(), |menu, operations| {
                let run = |label: &'static str, operation| {
                    operation_entry(label, &operations, move |operations, window, cx| {
                        operations.run_on_commit(operation, sha, window, cx)
                    })
                };
                let local_branches = branches
                    .iter()
                    .filter(|branch| !branch.is_remote())
                    .map(|branch| branch.name().to_string())
                    .collect::<Vec<_>>();
                let checkout_revision = {
                    let operations = operations.clone();
                    move |label: String| {
                        operation_entry(label, &operations, move |operations, window, cx| {
                            operations.checkout_commit(sha, window, cx)
                        })
                    }
                };
                let revision = sha_short.clone();
                let current = current_branch.clone().unwrap_or_else(|| "HEAD".to_string());

                let menu = menu
                    .when(is_local, |menu| {
                        menu.item(operation_entry(
                            "Create Patch…",
                            &operations,
                            move |operations, window, cx| {
                                operations.show_create_patch_dialog(vec![sha], window, cx)
                            },
                        ))
                    })
                    .item(
                        run("Cherry-Pick", CommitOperation::CherryPick)
                            .icon(IconName::GitCherryPick)
                            .disabled(is_merge),
                    )
                    .separator()
                    .map(|menu| {
                        if local_branches.is_empty() {
                            return menu.item(checkout_revision(format!(
                                "Checkout Revision '{revision}'"
                            )));
                        }
                        let operations = operations.clone();
                        menu.submenu("Checkout", move |mut menu, _, _| {
                            for name in local_branches.clone() {
                                menu = menu.item(operation_entry(
                                    name.clone(),
                                    &operations,
                                    move |operations, window, cx| {
                                        operations.checkout_local_branch(name.clone(), window, cx)
                                    },
                                ));
                            }
                            menu.item(checkout_revision(format!("Revision '{revision}'")))
                        })
                    })
                    .when(is_local, |menu| {
                        menu.item(operation_entry(
                            "Show Repository at Revision",
                            &operations,
                            move |operations, window, cx| {
                                operations.show_repository_at(sha, window, cx)
                            },
                        ))
                    })
                    .item(operation_entry(
                        "Compare with Local",
                        &operations,
                        move |operations, window, cx| {
                            operations.show_working_tree_diff(NamedRevision::oid(sha), window, cx)
                        },
                    ))
                    .separator()
                    .item(
                        operation_entry(
                            "Reset Current Branch to Here…",
                            &operations,
                            move |operations, window, cx| {
                                operations.show_reset_dialog(sha, window, cx)
                            },
                        )
                        .icon(IconName::Undo),
                    )
                    .item(run("Revert Commit", CommitOperation::Revert).disabled(is_merge))
                    .item(run("Undo Commit…", CommitOperation::Undo).disabled(!can_undo))
                    .separator()
                    .item(
                        operation_entry(
                            "Edit Commit Message…",
                            &operations,
                            move |operations, window, cx| {
                                operations.show_message_dialog(sha, window, cx)
                            },
                        )
                        .icon(IconName::Pencil),
                    )
                    .when(is_local, |menu| {
                        menu.item(operation_entry(
                            "Fixup…",
                            &operations,
                            move |operations, window, cx| {
                                operations.prepare_fixup(sha, RebaseAction::Fixup, window, cx)
                            },
                        ))
                        .item(operation_entry(
                            "Squash Into…",
                            &operations,
                            move |operations, window, cx| {
                                operations.prepare_fixup(sha, RebaseAction::Squash, window, cx)
                            },
                        ))
                    })
                    .item(run("Drop Commit", CommitOperation::Drop).disabled(is_merge))
                    .when(is_local, |menu| {
                        menu.item(operation_entry(
                            "Interactively Rebase from Here…",
                            &operations,
                            move |operations, window, cx| {
                                operations.show_rebase_dialog(sha, window, cx)
                            },
                        ))
                    })
                    .item(operation_entry(
                        "Push All up to Here…",
                        &operations,
                        move |operations, window, cx| operations.push_up_to(sha, window, cx),
                    ))
                    .separator();

                let menu = match branches.as_slice() {
                    [] => menu.item(
                        operation_entry(
                            format!("Rebase '{current}' onto Selected Commit"),
                            &operations,
                            move |operations, window, cx| {
                                operations.rebase_current_onto(NamedRevision::oid(sha), window, cx)
                            },
                        )
                        .disabled(current_branch.is_none()),
                    ),
                    [_] | [_, _] => add_branch_menus(menu, branches.clone(), &current, &operations),
                    _ => {
                        let branches = branches.clone();
                        let operations = operations.clone();
                        menu.submenu("Branches", move |menu, _, _| {
                            add_branch_menus(menu, branches.clone(), &current, &operations)
                        })
                    }
                };
                menu.item(operation_entry(
                    "New Branch…",
                    &operations,
                    move |operations, window, cx| {
                        operations.show_new_branch_dialog(sha, window, cx)
                    },
                ))
                .item(operation_entry(
                    "New Tag…",
                    &operations,
                    move |operations, window, cx| operations.show_new_tag_dialog(sha, window, cx),
                ))
            })
            .map(|menu| match graph.clone() {
                Some(graph) => {
                    let entry = |label: &'static str, relation| {
                        let graph = graph.clone();
                        ContextMenuEntry::new(label).handler(move |window, cx| {
                            graph
                                .update(cx, |graph, cx| {
                                    graph.go_to_related_commit(sha, relation, window, cx)
                                })
                                .log_err();
                        })
                    };
                    menu.separator()
                        .item(entry("Go to Child Commit", CommitRelation::Child))
                        .item(
                            entry("Go to Parent Commit", CommitRelation::Parent)
                                .disabled(commit.parents.is_empty()),
                        )
                }
                None => menu
                    .separator()
                    .entry("Show in Git Graph", None, move |window, cx| {
                        window.dispatch_action(
                            Box::new(crate::git_graph::OpenAtCommit {
                                sha: sha.to_string(),
                            }),
                            cx,
                        );
                    }),
            })
            .when_some(url.clone(), |menu, url| {
                menu.separator()
                    .entry("View in Browser", None, move |_, cx| cx.open_url(&url))
            })
            .map(|mut menu| {
                menu = menu.separator().header("Custom Commands");

                if git_tasks.is_empty() {
                    return menu.item(
                        ContextMenuEntry::new("Learn More")
                            .icon(IconName::ArrowUpRight)
                            .icon_color(Color::Muted)
                            .icon_position(IconPosition::End)
                            .handler(|_window, cx| {
                                let docs_url =
                                    release_channel::docs_url(CUSTOM_GIT_COMMANDS_DOCS_SLUG, cx);
                                cx.open_url(&docs_url);
                            }),
                    );
                }

                for (task_source_kind, resolved_task) in git_tasks {
                    let label = resolved_task.display_label().to_string();
                    let workspace = workspace.clone();
                    menu = menu.entry(label, None, move |window, cx| {
                        workspace
                            .update(cx, |workspace, cx| {
                                workspace.schedule_resolved_task(
                                    task_source_kind.clone(),
                                    resolved_task.clone(),
                                    false,
                                    window,
                                    cx,
                                );
                            })
                            .ok();
                    });
                }

                menu
            })
    })
}

pub(crate) fn git_task_context(
    repository: &Option<WeakEntity<Repository>>,
    commit_sha: git::Oid,
    ref_name: Option<&str>,
    cx: &App,
) -> Option<TaskContext> {
    let repository_path = repository
        .as_ref()?
        .upgrade()?
        .read(cx)
        .work_directory_abs_path
        .to_path_buf();
    let repository_name = repository_path
        .file_name()
        .and_then(|name| name.to_str())
        .map(ToString::to_string);
    let mut task_variables = TaskVariables::from_iter([
        (VariableName::GitSha, commit_sha.to_string()),
        (VariableName::GitShaShort, commit_sha.display_short()),
        (
            VariableName::GitRepositoryPath,
            repository_path.to_string_lossy().into_owned(),
        ),
    ]);

    if let Some(repository_name) = repository_name {
        task_variables.insert(VariableName::GitRepositoryName, repository_name);
    }
    if let Some(ref_name) = ref_name {
        task_variables.insert(VariableName::GitRef, ref_name.to_string());
    }

    Some(TaskContext {
        cwd: Some(repository_path),
        task_variables,
        ..TaskContext::default()
    })
}

pub(crate) fn git_context_menu_tasks(
    task_context: Option<TaskContext>,
    workspace: &WeakEntity<Workspace>,
    cx: &App,
) -> Vec<(project::TaskSourceKind, task::ResolvedTask)> {
    let Some(task_context) = task_context else {
        return Vec::new();
    };
    let Some(workspace) = workspace.upgrade() else {
        return Vec::new();
    };
    let project = workspace.read(cx).project().clone();
    let task_inventory = project.read_with(cx, |project, cx| {
        project.task_store().read(cx).task_inventory().cloned()
    });
    let Some(task_inventory) = task_inventory else {
        return Vec::new();
    };

    task_inventory
        .read(cx)
        .resolve_global_tasks_with_tag(GIT_COMMAND_TASK_TAG, &task_context)
}
