---
title: Local History - One IDE
description: Go back to earlier versions of your files, with or without Git.
---

# Local History

One IDE keeps copies of the files you change, so that you can go back to an earlier version even if you never committed it. The copies stay on your computer.

## What is recorded {#what-is-recorded}

| Entry                              | When                                                                              |
| ---------------------------------- | --------------------------------------------------------------------------------- |
| Original                           | Before you edit a file for the first time                                         |
| Saved                              | When you save a file                                                              |
| External change                    | When another program changes a file while the project is open                      |
| Deleted                            | Before you delete a file in the Project panel, or when a file with history is gone |
| Before and After a Git operation   | Around a checkout, merge, rebase, pull, reset, stash, unstash or rollback made in One IDE |
| Before refactoring                 | When a rename or refactoring from a language server changes files                  |

Uncommitted changes are copied before a Git operation starts.

These files are never copied:

- files that Git ignores
- files that match the `private_files` setting, such as `.env`
- files that match the `file_scan_exclusions` setting
- symbolic links, binary files, files that are not UTF-8 and files over 2 MB
- files outside of the folders of the project, and all files of remote and shared projects

## See and restore an earlier version {#restore}

Right-click a file in the editor, or a file or folder in the Project panel, and choose **Local History > Show History**. Select a revision to compare it with the current file. To compare two revisions of a file with each other, select the second one while holding `cmd` (`ctrl` on Linux and Windows) or `shift`.

**Revert** brings the selected revision back and saves the file. If the file is open, you can undo this in the editor. For a deleted file the button is called **Restore**, and it never replaces a file that was created there since.

To see how some lines changed, select them and choose **Local History > Show History for Selection**.

## Labels and recent changes {#labels}

**Local History > Put Label…** gives the current state of the project a name. Select the label in the history of a file or folder to revert to it. Files that were not recorded before the label stay as they are.

**View > Recent Changes** lists the latest changes of the project. With the JetBrains keymap, press `alt-shift-c`.

## Limits {#limits}

Local History keeps the last 5 days on which files changed, up to 256 MB for each project and 1 GB for all projects. The oldest copies are removed first. The copies of a single file take at most an eighth of the limit for the project (32 MB by default, and never less than 4 MB), so a file that some program keeps rewriting does not push out the history of your other files. When a file reaches that limit, copies of changes made by other programs are removed before the ones you saved. You can change the limits or turn Local History off in the [settings](./reference/all-settings.md#local-history).

To delete the history of the current project, run {#action local_history::ClearHistory} from the command palette.

Local History does not replace a backup or version control: the copies are on the same disk as your files, and they are not encrypted.
