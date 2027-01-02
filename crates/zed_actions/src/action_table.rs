use std::{collections::HashMap, sync::LazyLock};

use gpui::Action;

/// One command of the IDE: the id OpenIDEA gives it, its title, and the action that runs it.
pub struct ActionEntry {
    pub id: &'static str,
    pub title: &'static str,
    /// The registered name of the action.
    pub action: &'static str,
    /// The action's arguments as JSON, where the command needs others than the defaults.
    pub arguments: Option<&'static str>,
    /// Whether `title` only describes the action together with `arguments`.
    is_variant: bool,
}

fn entry(id: &'static str, title: &'static str, action: &'static str) -> ActionEntry {
    ActionEntry {
        id,
        title,
        action,
        arguments: None,
        is_variant: false,
    }
}

// Actions of the application's own namespace are named through their type, so that
// renaming the namespace cannot leave this table behind.
fn typed<A: Action>(id: &'static str, title: &'static str) -> ActionEntry {
    entry(id, title, A::name_for_type())
}

impl ActionEntry {
    fn with(mut self, arguments: &'static str) -> Self {
        self.arguments = Some(arguments);
        self
    }

    fn variant(mut self, arguments: &'static str) -> Self {
        self.arguments = Some(arguments);
        self.is_variant = true;
        self
    }
}

/// All commands that have an OpenIDEA counterpart. Where several share an action, the
/// first one names it.
pub static ACTIONS: LazyLock<Vec<ActionEntry>> = LazyLock::new(entries);

struct Index {
    by_id: HashMap<&'static str, &'static ActionEntry>,
    by_action: HashMap<&'static str, Vec<&'static ActionEntry>>,
}

static INDEX: LazyLock<Index> = LazyLock::new(|| {
    let mut index = Index {
        by_id: HashMap::new(),
        by_action: HashMap::new(),
    };
    for entry in ACTIONS.iter() {
        index.by_id.insert(entry.id, entry);
        index.by_action.entry(entry.action).or_default().push(entry);
    }
    index
});

pub fn entry_for_id(id: &str) -> Option<&'static ActionEntry> {
    INDEX.by_id.get(id).copied()
}

/// The command that runs `action` with `arguments`, given as JSON.
pub fn entry_for_action(action: &str, arguments: Option<&str>) -> Option<&'static ActionEntry> {
    let entries = INDEX.by_action.get(action)?;
    let parse = |json: &str| serde_json::from_str::<serde_json::Value>(json).ok();
    let exact = arguments.and_then(parse).and_then(|arguments| {
        entries
            .iter()
            .find(|entry| entry.arguments.and_then(parse).as_ref() == Some(&arguments))
    });
    exact
        .or_else(|| entries.iter().find(|entry| entry.arguments.is_none()))
        .or_else(|| entries.iter().find(|entry| !entry.is_variant))
        .copied()
}

#[derive(Clone, Copy)]
pub enum NativeItem {
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
}

impl NativeItem {
    /// The id of the command this system menu item runs.
    pub fn id(self) -> &'static str {
        match self {
            NativeItem::Undo => "edit.undo",
            NativeItem::Redo => "edit.redo",
            NativeItem::Cut => "edit.cut",
            NativeItem::Copy => "edit.copy",
            NativeItem::Paste => "edit.paste",
            NativeItem::SelectAll => "edit.selectAll",
        }
    }
}

pub enum MenuEntry {
    /// A command, by its id, and the label the menu shows for it.
    Item(&'static str, &'static str),
    Submenu(&'static str, &'static [MenuEntry]),
    Native(NativeItem),
    Separator,
}

use MenuEntry::{Item, Native, Separator, Submenu};

/// The menus between the application menu and the end of the menu bar.
pub static MENUS: &[(&str, &[MenuEntry])] = &[
    (
        "File",
        &[
            Submenu(
                "New",
                &[
                    Item("vcs.cloneProject", "Project from Version Control…"),
                    Separator,
                    Item("file.new", "File…"),
                    Item("file.newUntitled", "Untitled File"),
                ],
            ),
            Item("file.openProject", "Open…"),
            Item("file.openFile", "Open File…"),
            Item("welcome.recentProjects", "Open Recent…"),
            Item("project.attach", "Attach Project…"),
            Separator,
            Item("file.closeProject", "Close Project"),
            Separator,
            Item("remote.connect", "Remote Development…"),
            Item("remote.reopenInContainer", "Reopen in Container"),
            Separator,
            Item("file.saveAs", "Save As…"),
            Item("file.save", "Save All"),
            Item("templates.saveFileAsTemplate", "Save File as Template…"),
            Submenu(
                "File Properties",
                &[Item(
                    "file.toggleReadOnly",
                    "Make File Read-only / Writable",
                )],
            ),
        ],
    ),
    (
        "Edit",
        &[
            Native(NativeItem::Undo),
            Native(NativeItem::Redo),
            Separator,
            Native(NativeItem::Cut),
            Native(NativeItem::Copy),
            Native(NativeItem::Paste),
            Native(NativeItem::SelectAll),
            Separator,
            Submenu(
                "Find",
                &[
                    Item("find.inFile", "Find…"),
                    Item("find.replaceInFile", "Replace…"),
                    Separator,
                    Item("find.inPath", "Find in Files…"),
                    Item("find.replaceInPath", "Replace in Files…"),
                    Separator,
                    Item("find.usages", "Find Usages"),
                    Item("find.showUsages", "Show Usages"),
                ],
            ),
            Separator,
            Item("editor.copyPath", "Copy Path"),
            Item("editor.copyReference", "Copy Reference"),
            Separator,
            Item("code.sortLines", "Sort Lines"),
            Item("code.reverseLines", "Reverse Lines"),
            Separator,
            Submenu(
                "Bookmarks",
                &[
                    Item("navigate.toggleBookmark", "Toggle Bookmark"),
                    Item(
                        "navigate.toggleBookmarkWithMnemonic",
                        "Toggle Bookmark with Mnemonic",
                    ),
                    Separator,
                    Item("navigate.showBookmarks", "Show All Bookmarks…"),
                    Item("navigate.nextBookmark", "Next Bookmark"),
                    Item("navigate.prevBookmark", "Previous Bookmark"),
                ],
            ),
        ],
    ),
    (
        "View",
        &[
            Submenu(
                "Tool Windows",
                &[
                    Item("agents.showToolWindow", "Agents"),
                    Item("toolwindow.commit", "Commit"),
                    Item("toolwindow.coverage", "Coverage"),
                    Item("toolwindow.database", "Database"),
                    Item("toolwindow.debug", "Debug"),
                    Item("toolwindow.git", "Git"),
                    Item("toolwindow.http", "HTTP Client"),
                    Item("toolwindow.notifications", "Notifications"),
                    Item("toolwindow.problems", "Problems"),
                    Item("toolwindow.profiler", "Profiler"),
                    Item("toolwindow.project", "Project"),
                    Item("toolwindow.services", "Services"),
                    Item("toolwindow.structure", "Structure"),
                    Item("toolwindow.terminal", "Terminal"),
                    Item("toolwindow.tests", "Test Results"),
                    Item("toolwindow.todo", "TODO"),
                    Separator,
                    Item("toolwindow.hideAll", "Hide All Tool Windows"),
                ],
            ),
            Submenu(
                "Appearance",
                &[
                    Item("window.toggleFullScreen", "Toggle Full Screen"),
                    Separator,
                    Item("view.zoomIn", "Zoom In IDE"),
                    Item("view.zoomOut", "Zoom Out IDE"),
                    Item("view.resetZoom", "Reset IDE Zoom"),
                    Separator,
                    Item("view.toggleTheme", "Toggle Light/Dark Theme"),
                ],
            ),
            Submenu(
                "Active Editor",
                &[
                    Item("editor.toggleSoftWrap", "Soft-Wrap"),
                    Separator,
                    Item("editor.toggleLocalLineNumbers", "Show Line Numbers"),
                    Item("editor.toggleLocalIndentGuides", "Show Indent Guides"),
                ],
            ),
            Separator,
            Item("navigate.recentFiles", "Recent Files"),
            Item("localHistory.recentChanges", "Recent Changes"),
            Separator,
            Item("diff.compareWithClipboard", "Compare with Clipboard"),
            Separator,
            Item("editor.resetFontSize", "Reset Font Size"),
            Item("editor.resetFontSizeAll", "Reset Font Size in All Editors"),
            Separator,
            Item("view.notifications", "Notifications"),
        ],
    ),
    (
        "Navigate",
        &[
            Item("navigate.searchEverywhere", "Search Everywhere"),
            Item("navigate.gotoClass", "Class…"),
            Item("navigate.gotoFile", "File…"),
            Item("navigate.gotoSymbol", "Symbol…"),
            Item("navigate.gotoLine", "Line/Column…"),
            Separator,
            Item("navigate.back", "Back"),
            Item("navigate.forward", "Forward"),
            Separator,
            Item("navigate.declaration", "Declaration or Usages"),
            Item("navigate.implementation", "Implementation(s)"),
            Item("navigate.typeDeclaration", "Type Declaration"),
            Separator,
            Item("navigate.fileStructure", "File Structure"),
            Item("navigate.callHierarchy", "Call Hierarchy"),
            Separator,
            Item("navigate.nextMethod", "Next Method"),
            Item("navigate.previousMethod", "Previous Method"),
            Separator,
            Item("navigate.nextError", "Next Highlighted Error"),
            Item("navigate.prevError", "Previous Highlighted Error"),
        ],
    ),
    (
        "Code",
        &[
            Submenu("Code Completion", &[Item("code.completion", "Basic")]),
            Item("code.parameterInfo", "Parameter Info"),
            Item("code.quickDocumentation", "Quick Documentation"),
            Item("code.showIntentions", "Show Context Actions"),
            Separator,
            Item("code.insertLiveTemplate", "Insert Live Template…"),
            Item("code.surroundWith", "Surround With…"),
            Item("code.unwrap", "Unwrap/Remove…"),
            Separator,
            Item("code.reformat", "Reformat Code"),
            Item("code.autoIndentLines", "Auto-Indent Lines"),
            Item("code.optimizeImports", "Optimize Imports"),
            Separator,
            Item("code.commentLine", "Comment with Line Comment"),
            Item("code.commentBlock", "Comment with Block Comment"),
            Separator,
            Item("code.extendSelection", "Extend Selection"),
            Item("code.shrinkSelection", "Shrink Selection"),
            Item("code.duplicateLine", "Duplicate Line or Selection"),
            Item("code.deleteLine", "Delete Line"),
            Item("code.moveLineUp", "Move Line Up"),
            Item("code.moveLineDown", "Move Line Down"),
            Separator,
            Submenu(
                "Folding",
                &[
                    Item("code.foldToggle", "Expand/Collapse"),
                    Item("code.foldAll", "Collapse All"),
                    Item("code.unfoldAll", "Expand All"),
                    Separator,
                    Item("code.foldSelection", "Fold Selection / Remove Region"),
                ],
            ),
        ],
    ),
    (
        "Refactor",
        &[
            Item("refactor.thisMenu", "Refactor This…"),
            Separator,
            Item("refactor.rename", "Rename…"),
            Item("refactor.changeSignature", "Change Signature…"),
            Separator,
            Item("refactor.extractVariable", "Introduce Variable…"),
            Item("refactor.extractConstant", "Introduce Constant…"),
            Item("refactor.extractMethod", "Extract Method…"),
            Item("refactor.inline", "Inline…"),
            Separator,
            Item("refactor.move", "Move…"),
            Item("project.copyElement", "Copy…"),
            Item("refactor.safeDelete", "Safe Delete…"),
        ],
    ),
    (
        "Run",
        &[
            Item("run.run", "Run"),
            Item("run.debug", "Debug"),
            Item("run.runContext", "Run Context Configuration"),
            Item("profiler.openSnapshot", "Open Profiler Snapshot…"),
            Item("run.stop", "Stop"),
            Separator,
            Item("run.chooseConfig", "Run…"),
            Item("run.chooseDebugConfig", "Debug…"),
            Item("runAnything.show", "Run Anything…"),
            Item("run.editConfigs", "Edit Configurations…"),
            Separator,
            Item("debug.resume", "Resume Program"),
            Item("debug.pause", "Pause Program"),
            Item("debug.stepOver", "Step Over"),
            Item("debug.stepInto", "Step Into"),
            Item("debug.stepOut", "Step Out"),
            Item("debug.runToCursor", "Run to Cursor"),
            Item("debug.evaluate", "Evaluate Expression…"),
            Item("debug.quickEvaluate", "Quick Evaluate Expression"),
            Separator,
            Item("coverage.hide", "Hide Coverage"),
            Separator,
            Item("debug.toggleBreakpoint", "Toggle Line Breakpoint"),
            Item("debug.viewBreakpoints", "View Breakpoints…"),
        ],
    ),
    (
        "Git",
        &[
            Item("vcs.commit", "Commit…"),
            Item("vcs.push", "Push…"),
            Item("vcs.update", "Update Project…"),
            Item("vcs.pull", "Pull…"),
            Item("vcs.fetch", "Fetch"),
            Separator,
            Item("vcs.merge", "Merge…"),
            Item("vcs.rebase", "Rebase…"),
            Separator,
            Item("vcs.resolveConflicts", "Resolve Conflicts…"),
            Separator,
            Item("vcs.branches", "Branches…"),
            Item("vcs.newTag", "New Tag…"),
            Separator,
            Item("vcs.worktrees", "Worktrees…"),
            Separator,
            Item("vcs.showLog", "Show Git Log"),
            Submenu(
                "Uncommitted Changes",
                &[
                    Item("vcs.shelve", "Shelve Changes…"),
                    Item("vcs.showShelf", "Show Shelf"),
                    Item("vcs.stash", "Stash Changes…"),
                    Item("vcs.showStashes", "Show Stash"),
                    Item("vcs.unstash", "Unstash Changes…"),
                    Item("vcs.rollback", "Rollback…"),
                ],
            ),
            Submenu(
                "Current File",
                &[
                    Item("vcs.addToVcs", "Add to VCS"),
                    Separator,
                    Item("vcs.annotate", "Annotate with Git Blame"),
                    Item("vcs.showDiff", "Show Diff"),
                    Item("vcs.compareWithBranch", "Compare with Branch or Revision…"),
                    Item("vcs.showHistory", "Show History"),
                    Separator,
                    Item("vcs.localHistory", "Local History"),
                    Item("localHistory.putLabel", "Put Label…"),
                ],
            ),
            Separator,
            Submenu(
                "GitHub",
                &[
                    Item("github.createPullRequest", "Create Pull Request…"),
                    Item("github.openInBrowser", "Open on GitHub"),
                ],
            ),
            Item("vcs.manageRemotes", "Manage Remotes…"),
            Item("vcs.clone", "Clone…"),
        ],
    ),
    (
        "Tools",
        &[
            Item("http.newRequest", "New HTTP Request"),
            Item("http.showToolWindow", "HTTP Client"),
            Separator,
            Item("db.showToolWindow", "Database"),
            Item("db.newDataSource", "New Data Source…"),
            Item("db.openConsole", "Open Query Console"),
            Separator,
            Item("vim.toggle", "Vim"),
            Separator,
            Item("agents.showToolWindow", "Agent Panel"),
            Separator,
            Item("tools.extensions", "Extensions"),
        ],
    ),
    (
        "Window",
        &[
            Submenu(
                "Active Tool Window",
                &[
                    Item("toolwindow.hideActive", "Hide Active Tool Window"),
                    Item("toolwindow.maximize", "Maximize Tool Window"),
                    Item("toolwindow.closeContent", "Close Active Tab"),
                    Separator,
                    Item("toolwindow.focusEditor", "Focus Editor"),
                ],
            ),
            Submenu(
                "Editor Tabs",
                &[
                    Item("editor.nextTab", "Select Next Tab"),
                    Item("editor.prevTab", "Select Previous Tab"),
                    Separator,
                    Item("editor.pinTab", "Pin Tab"),
                    Item("editor.closeTab", "Close Tab"),
                    Item("editor.closeOtherTabs", "Close Other Tabs"),
                    Item("editor.closeAllTabs", "Close All Tabs"),
                    Item("editor.reopenClosedTab", "Reopen Closed Tab"),
                    Separator,
                    Item("editor.splitRight", "Split Right"),
                    Item("editor.splitDown", "Split Down"),
                    Item("editor.unsplit", "Unsplit"),
                    Item("editor.unsplitAll", "Unsplit All"),
                    Item("editor.nextSplitter", "Go to Next Splitter"),
                    Item("editor.prevSplitter", "Go to Previous Splitter"),
                ],
            ),
            Separator,
            Item("window.new", "New Window"),
            Item("window.mergeAllWindows", "Merge All Project Windows"),
            Item("window.detachTab", "Move Tab to New Window"),
            Item("window.nextTab", "Next Project Tab"),
            Item("window.previousTab", "Previous Project Tab"),
            Item("window.next", "Next Project Window"),
            Item("window.previous", "Previous Project Window"),
        ],
    ),
    (
        "Help",
        &[
            Item("navigate.findAction", "Find Action…"),
            Separator,
            Item("help.showLog", "Show Log in Finder"),
            Item("help.licenses", "View Dependency Licenses"),
            Item("help.welcome", "Show Welcome"),
        ],
    ),
];

/// The menu that lists the command `id`.
pub fn menu_of(id: &str) -> Option<&'static str> {
    static MENU_OF: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
        fn collect(
            menu: &'static str,
            entries: &'static [MenuEntry],
            menu_of: &mut HashMap<&'static str, &'static str>,
        ) {
            for entry in entries {
                match entry {
                    Item(id, _) => {
                        menu_of.entry(id).or_insert(menu);
                    }
                    Native(item) => {
                        menu_of.entry(item.id()).or_insert(menu);
                    }
                    Submenu(_, entries) => collect(menu, entries, menu_of),
                    Separator => {}
                }
            }
        }
        let mut menu_of = HashMap::new();
        for &(menu, entries) in MENUS {
            collect(menu, entries, &mut menu_of);
        }
        menu_of
    });
    MENU_OF.get(id).copied()
}

fn entries() -> Vec<ActionEntry> {
    use crate as app;
    vec![
        typed::<app::About>("app.about", "About One IDE"),
        typed::<app::Quit>("app.quit", "Quit One IDE"),
        entry("app.installCli", "Install CLI", "cli::InstallCliBinary"),
        // Navigate
        entry(
            "navigate.searchEverywhere",
            "Search Everywhere",
            "search_everywhere::Toggle",
        ),
        entry(
            "navigate.findAction",
            "Find Action…",
            "search_everywhere::ToggleActions",
        ),
        entry(
            "navigate.gotoClass",
            "Go to Class…",
            "project_symbols::Toggle",
        ),
        entry(
            "navigate.gotoFile",
            "Go to File…",
            "search_everywhere::ToggleFiles",
        ),
        entry(
            "navigate.gotoSymbol",
            "Go to Symbol…",
            "search_everywhere::ToggleSymbols",
        ),
        entry(
            "navigate.gotoLine",
            "Go to Line:Column…",
            "go_to_line::Toggle",
        ),
        entry("navigate.back", "Back", "pane::GoBack"),
        entry("navigate.forward", "Forward", "pane::GoForward"),
        entry(
            "navigate.recentFiles",
            "Recent Files",
            "recent_files::Toggle",
        ),
        entry("navigate.switcher", "Switcher", "tab_switcher::Toggle"),
        entry(
            "navigate.switcherBack",
            "Switcher (Backward)",
            "tab_switcher::Toggle",
        )
        .variant(r#"{"select_last":true}"#),
        entry(
            "navigate.declaration",
            "Go to Declaration or Usages",
            "editor::GoToDefinition",
        ),
        entry(
            "navigate.implementation",
            "Go to Implementation(s)",
            "editor::GoToImplementation",
        ),
        entry(
            "navigate.typeDeclaration",
            "Go to Type Declaration",
            "editor::GoToTypeDefinition",
        ),
        entry(
            "navigate.headerSource",
            "Switch Header/Source",
            "editor::SwitchSourceHeader",
        ),
        entry(
            "navigate.fileStructure",
            "File Structure",
            "outline::Toggle",
        ),
        entry(
            "navigate.callHierarchy",
            "Call Hierarchy",
            "call_hierarchy::ShowIncomingCalls",
        ),
        entry(
            "navigate.nextMethod",
            "Next Method",
            "editor::GoToNextSymbol",
        ),
        entry(
            "navigate.previousMethod",
            "Previous Method",
            "editor::GoToPreviousSymbol",
        ),
        entry(
            "navigate.nextError",
            "Next Highlighted Error",
            "editor::GoToDiagnostic",
        ),
        entry(
            "navigate.prevError",
            "Previous Highlighted Error",
            "editor::GoToPreviousDiagnostic",
        ),
        entry(
            "navigate.nextHighlightedUsage",
            "Next Highlighted Usage",
            "editor::GoToNextDocumentHighlight",
        ),
        entry(
            "navigate.prevHighlightedUsage",
            "Previous Highlighted Usage",
            "editor::GoToPreviousDocumentHighlight",
        ),
        entry(
            "navigate.toggleBookmark",
            "Toggle Bookmark",
            "editor::ToggleBookmark",
        ),
        entry(
            "navigate.toggleBookmarkWithMnemonic",
            "Toggle Bookmark with Mnemonic",
            "editor::ToggleBookmarkWithLabel",
        ),
        entry(
            "navigate.showBookmarks",
            "Show Bookmarks",
            "editor::ViewBookmarks",
        ),
        entry(
            "navigate.nextBookmark",
            "Next Bookmark",
            "editor::GoToNextBookmark",
        ),
        entry(
            "navigate.prevBookmark",
            "Previous Bookmark",
            "editor::GoToPreviousBookmark",
        ),
        // Find
        entry("find.inFile", "Find", "buffer_search::Deploy"),
        entry("find.replaceInFile", "Replace", "buffer_search::Deploy")
            .variant(r#"{"replace_enabled":true}"#),
        entry(
            "find.next",
            "Find Next Occurrence",
            "search::SelectNextMatch",
        ),
        entry(
            "find.previous",
            "Find Previous Occurrence",
            "search::SelectPreviousMatch",
        ),
        entry("find.inPath", "Find in Files…", "text_finder::Toggle"),
        entry(
            "find.replaceInPath",
            "Replace in Files…",
            "pane::DeploySearch",
        )
        .variant(r#"{"replace_enabled":true}"#),
        entry("find.usages", "Find Usages", "editor::FindAllReferences")
            .with(r#"{"always_open_multibuffer":true,"open_results_in":"picker"}"#),
        entry(
            "find.showUsages",
            "Show Usages",
            "editor::FindAllReferences",
        )
        .variant(r#"{"always_open_multibuffer":false,"open_results_in":"picker"}"#),
        // Code
        entry(
            "code.completion",
            "Basic Completion",
            "editor::ShowCompletions",
        ),
        entry(
            "editor.inlineCompletion.trigger",
            "Call Inline Completion",
            "editor::ShowEditPrediction",
        ),
        entry(
            "editor.inlineCompletion.accept",
            "Accept Inline Completion",
            "editor::AcceptEditPrediction",
        ),
        entry(
            "editor.inlineCompletion.acceptWord",
            "Accept Next Word of Inline Completion",
            "editor::AcceptNextWordEditPrediction",
        ),
        entry(
            "editor.inlineCompletion.next",
            "Next Inline Completion",
            "editor::NextEditPrediction",
        ),
        entry(
            "editor.inlineCompletion.previous",
            "Previous Inline Completion",
            "editor::PreviousEditPrediction",
        ),
        entry(
            "code.parameterInfo",
            "Parameter Info",
            "editor::ShowSignatureHelp",
        ),
        entry(
            "code.quickDocumentation",
            "Quick Documentation",
            "editor::Hover",
        ),
        entry(
            "code.showIntentions",
            "Show Context Actions",
            "editor::ToggleCodeActions",
        ),
        entry("code.reformat", "Reformat Code", "editor::Format"),
        entry(
            "code.autoIndentLines",
            "Auto-Indent Lines",
            "editor::AutoIndent",
        ),
        entry(
            "code.optimizeImports",
            "Optimize Imports",
            "editor::OrganizeImports",
        ),
        entry(
            "code.commentLine",
            "Comment with Line Comment",
            "editor::ToggleComments",
        )
        .with(r#"{"advance_downwards":true}"#),
        entry(
            "code.commentBlock",
            "Comment with Block Comment",
            "editor::ToggleBlockComments",
        ),
        entry(
            "code.extendSelection",
            "Extend Selection",
            "editor::SelectLargerSyntaxNode",
        ),
        entry(
            "code.shrinkSelection",
            "Shrink Selection",
            "editor::SelectSmallerSyntaxNode",
        ),
        entry(
            "code.duplicateLine",
            "Duplicate Line or Selection",
            "editor::DuplicateSelection",
        ),
        entry(
            "code.duplicateEntireLines",
            "Duplicate Entire Lines",
            "editor::DuplicateLineDown",
        ),
        entry("code.deleteLine", "Delete Line", "editor::DeleteLine"),
        entry("code.transpose", "Transpose", "editor::Transpose"),
        entry(
            "code.deleteToLineStart",
            "Delete to Line Start",
            "editor::DeleteToBeginningOfLine",
        ),
        entry(
            "code.deleteToLineEnd",
            "Delete to Line End",
            "editor::DeleteToEndOfLine",
        ),
        entry(
            "code.cutLineEnd",
            "Cut up to Line End",
            "editor::CutToEndOfLine",
        ),
        entry(
            "code.killToWordStart",
            "Delete to Word Start",
            "editor::DeleteToPreviousWordStart",
        ),
        entry(
            "code.killToWordEnd",
            "Delete to Word End",
            "editor::DeleteToNextWordEnd",
        ),
        entry(
            "code.deleteToWordStartInDifferentHumpsMode",
            "Delete to Word Start in Different \"CamelHumps\" Mode",
            "editor::DeleteToPreviousSubwordStart",
        ),
        entry(
            "code.deleteToWordEndInDifferentHumpsMode",
            "Delete to Word End in Different \"CamelHumps\" Mode",
            "editor::DeleteToNextSubwordEnd",
        ),
        entry("code.moveLineUp", "Move Line Up", "editor::MoveLineUp"),
        entry(
            "code.moveLineDown",
            "Move Line Down",
            "editor::MoveLineDown",
        ),
        entry(
            "code.surroundWith",
            "Surround With…",
            "editor::SurroundWith",
        ),
        entry(
            "code.insertLiveTemplate",
            "Insert Live Template…",
            "editor::InsertLiveTemplate",
        ),
        entry("code.unwrap", "Unwrap/Remove…", "editor::UnwrapSyntaxNode"),
        entry("code.fold", "Collapse", "editor::Fold"),
        entry("code.unfold", "Expand", "editor::UnfoldLines"),
        entry("code.foldToggle", "Expand/Collapse", "editor::ToggleFold"),
        entry("code.foldAll", "Collapse All", "editor::FoldAll"),
        entry("code.unfoldAll", "Expand All", "editor::UnfoldAll"),
        entry(
            "code.collapseRecursively",
            "Collapse Recursively",
            "editor::FoldRecursive",
        ),
        entry(
            "code.expandRecursively",
            "Expand Recursively",
            "editor::UnfoldRecursive",
        ),
        entry(
            "code.foldSelection",
            "Fold Selection / Remove Region",
            "editor::FoldSelectedRanges",
        ),
        entry(
            "code.addCaretNextOccurrence",
            "Add Selection for Next Occurrence",
            "editor::SelectNext",
        )
        .with(r#"{"replace_newest":false}"#),
        entry(
            "code.selectAllOccurrences",
            "Select All Occurrences",
            "editor::SelectAllMatches",
        ),
        entry(
            "code.unselectOccurrence",
            "Unselect Occurrence",
            "editor::UndoSelection",
        ),
        entry(
            "code.addCaretsToLineEnds",
            "Add Carets to Ends of Selected Lines",
            "editor::SplitSelectionIntoLines",
        ),
        entry(
            "code.startNewLine",
            "Start New Line",
            "editor::NewlineBelow",
        ),
        entry(
            "code.startNewLineBefore",
            "Start New Line Before Current",
            "editor::NewlineAbove",
        ),
        entry("code.joinLines", "Join Lines", "editor::JoinLines"),
        entry("code.toggleCase", "Toggle Case", "editor::ToggleCase"),
        entry(
            "code.sortLines",
            "Sort Lines",
            "editor::SortLinesCaseSensitive",
        ),
        entry("code.reverseLines", "Reverse Lines", "editor::ReverseLines"),
        entry(
            "code.uniqueLines",
            "Unique Lines",
            "editor::UniqueLinesCaseSensitive",
        ),
        entry("code.fillParagraph", "Fill Paragraph", "editor::Rewrap"),
        entry(
            "code.convertIndentsToSpaces",
            "Convert Indents to Spaces",
            "editor::ConvertIndentationToSpaces",
        ),
        entry(
            "code.convertIndentsToTabs",
            "Convert Indents to Tabs",
            "editor::ConvertIndentationToTabs",
        ),
        // Editor
        entry("edit.undo", "Undo", "editor::Undo"),
        entry("edit.redo", "Redo", "editor::Redo"),
        entry("edit.cut", "Cut", "editor::Cut"),
        entry("edit.copy", "Copy", "editor::Copy"),
        entry("edit.paste", "Paste", "editor::Paste"),
        entry("edit.selectAll", "Select All", "editor::SelectAll"),
        entry(
            "editor.cloneCaretAbove",
            "Clone Caret Above",
            "editor::AddSelectionAbove",
        )
        .with(r#"{"skip_soft_wrap":true}"#),
        entry(
            "editor.cloneCaretBelow",
            "Clone Caret Below",
            "editor::AddSelectionBelow",
        )
        .with(r#"{"skip_soft_wrap":true}"#),
        entry(
            "editor.matchBrace",
            "Move Caret to Matching Brace",
            "editor::MoveToEnclosingBracket",
        ),
        entry(
            "editor.swapSelectionBoundaries",
            "Swap Selection Boundaries",
            "editor::SwapSelectionEnds",
        ),
        entry("editor.selectLine", "Select Line", "editor::SelectLine"),
        entry("editor.up", "Up", "editor::MoveUp"),
        entry("editor.down", "Down", "editor::MoveDown"),
        entry("editor.left", "Left", "editor::MoveLeft"),
        entry("editor.right", "Right", "editor::MoveRight"),
        entry(
            "editor.lineStart",
            "Move Caret to Line Start",
            "editor::MoveToBeginningOfLine",
        ),
        entry(
            "editor.lineEnd",
            "Move Caret to Line End",
            "editor::MoveToEndOfLine",
        ),
        entry(
            "editor.textStart",
            "Move Caret to Text Start",
            "editor::MoveToBeginning",
        ),
        entry(
            "editor.textEnd",
            "Move Caret to Text End",
            "editor::MoveToEnd",
        ),
        entry(
            "editor.upWithSelection",
            "Up with Selection",
            "editor::SelectUp",
        ),
        entry(
            "editor.downWithSelection",
            "Down with Selection",
            "editor::SelectDown",
        ),
        entry(
            "editor.leftWithSelection",
            "Left with Selection",
            "editor::SelectLeft",
        ),
        entry(
            "editor.rightWithSelection",
            "Right with Selection",
            "editor::SelectRight",
        ),
        entry(
            "editor.lineStartWithSelection",
            "Move Caret to Line Start with Selection",
            "editor::SelectToBeginningOfLine",
        ),
        entry(
            "editor.lineEndWithSelection",
            "Move Caret to Line End with Selection",
            "editor::SelectToEndOfLine",
        ),
        entry(
            "editor.textStartWithSelection",
            "Move Caret to Text Start with Selection",
            "editor::SelectToBeginning",
        ),
        entry(
            "editor.textEndWithSelection",
            "Move Caret to Text End with Selection",
            "editor::SelectToEnd",
        ),
        entry(
            "editor.scrollToCenter",
            "Scroll to Center",
            "editor::ScrollCursorCenter",
        ),
        entry(
            "editor.scrollToTop",
            "Scroll to Top",
            "editor::ScrollCursorTop",
        ),
        entry(
            "editor.scrollToBottom",
            "Scroll to Bottom",
            "editor::ScrollCursorBottom",
        ),
        entry("editor.scrollUp", "Scroll Up", "editor::LineUp"),
        entry("editor.scrollDown", "Scroll Down", "editor::LineDown"),
        entry(
            "editor.codeBlockStart",
            "Move to Code Block Start",
            "editor::MoveToStartOfLargerSyntaxNode",
        ),
        entry(
            "editor.codeBlockEnd",
            "Move to Code Block End",
            "editor::MoveToEndOfLargerSyntaxNode",
        ),
        entry(
            "editor.codeBlockStartWithSelection",
            "Move to Code Block Start with Selection",
            "editor::SelectToStartOfLargerSyntaxNode",
        ),
        entry(
            "editor.codeBlockEndWithSelection",
            "Move to Code Block End with Selection",
            "editor::SelectToEndOfLargerSyntaxNode",
        ),
        entry(
            "editor.paragraphForward",
            "Forward Paragraph",
            "editor::MoveToEndOfParagraph",
        ),
        entry(
            "editor.paragraphBackward",
            "Backward Paragraph",
            "editor::MoveToStartOfParagraph",
        ),
        entry(
            "editor.paragraphForwardWithSelection",
            "Forward Paragraph with Selection",
            "editor::SelectToEndOfParagraph",
        ),
        entry(
            "editor.paragraphBackwardWithSelection",
            "Backward Paragraph with Selection",
            "editor::SelectToStartOfParagraph",
        ),
        entry(
            "editor.nextWordInDifferentHumpsMode",
            "Move to Next Word in Different \"CamelHumps\" Mode",
            "editor::MoveToNextSubwordEnd",
        ),
        entry(
            "editor.previousWordInDifferentHumpsMode",
            "Move to Previous Word in Different \"CamelHumps\" Mode",
            "editor::MoveToPreviousSubwordStart",
        ),
        entry(
            "editor.nextWordInDifferentHumpsModeWithSelection",
            "Move to Next Word in Different \"CamelHumps\" Mode with Selection",
            "editor::SelectToNextSubwordEnd",
        ),
        entry(
            "editor.previousWordInDifferentHumpsModeWithSelection",
            "Move to Previous Word in Different \"CamelHumps\" Mode with Selection",
            "editor::SelectToPreviousSubwordStart",
        ),
        entry("editor.copyPath", "Copy Path", "workspace::CopyPath"),
        entry(
            "editor.copyReference",
            "Copy Reference",
            "editor::CopyFileLocation",
        ),
        // Refactor
        entry(
            "refactor.thisMenu",
            "Refactor This…",
            "editor::RefactorThis",
        ),
        entry("refactor.rename", "Rename…", "editor::Rename"),
        entry(
            "refactor.changeSignature",
            "Change Signature…",
            "editor::RefactorChangeSignature",
        ),
        entry(
            "refactor.extractVariable",
            "Introduce Variable…",
            "editor::RefactorExtractVariable",
        ),
        entry(
            "refactor.extractMethod",
            "Extract Method…",
            "editor::RefactorExtractMethod",
        ),
        entry(
            "refactor.extractConstant",
            "Introduce Constant…",
            "editor::RefactorExtractConstant",
        ),
        entry("refactor.inline", "Inline…", "editor::RefactorInline"),
        entry("refactor.move", "Move…", "editor::RefactorMove"),
        entry(
            "refactor.safeDelete",
            "Safe Delete…",
            "project_panel::SafeDelete",
        ),
        // File and editor tabs
        entry("file.new", "New File…", "project_panel::NewFile"),
        entry("file.newUntitled", "Untitled File", "workspace::NewFile"),
        entry("file.openProject", "Open…", "workspace::Open"),
        entry("file.openFile", "Open File…", "workspace::OpenFiles"),
        entry(
            "welcome.recentProjects",
            "Recent Projects…",
            "projects::OpenRecent",
        ),
        entry(
            "project.attach",
            "Attach Project…",
            "workspace::AddFolderToProject",
        ),
        entry(
            "vcs.cloneProject",
            "Project from Version Control…",
            "git::Clone",
        ),
        entry(
            "file.closeProject",
            "Close Project",
            "workspace::CloseProject",
        ),
        entry(
            "remote.connect",
            "Remote Development…",
            "projects::OpenRemote",
        ),
        entry(
            "remote.reopenInContainer",
            "Reopen in Container",
            "projects::OpenDevContainer",
        ),
        entry("file.saveAs", "Save As…", "workspace::SaveAs"),
        entry("file.save", "Save All", "workspace::SaveAll"),
        entry(
            "templates.saveFileAsTemplate",
            "Save File as Template…",
            "editor::SaveFileAsTemplate",
        ),
        entry(
            "file.reloadFromDisk",
            "Reload from Disk",
            "editor::ReloadFile",
        ),
        entry(
            "file.toggleReadOnly",
            "Toggle Read-only Attribute",
            "workspace::ToggleReadOnlyFile",
        ),
        typed::<app::OpenSettings>("file.settings", "Settings…"),
        entry("editor.closeTab", "Close Tab", "pane::CloseActiveItem"),
        entry(
            "editor.reopenClosedTab",
            "Reopen Closed Tab",
            "pane::ReopenClosedItem",
        ),
        entry(
            "editor.closeAllTabs",
            "Close All Tabs",
            "pane::CloseAllItems",
        ),
        entry(
            "editor.closeOtherTabs",
            "Close Other Tabs",
            "pane::CloseOtherItems",
        ),
        entry(
            "editor.closeUnmodifiedTabs",
            "Close Unmodified Tabs",
            "pane::CloseCleanItems",
        ),
        entry(
            "editor.closeTabsToLeft",
            "Close Tabs to the Left",
            "pane::CloseItemsToTheLeft",
        ),
        entry(
            "editor.closeTabsToRight",
            "Close Tabs to the Right",
            "pane::CloseItemsToTheRight",
        ),
        entry("editor.pinTab", "Pin Tab", "pane::TogglePinTab"),
        entry(
            "editor.nextTab",
            "Select Next Tab",
            "pane::ActivateNextItem",
        ),
        entry(
            "editor.prevTab",
            "Select Previous Tab",
            "pane::ActivatePreviousItem",
        ),
        entry("editor.goToTab1", "Go to Tab 1", "pane::ActivateItem").variant("0"),
        entry("editor.goToTab2", "Go to Tab 2", "pane::ActivateItem").variant("1"),
        entry("editor.goToTab3", "Go to Tab 3", "pane::ActivateItem").variant("2"),
        entry("editor.goToTab4", "Go to Tab 4", "pane::ActivateItem").variant("3"),
        entry("editor.goToTab5", "Go to Tab 5", "pane::ActivateItem").variant("4"),
        entry("editor.goToTab6", "Go to Tab 6", "pane::ActivateItem").variant("5"),
        entry("editor.goToTab7", "Go to Tab 7", "pane::ActivateItem").variant("6"),
        entry("editor.goToTab8", "Go to Tab 8", "pane::ActivateItem").variant("7"),
        entry("editor.goToTab9", "Go to Tab 9", "pane::ActivateItem").variant("8"),
        entry(
            "editor.goToLastTab",
            "Select Last Tab",
            "pane::ActivateLastItem",
        ),
        entry("editor.splitRight", "Split Right", "pane::SplitRight"),
        entry("editor.splitDown", "Split Down", "pane::SplitDown"),
        entry(
            "editor.splitAndMoveRight",
            "Split and Move Right",
            "pane::SplitAndMoveRight",
        ),
        entry(
            "editor.splitAndMoveDown",
            "Split and Move Down",
            "pane::SplitAndMoveDown",
        ),
        entry("editor.unsplit", "Unsplit", "pane::JoinIntoNext"),
        entry("editor.unsplitAll", "Unsplit All", "pane::JoinAll"),
        entry(
            "editor.nextSplitter",
            "Go to Next Splitter",
            "workspace::ActivateNextPane",
        ),
        entry(
            "editor.prevSplitter",
            "Go to Previous Splitter",
            "workspace::ActivatePreviousPane",
        ),
        // View
        typed::<app::ToggleFullScreen>("window.toggleFullScreen", "Toggle Full Screen"),
        entry(
            "view.zoomIn",
            "Zoom In IDE",
            app::IncreaseUiFontSize::name_for_type(),
        ),
        entry(
            "view.zoomOut",
            "Zoom Out IDE",
            app::DecreaseUiFontSize::name_for_type(),
        ),
        entry(
            "view.resetZoom",
            "Reset IDE Zoom",
            app::ResetUiFontSize::name_for_type(),
        ),
        entry(
            "view.toggleTheme",
            "Toggle Light/Dark Theme",
            "theme::ToggleMode",
        ),
        entry(
            "editor.increaseFontSizeAll",
            "Increase Font Size in All Editors",
            app::IncreaseBufferFontSize::name_for_type(),
        ),
        entry(
            "editor.decreaseFontSizeAll",
            "Decrease Font Size in All Editors",
            app::DecreaseBufferFontSize::name_for_type(),
        ),
        entry(
            "editor.resetFontSize",
            "Reset Font Size",
            app::ResetBufferFontSize::name_for_type(),
        ),
        entry(
            "editor.resetFontSizeAll",
            "Reset Font Size in All Editors",
            app::ResetAllZoom::name_for_type(),
        ),
        entry(
            "editor.toggleSoftWrap",
            "Soft-Wrap",
            "editor::ToggleSoftWrap",
        ),
        entry(
            "editor.toggleLocalLineNumbers",
            "Show Line Numbers",
            "editor::ToggleLineNumbers",
        ),
        entry(
            "editor.toggleLocalIndentGuides",
            "Show Indent Guides",
            "editor::ToggleIndentGuides",
        ),
        entry(
            "editor.toggleBreadcrumbs",
            "Show Breadcrumbs",
            "editor::ToggleBreadcrumb",
        ),
        entry(
            "diff.compareWithClipboard",
            "Compare with Clipboard",
            "editor::DiffClipboardWithSelection",
        ),
        entry(
            "diff.nextDifference",
            "Next Difference",
            "merge_editor::NextDifference",
        ),
        entry(
            "diff.prevDifference",
            "Previous Difference",
            "merge_editor::PreviousDifference",
        ),
        entry(
            "view.notifications",
            "Notifications",
            "notifications::ToggleFocus",
        ),
        // Build and run
        entry("run.run", "Run", "title_bar::RunSelectedConfiguration"),
        entry(
            "run.debug",
            "Debug",
            "title_bar::DebugSelectedConfiguration",
        ),
        entry(
            "run.runContext",
            "Run Context Configuration",
            "editor::SpawnNearestTask",
        ),
        entry("run.stop", "Stop", "debugger::Stop"),
        entry("run.rerun", "Rerun", "task::Rerun"),
        entry(
            "run.chooseConfig",
            "Select Run/Debug Configuration…",
            "task::Spawn",
        ),
        entry("run.chooseDebugConfig", "Debug…", "debugger::Start"),
        entry("runAnything.show", "Run Anything…", "run_anything::Toggle"),
        entry(
            "run.editConfigs",
            "Edit Configurations…",
            "run_configurations::EditConfigurations",
        ),
        entry("debug.resume", "Resume Program", "debugger::Continue"),
        entry("debug.pause", "Pause Program", "debugger::Pause"),
        entry("debug.stepOver", "Step Over", "debugger::StepOver"),
        entry("debug.stepInto", "Step Into", "debugger::StepInto"),
        entry("debug.stepOut", "Step Out", "debugger::StepOut"),
        entry(
            "debug.runToCursor",
            "Run to Cursor",
            "debugger::RunToCursor",
        ),
        entry(
            "debug.evaluate",
            "Evaluate Expression…",
            "debugger::Evaluate",
        ),
        entry(
            "debug.quickEvaluate",
            "Quick Evaluate Expression",
            "debugger::EvaluateSelectedText",
        ),
        entry("debug.rerun", "Rerun Debug Session", "debugger::Rerun"),
        entry(
            "debug.toggleBreakpoint",
            "Toggle Line Breakpoint",
            "editor::ToggleBreakpoint",
        ),
        entry(
            "debug.viewBreakpoints",
            "View Breakpoints…",
            "debugger::ViewBreakpoints",
        ),
        entry(
            "debug.removeAllBreakpoints",
            "Remove All Breakpoints",
            "debugger::ClearAllBreakpoints",
        ),
        entry("coverage.hide", "Hide Coverage", "coverage::Clear"),
        entry(
            "profiler.openSnapshot",
            "Open Profiler Snapshot…",
            "profiler::OpenSnapshot",
        ),
        // Git
        entry("vcs.commit", "Commit…", "git_panel::ToggleFocus"),
        entry("vcs.push", "Push…", "git::Push"),
        entry("vcs.update", "Update Project…", "git::Pull"),
        entry("vcs.pull", "Pull…", "git::PullFrom"),
        entry("vcs.fetch", "Fetch", "git::Fetch"),
        entry("vcs.merge", "Merge…", "git::Merge"),
        entry("vcs.rebase", "Rebase…", "git::Rebase"),
        entry("vcs.manageRemotes", "Manage Remotes…", "git::ManageRemotes"),
        entry(
            "vcs.resolveConflicts",
            "Resolve Conflicts…",
            "merge_editor::ResolveConflicts",
        ),
        entry("vcs.branches", "Branches…", "git::Branch"),
        entry("vcs.newTag", "New Tag…", "git::CreateTagAtHead"),
        entry("vcs.worktrees", "Worktrees…", "git::Worktree"),
        entry(
            "vcs.showLog",
            "Show Git Log",
            "git_tool_window::ActivateLogTab",
        ),
        entry("vcs.shelve", "Shelve Changes…", "shelf::ShelveChanges"),
        entry("vcs.showShelf", "Show Shelf", "shelf::ShowShelf"),
        entry("vcs.stash", "Stash Changes…", "git::StashAll"),
        entry("vcs.showStashes", "Show Stash", "git::ViewStash"),
        entry("vcs.unstash", "Unstash Changes…", "git::StashPop"),
        entry("vcs.rollback", "Rollback…", "git::RestoreTrackedFiles"),
        entry("vcs.addToVcs", "Add to VCS", "git::Add"),
        entry("vcs.annotate", "Annotate with Git Blame", "git::Blame"),
        entry("vcs.showDiff", "Show Diff", "git::OpenFileDiff"),
        entry(
            "vcs.compareWithBranch",
            "Compare with Branch or Revision…",
            "git::CompareWithBranch",
        ),
        entry(
            "vcs.showHistory",
            "Show History for File",
            "git::FileHistory",
        ),
        entry(
            "vcs.localHistory",
            "Show Local History",
            "local_history::ShowHistory",
        ),
        entry(
            "localHistory.putLabel",
            "Local History: Put Label…",
            "local_history::PutLabel",
        ),
        entry(
            "localHistory.recentChanges",
            "Recent Changes",
            "local_history::RecentChanges",
        ),
        entry(
            "localHistory.showSelectionHistory",
            "Local History: Show History for Selection",
            "local_history::ShowHistoryForSelection",
        ),
        entry(
            "github.createPullRequest",
            "Create Pull Request…",
            "git::CreatePullRequest",
        ),
        entry(
            "github.openInBrowser",
            "Open on GitHub",
            "editor::OpenPermalinkToLine",
        ),
        entry("vcs.clone", "Get from Version Control…", "git::Clone"),
        entry("vcs.toggleAmend", "Amend Commit", "git::Amend"),
        entry("vcs.nextChange", "Next Change", "editor::GoToHunk"),
        entry(
            "vcs.prevChange",
            "Previous Change",
            "editor::GoToPreviousHunk",
        ),
        entry(
            "vcs.shelveSilently",
            "Shelve Silently",
            "shelf::ShelveSilently",
        ),
        entry(
            "vcs.unshelveSilently",
            "Unshelve Silently",
            "shelf::UnshelveSilently",
        ),
        entry(
            "vcs.shelf.rename",
            "Rename Shelved Changes…",
            "shelf::Rename",
        ),
        entry(
            "vcs.log.copyRevision",
            "Copy Revision Number",
            "git_graph::CopyCommitSha",
        ),
        entry(
            "vcs.log.focusTextFilter",
            "Focus Text Filter",
            "git_graph::FocusSearch",
        ),
        // Tools
        entry(
            "http.newRequest",
            "New HTTP Request",
            "http_client::NewRequest",
        ),
        entry(
            "http.showToolWindow",
            "HTTP Client",
            "http_client::ToggleFocus",
        ),
        entry(
            "http.runRequest",
            "Run HTTP Request at Caret",
            "http_client::RunRequest",
        ),
        entry(
            "http.runAll",
            "Run All HTTP Requests in File",
            "http_client::RunAllRequests",
        ),
        entry("db.showToolWindow", "Database", "database::ToggleFocus"),
        entry(
            "db.newDataSource",
            "New Data Source…",
            "database::NewDataSource",
        ),
        entry(
            "db.openConsole",
            "Open Query Console",
            "database::OpenConsole",
        ),
        entry(
            "db.execute",
            "Execute SQL Statement",
            "database::RunStatement",
        ),
        entry("db.refresh", "Refresh", "database::Refresh"),
        entry("db.disconnect", "Deactivate", "database::Disconnect"),
        entry("db.submitChanges", "Submit", "database::SubmitChanges"),
        entry("db.revertChanges", "Revert", "database::RevertChanges"),
        entry("db.addRow", "Add Row", "database::AddRow"),
        entry("db.deleteRows", "Delete Rows", "database::DeleteRows"),
        entry("db.exportData", "Export Data", "database::ExportResult"),
        entry("db.reloadPage", "Reload Page", "database::RefreshRows"),
        entry("vim.toggle", "Vim", "workspace::ToggleVimMode"),
        // Tool windows
        entry(
            "toolwindow.project",
            "Project",
            "project_panel::ToggleFocus",
        ),
        entry(
            "toolwindow.debug",
            "Debug Tool Window",
            "debug_panel::ToggleFocus",
        ),
        entry(
            "toolwindow.problems",
            "Problems",
            "diagnostics::ToggleFocus",
        ),
        entry(
            "toolwindow.structure",
            "Structure",
            "outline_panel::ToggleFocus",
        ),
        entry(
            "toolwindow.services",
            "Services",
            "services_panel::ToggleFocus",
        ),
        entry("toolwindow.git", "Git", "git_tool_window::ToggleFocus"),
        entry(
            "toolwindow.notifications",
            "Notifications",
            "notifications::ToggleFocus",
        ),
        entry("toolwindow.commit", "Commit", "git_panel::ToggleFocus"),
        entry("toolwindow.terminal", "Terminal", "terminal_panel::Toggle"),
        entry(
            "toolwindow.hideActive",
            "Hide Active Tool Window",
            "workspace::CloseActiveDock",
        ),
        entry(
            "toolwindow.hideAll",
            "Hide All Tool Windows",
            "workspace::ToggleAllDocks",
        ),
        entry(
            "toolwindow.maximize",
            "Maximize Tool Window",
            "workspace::ToggleZoom",
        ),
        entry(
            "toolwindow.closeContent",
            "Close Tool Window Tab",
            "pane::CloseActiveItem",
        ),
        entry(
            "toolwindow.focusEditor",
            "Focus Editor",
            "editor::ToggleFocus",
        ),
        // Window and help
        entry("window.new", "New Window", "workspace::NewWindow"),
        entry(
            "window.mergeAllWindows",
            "Merge All Project Windows",
            "window::MergeAllWindows",
        ),
        entry(
            "window.detachTab",
            "Move Tab to New Window",
            "window::MoveTabToNewWindow",
        ),
        entry(
            "window.nextTab",
            "Next Project Tab",
            "window::ShowNextWindowTab",
        ),
        entry(
            "window.previousTab",
            "Previous Project Tab",
            "window::ShowPreviousWindowTab",
        ),
        entry(
            "window.next",
            "Next Project Window",
            "workspace::ActivateNextWindow",
        ),
        entry(
            "window.previous",
            "Previous Project Window",
            "workspace::ActivatePreviousWindow",
        ),
        typed::<app::RevealLogInFileManager>("help.showLog", "Show Log in Finder"),
        // One IDE's own tool windows and menu entries
        entry("toolwindow.database", "Database", "database::ToggleFocus"),
        entry("toolwindow.http", "HTTP Client", "http_client::ToggleFocus"),
        entry("toolwindow.todo", "TODO", "todo_panel::ToggleFocus"),
        entry(
            "toolwindow.tests",
            "Test Results",
            "test_runner::ToggleFocus",
        ),
        entry("toolwindow.coverage", "Coverage", "coverage::ToggleFocus"),
        entry("toolwindow.profiler", "Profiler", "profiler::ToggleFocus"),
        typed::<app::Extensions>("tools.extensions", "Extensions"),
        typed::<app::OpenLicenses>("help.licenses", "View Dependency Licenses"),
        typed::<app::ShowWelcome>("help.welcome", "Show Welcome"),
        // Project view
        entry("project.newFile", "New File", "project_panel::NewFile"),
        entry(
            "project.newInThisDirectory",
            "New in This Directory…",
            "project_panel::NewElement",
        ),
        entry("project.rename", "Rename File…", "project_panel::Rename"),
        entry("project.move", "Move File…", "project_panel::MoveDialog"),
        entry("project.copyElement", "Copy…", "project_panel::CopyDialog"),
        entry("project.delete", "Delete…", "project_panel::Delete"),
        entry("project.copy", "Copy", "project_panel::Copy"),
        entry("project.cut", "Cut", "project_panel::Cut"),
        entry("project.paste", "Paste", "project_panel::Paste"),
        entry(
            "project.copyAbsolutePath",
            "Copy Absolute Path",
            "workspace::CopyPath",
        ),
        entry("project.open", "Jump to Source", "project_panel::Open"),
        entry(
            "project.openInRightSplit",
            "Open in Right Split",
            "project_panel::OpenSplitVertical",
        ),
        entry(
            "project.expandAll",
            "Expand All",
            "project_panel::ExpandAllEntries",
        ),
        entry(
            "project.collapseAll",
            "Collapse All",
            "project_panel::CollapseAllEntries",
        ),
        entry(
            "project.selectOpenedFile",
            "Select Opened File",
            "pane::RevealInProjectPanel",
        ),
        // Terminal, notebooks, previews, images and agents
        entry("terminal.new", "New Terminal Tab", "workspace::NewTerminal"),
        entry("notebook.runCell", "Run Cell", "notebook::Run"),
        entry(
            "notebook.runCellSelectBelow",
            "Run Cell and Select Below",
            "notebook::RunAndAdvance",
        ),
        entry(
            "markdown.previewOnly",
            "Markdown Preview",
            "markdown::OpenPreview",
        ),
        entry(
            "markdown.editorAndPreview",
            "Markdown Editor and Preview",
            "markdown::OpenPreviewToTheSide",
        ),
        entry("image.zoomIn", "Zoom In Image", "image_viewer::ZoomIn"),
        entry("image.zoomOut", "Zoom Out Image", "image_viewer::ZoomOut"),
        entry(
            "image.actualSize",
            "Actual Size",
            "image_viewer::ZoomToActualSize",
        ),
        entry(
            "image.fitToWindow",
            "Fit Zoom to Window",
            "image_viewer::FitToView",
        ),
        entry("agents.showToolWindow", "Agents", "agent::ToggleFocus"),
        entry("agents.newTask", "New Agent Task", "agent::NewThread"),
        entry(
            "agents.focusInput",
            "Focus Agent Input",
            "agent::FocusAgent",
        ),
        entry(
            "agents.sendToAgent",
            "Send to Agent",
            "agent::AddSelectionToThread",
        ),
    ]
}
