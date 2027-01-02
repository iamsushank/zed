//! Update Project, Pull, Merge, Rebase and Manage Remotes with real repositories and a bare one as
//! the remote.

use crate::{
    merge_dialog::MergeDialog,
    pull_dialog::PullDialog,
    rebase_dialog::RebasePlanDialog,
    rebase_onto_dialog::RebaseOntoDialog,
    remotes_dialog::RemotesDialog,
    shelf_tests::{Fixture, git, git_fails, open_prepared, wait_until},
    update_dialog::UpdateDialog,
};
use ::git::{
    ManageRemotes, Merge, Pull, PullFrom, Rebase,
    integrate::{IntegrationCommand, MergeOptions},
};
use fs::Fs as _;
use gpui::{Context, Entity, TestAppContext, UpdateGlobal as _, VisualTestContext, Window};
use merge_editor::ConflictsDialog;
use std::{path::Path, sync::Arc};

fn write(root: &Path, path: &str, content: &str) {
    std::fs::write(root.join(path), content).unwrap();
}

fn commit(root: &Path, path: &str, content: &str, message: &str) {
    write(root, path, content);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
}

/// `main` tracks `origin/main`, which has the further commit "theirs" that changes `both`.
fn prepare_behind(root: &Path) {
    let parent = root.parent().unwrap();
    git(
        parent,
        &["init", "-q", "--bare", "-b", "main", "remote.git"],
    );
    write(root, "mine", "one\n");
    commit(root, "both", "one\n", "one");
    git(root, &["remote", "add", "origin", "../remote.git"]);
    git(root, &["push", "-q", "-u", "origin", "main"]);

    git(parent, &["clone", "-q", "remote.git", "other"]);
    let other = parent.join("other");
    git(&other, &["config", "user.name", "Other"]);
    git(&other, &["config", "user.email", "other@example.com"]);
    commit(&other, "both", "theirs\n", "theirs");
    git(&other, &["push", "-q"]);
}

fn log(root: &Path) -> String {
    git(root, &["log", "--topo-order", "--format=%s"])
        .trim_end()
        .replace('\n', " ")
}

async fn open_repository(
    prepare: impl FnOnce(&Path),
    cx: &mut TestAppContext,
) -> (Fixture, VisualTestContext) {
    let (fixture, mut cx) = open_prepared(prepare, cx).await;
    wait_until("the branch", &mut cx, |cx| {
        fixture.project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .is_some_and(|repository| repository.read(cx).branch.is_some())
        })
    })
    .await;
    (fixture, cx)
}

#[gpui::test]
async fn update_merges_and_keeps_the_local_changes(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(
        |root| {
            prepare_behind(root);
            commit(root, "own", "own\n", "own");
            write(root, "mine", "uncommitted\n");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    cx.dispatch_action(Pull);
    let dialog = fixture.modal::<UpdateDialog>(cx).await;
    dialog.read_with(cx, |dialog, cx| {
        assert_eq!(dialog.hint(cx), "Update main from origin/main");
        assert!(!dialog.is_rebase);
        assert!(!dialog.hides_dialog);
    });
    cx.dispatch_action(menu::Confirm);
    fixture
        .wait_for_message("1 file updated in 2 commits", cx)
        .await;
    assert_eq!(fixture.read("both"), "theirs\n");
    assert_eq!(fixture.read("mine"), "uncommitted\n");
    assert_eq!(git(&fixture.root, &["stash", "list"]), "");
    assert_eq!(
        git(&fixture.root, &["rev-list", "--count", "--merges", "HEAD"]),
        "1\n"
    );

    cx.dispatch_action(Pull);
    fixture.modal::<UpdateDialog>(cx).await;
    cx.dispatch_action(menu::Confirm);
    fixture
        .wait_for_message("All files are up-to-date", cx)
        .await;
}

#[gpui::test]
async fn update_rebases_and_remembers_it(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(
        |root| {
            prepare_behind(root);
            commit(root, "own", "own\n", "own");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    let settings = fs::FakeFs::new(cx.executor());
    cx.dispatch_action(Pull);
    let dialog = fixture.modal::<UpdateDialog>(cx).await;
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.fs = settings.clone() as Arc<dyn fs::Fs>;
        dialog.is_rebase = true;
        dialog.hides_dialog = true;
        dialog.confirm(&menu::Confirm, window, cx);
    });
    fixture
        .wait_for_message("1 file updated in 2 commits", cx)
        .await;
    assert_eq!(log(&fixture.root), "own theirs one");
    wait_until("the settings", cx, |cx| {
        cx.run_until_parked();
        futures::executor::block_on(settings.load(paths::settings_file())).is_ok_and(|content| {
            content.contains("\"update_method\": \"rebase\"")
                && content.contains("\"show_update_options\": false")
        })
    })
    .await;
}

#[gpui::test]
async fn update_without_the_dialog_uses_the_remembered_method(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(
        |root| {
            prepare_behind(root);
            commit(root, "own", "own\n", "own");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    cx.update(|_, cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                let git_panel = content.git_panel.get_or_insert_default();
                git_panel.update_method = Some(settings::GitUpdateMethod::Rebase);
                git_panel.show_update_options = Some(false);
            });
        });
    });
    cx.dispatch_action(Pull);
    fixture
        .wait_for_message("1 file updated in 2 commits", cx)
        .await;
    assert!(!fixture.has_modal(cx));
    assert_eq!(log(&fixture.root), "own theirs one");
}

#[gpui::test]
async fn update_that_conflicts_shows_the_conflicts(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(
        |root| {
            prepare_behind(root);
            commit(root, "both", "ours\n", "ours");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    cx.dispatch_action(Pull);
    fixture.modal::<UpdateDialog>(cx).await;
    cx.dispatch_action(menu::Confirm);
    fixture.modal::<ConflictsDialog>(cx).await;
    assert!(fixture.read("both").contains("<<<<<<<"));
}

#[gpui::test]
async fn local_changes_that_cannot_be_restored_stay_in_a_stash(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(
        |root| {
            prepare_behind(root);
            write(root, "both", "uncommitted\n");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    cx.dispatch_action(Pull);
    fixture.modal::<UpdateDialog>(cx).await;
    cx.dispatch_action(menu::Confirm);
    fixture
        .wait_for_message("could not be restored without conflicts", cx)
        .await;
    assert!(git(&fixture.root, &["stash", "list"]).contains("autostash"));
    assert!(git(&fixture.root, &["stash", "show", "-p"]).contains("uncommitted"));
}

#[gpui::test]
async fn update_is_refused_during_a_merge_and_says_why_it_failed(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(
        |root| {
            prepare_behind(root);
            git(root, &["checkout", "-q", "-b", "side"]);
            commit(root, "own", "side\n", "side");
            git(root, &["checkout", "-q", "main"]);
            commit(root, "own", "main\n", "main");
            git_fails(root, &["merge", "side"]);
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    cx.dispatch_action(Pull);
    fixture.modal::<UpdateDialog>(cx).await;
    cx.dispatch_action(menu::Confirm);
    fixture
        .wait_for_message("Finish or abort the current git merge first", cx)
        .await;

    git(&fixture.root, &["merge", "--abort"]);
    git(
        &fixture.root,
        &["remote", "set-url", "origin", "../nowhere.git"],
    );
    cx.dispatch_action(Pull);
    fixture.modal::<UpdateDialog>(cx).await;
    cx.dispatch_action(menu::Confirm);
    fixture.wait_for_message("git pull failed", cx).await;
    assert_eq!(log(&fixture.root), "main one");
}

/// `main` has "ours", and `side` has "theirs", which changes the same file.
fn prepare_sides(root: &Path) {
    write(root, "mine", "one\n");
    commit(root, "both", "one\n", "one");
    git(root, &["checkout", "-q", "-b", "side"]);
    commit(root, "both", "theirs\n", "theirs");
    git(root, &["checkout", "-q", "main"]);
}

#[gpui::test]
async fn pull_takes_the_tracked_branch_with_its_options(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(prepare_behind, cx).await;
    let cx = &mut cx;
    cx.dispatch_action(PullFrom);
    let dialog = fixture.modal::<PullDialog>(cx).await;
    wait_until("the branches", cx, |cx| {
        dialog.read_with(cx, |dialog, cx| dialog.command(cx).is_some())
    })
    .await;
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.toggle("--no-ff", window, cx);
        dialog.toggle("--rebase", window, cx);
        assert!(!dialog.options.has("--rebase"));
        assert_eq!(
            dialog.command(cx),
            Some(IntegrationCommand::Pull {
                remote: "origin".into(),
                branch: "main".into(),
                rebase: false,
                options: MergeOptions {
                    no_ff: true,
                    ..Default::default()
                },
            })
        );
        dialog.confirm(&menu::Confirm, window, cx);
    });
    fixture
        .wait_for_message("1 file updated in 2 commits", cx)
        .await;
    assert_eq!(fixture.read("both"), "theirs\n");

    // The option is remembered.
    cx.dispatch_action(PullFrom);
    let dialog = fixture.modal::<PullDialog>(cx).await;
    dialog.read_with(cx, |dialog, _| assert!(dialog.options.has("--no-ff")));
}

#[gpui::test]
async fn merge_joins_a_branch_and_knows_what_is_merged(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(
        |root| {
            prepare_sides(root);
            git(root, &["branch", "old"]);
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    cx.dispatch_action(Merge);
    let dialog = fixture.modal::<MergeDialog>(cx).await;
    wait_until("the check", cx, |cx| {
        dialog.read_with(cx, |dialog, _| dialog.is_merged == Some(true))
    })
    .await;
    dialog.update_in(cx, |dialog, window, cx| {
        assert_eq!(dialog.command(cx), None);
        dialog.branch_field.update(cx, |field, cx| {
            field.choose("refs/heads/side".into(), window, cx)
        });
    });
    wait_until("the check", cx, |cx| {
        dialog.read_with(cx, |dialog, _| dialog.is_merged == Some(false))
    })
    .await;
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.toggle("--no-ff", window, cx);
        dialog.toggle("-m", window, cx);
        dialog
            .message_editor
            .update(cx, |editor, cx| editor.set_text("Join side", window, cx));
        dialog.confirm(&menu::Confirm, window, cx);
    });
    fixture
        .wait_for_message("1 file updated in 2 commits", cx)
        .await;
    assert_eq!(log(&fixture.root), "Join side theirs one");
}

#[gpui::test]
async fn merge_without_a_commit_offers_the_commit(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(prepare_sides, cx).await;
    let cx = &mut cx;
    cx.dispatch_action(Merge);
    let dialog = fixture.modal::<MergeDialog>(cx).await;
    wait_until("the check", cx, |cx| {
        dialog.read_with(cx, |dialog, _| dialog.is_merged == Some(false))
    })
    .await;
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.toggle("--squash", window, cx);
        dialog.confirm(&menu::Confirm, window, cx);
    });
    fixture
        .wait_for_message("Squash merge is ready to commit", cx)
        .await;
    assert_eq!(log(&fixture.root), "one");
    assert_eq!(
        git(&fixture.root, &["diff", "--cached", "--name-only"]),
        "both\n"
    );
}

#[gpui::test]
async fn merge_that_conflicts_shows_the_conflicts(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(
        |root| {
            prepare_sides(root);
            commit(root, "both", "ours\n", "ours");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    cx.dispatch_action(Merge);
    let dialog = fixture.modal::<MergeDialog>(cx).await;
    wait_until("the check", cx, |cx| {
        dialog.read_with(cx, |dialog, cx| dialog.command(cx).is_some())
    })
    .await;
    cx.dispatch_action(menu::Confirm);
    fixture.modal::<ConflictsDialog>(cx).await;
    assert!(fixture.read("both").contains("<<<<<<<"));
}

#[gpui::test]
async fn rebase_checks_the_revision_and_moves_the_branch(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(
        |root| {
            prepare_sides(root);
            commit(root, "own", "own\n", "own");
            write(root, "mine", "uncommitted\n");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    cx.dispatch_action(Rebase);
    let dialog = fixture.modal::<RebaseOntoDialog>(cx).await;
    dialog.update_in(cx, |dialog, window, cx| {
        assert_eq!(dialog.command(cx), None);
        dialog
            .upstream_field
            .update(cx, |field, cx| field.choose("nothing".into(), window, cx));
    });
    wait_until("the answer", cx, |cx| {
        dialog.read_with(cx, |dialog, cx| {
            dialog.problem(cx).as_deref() == Some("Commit 'nothing' was not found.")
        })
    })
    .await;
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.upstream_field.update(cx, |field, cx| {
            field.choose("refs/heads/side".into(), window, cx)
        });
    });
    wait_until("the answer", cx, |cx| {
        dialog.read_with(cx, |dialog, cx| dialog.command(cx).is_some())
    })
    .await;
    // An interactive rebase needs a commit the branch is built on.
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.toggle("--interactive", window, cx);
        assert!(dialog.problem(cx).is_some());
        assert_eq!(dialog.command(cx), None);
        dialog.toggle("--interactive", window, cx);
        dialog.confirm(&menu::Confirm, window, cx);
    });
    fixture.wait_for_message("Rebased main onto side", cx).await;
    assert_eq!(log(&fixture.root), "own theirs one");
    assert_eq!(fixture.read("mine"), "uncommitted\n");
}

#[gpui::test]
async fn an_interactive_rebase_opens_the_list_of_commits(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(
        |root| {
            prepare_sides(root);
            commit(root, "own", "own\n", "own");
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    cx.dispatch_action(Rebase);
    let dialog = fixture.modal::<RebaseOntoDialog>(cx).await;
    dialog.update_in(cx, |dialog, window, cx| {
        dialog
            .upstream_field
            .update(cx, |field, cx| field.choose("HEAD~1".into(), window, cx));
        dialog.toggle("--interactive", window, cx);
    });
    wait_until("the answer", cx, |cx| {
        dialog.read_with(cx, |dialog, cx| dialog.command(cx).is_some())
    })
    .await;
    cx.dispatch_action(menu::Confirm);
    fixture.modal::<RebasePlanDialog>(cx).await;
}

#[gpui::test]
async fn remotes_are_added_changed_and_removed(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(
        |root| {
            commit(root, "both", "one\n", "one");
            git(
                root,
                &[
                    "remote",
                    "add",
                    "private",
                    "https://user:secret@example.com/repo.git",
                ],
            );
        },
        cx,
    )
    .await;
    let cx = &mut cx;
    cx.dispatch_action(ManageRemotes);
    let dialog = fixture.modal::<RemotesDialog>(cx).await;
    wait_until("the remotes", cx, |cx| {
        dialog.read_with(cx, |dialog, _| !dialog.shown_remotes().is_empty())
    })
    .await;
    dialog.read_with(cx, |dialog, _| {
        assert!(
            dialog
                .shown_remotes()
                .iter()
                .all(|(_, url)| !url.contains("secret"))
        );
    });

    // Changing only the name keeps the address with its password.
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.edit(window, cx);
        set_form(dialog, "renamed", None, window, cx);
        dialog.confirm(&menu::Confirm, window, cx);
    });
    wait_for_remotes(&dialog, &["renamed"], cx).await;
    assert_eq!(
        git(&fixture.root, &["remote", "get-url", "renamed"]),
        "https://user:secret@example.com/repo.git\n"
    );

    dialog.update_in(cx, |dialog, window, cx| {
        dialog.add(window, cx);
        assert_eq!(
            dialog.form_problem(cx).as_deref(),
            Some("Enter the remote URL")
        );
        set_form(dialog, "renamed", Some("../other.git"), window, cx);
        assert_eq!(
            dialog.form_problem(cx).as_deref(),
            Some("Remote 'renamed' already exists")
        );
        set_form(dialog, "origin", Some("../other.git"), window, cx);
        dialog.confirm(&menu::Confirm, window, cx);
    });
    wait_for_remotes(&dialog, &["origin", "renamed"], cx).await;

    dialog.update_in(cx, |dialog, window, cx| {
        dialog.select(0, cx);
        dialog.remove(window, cx);
    });
    cx.run_until_parked();
    cx.simulate_prompt_answer("Remove");
    wait_for_remotes(&dialog, &["renamed"], cx).await;
}

#[gpui::test]
async fn a_remote_git_refuses_stays_in_the_form(cx: &mut TestAppContext) {
    let (fixture, mut cx) = open_repository(|root| commit(root, "both", "one\n", "one"), cx).await;
    let cx = &mut cx;
    cx.dispatch_action(ManageRemotes);
    let dialog = fixture.modal::<RemotesDialog>(cx).await;
    // The remote appears behind the back of the dialog, so only Git can refuse it.
    cx.run_until_parked();
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.add(window, cx);
        set_form(dialog, "origin", Some("../other.git"), window, cx);
    });
    git(&fixture.root, &["remote", "add", "origin", "../first.git"]);
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.confirm(&menu::Confirm, window, cx)
    });
    wait_until("the refusal", cx, |cx| {
        dialog.read_with(cx, |dialog, _| {
            dialog
                .form
                .as_ref()
                .is_some_and(|form| form.failure().is_some())
        })
    })
    .await;
    assert_eq!(
        git(&fixture.root, &["remote", "get-url", "origin"]),
        "../first.git\n"
    );
}

fn set_form(
    dialog: &mut RemotesDialog,
    name: &str,
    url: Option<&str>,
    window: &mut Window,
    cx: &mut Context<RemotesDialog>,
) {
    let Some(form) = &dialog.form else {
        panic!("no form");
    };
    form.name_editor
        .update(cx, |editor, cx| editor.set_text(name, window, cx));
    if let Some(url) = url {
        form.url_editor
            .update(cx, |editor, cx| editor.set_text(url, window, cx));
    }
}

async fn wait_for_remotes(
    dialog: &Entity<RemotesDialog>,
    names: &[&str],
    cx: &mut VisualTestContext,
) {
    wait_until("the new remotes", cx, |cx| {
        dialog.read_with(cx, |dialog, _| {
            dialog.form.is_none()
                && dialog
                    .shown_remotes()
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .eq(names.iter().copied())
        })
    })
    .await;
}
