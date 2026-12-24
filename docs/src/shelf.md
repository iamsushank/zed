---
title: Shelf - One IDE
description: Put uncommitted changes aside and bring them back later, without a commit.
---

# Shelf

The shelf keeps uncommitted changes of a Git repository outside of your files. Shelving a change stores it and reverts the file to the last commit. Unshelving applies it again, now or weeks later, also on another branch.

Unlike a stash, a shelf has a name, can hold only some of your changes, and can be applied file by file.

## Shelve changes {#shelve}

1. Choose **Git > Uncommitted Changes > Shelve Changes…**, or right-click files in the Commit tool window and choose **Shelve Changes…**.
2. Check the files. Select a file and press `enter` to see its changes.
3. Enter a name and press **Shelve Changes**.

**Shelve Silently** skips the dialog. It shelves the files selected in the Commit tool window. Run from elsewhere, it shelves all changed files that Git tracks. With the JetBrains keymap, press `cmd-shift-h` (`ctrl-shift-h` on Linux and Windows) in the Commit or Git tool window.

New files that Git does not track are only shelved if you check or select them. Unsaved files are saved first.

A file is only reverted after its copy on the shelf was read back and checked. If anything goes wrong before that, your files stay as they are and a message says why. A file that another program changes in the meantime is not reverted, and the message names it.

## Unshelve changes {#unshelve}

Open the **Shelf** tab of the Commit tool window, select a shelf or some of its files, and choose **Unshelve…**. **Unshelve Silently** (`cmd-alt-u`, or `ctrl-alt-u` on Linux and Windows) skips the dialog.

The changes stay on the shelf unless you check **Remove successfully applied files from the shelf**. You can check it by default in the [settings](./reference/all-settings.md#shelf).

If a file was changed by other commits since then, the changes are merged. When both sides changed the same lines, the file is left with a conflict, like after a Git merge, and the list of conflicts opens. A file with a conflict always stays on the shelf.

Unshelving never writes over uncommitted changes that it cannot combine with the shelved ones. It then changes no file at all and names the ones in the way. Commit or shelve these first.

## Work with the shelf {#work}

Right-click a shelf or file in the **Shelf** tab to:

- see its changes, or compare it with the file in your project
- create a patch file, or copy the changes as a patch
- import patch files made by Git or One IDE
- rename or delete it

Deleting from the shelf cannot be undone.

An imported patch must fit the last commit, or versions of the files that are still in your repository.

## Where shelves are kept {#storage}

Shelves are on your computer, in the data folder of One IDE and not in your project. Each repository has its own, and its linked worktrees share them. Only your user account can read them, but they are not encrypted. There is no size limit, and nothing is deleted automatically. Clearing [Local History](./local-history.md) does not touch them.

## What cannot be shelved {#limits}

- Submodules and repositories inside of your repository
- Files with unresolved conflicts, and any file while a merge, cherry-pick or revert is unfinished
- Files that are hidden from Git with `skip-worktree` or `assume-unchanged`
- Changes in remote projects and in projects that others share with you
- Changes in projects that you do not trust
