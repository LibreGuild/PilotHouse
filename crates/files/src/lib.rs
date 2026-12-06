//! Project files for PilotHouse.
//!
//! [`FilesPanel`] is the Files tab of the context panel: a lazily loaded file
//! tree, project text search, and open files in a code editor. The panel
//! watches the project folder, so edits made by agents or other tools show up
//! without a manual refresh (unsaved edits in the editor are never clobbered).
//!
//! The pure pieces are public for other features: [`fuzzy`] scores paths,
//! [`index_files`] lists a project's files (for `@file` mentions).

mod blame_view;
pub mod code_index;
mod code_intel;
pub mod diff_tab;
mod dir_tree;
pub mod editing;
mod file_index;
pub mod file_ops;
mod file_view;
mod files_panel;
mod find_bar;
pub mod fuzzy;
mod highlight;
pub mod large;
mod line_changes;
mod name_dialog;
mod quick_open;
pub mod roots;
mod search;
pub mod server_offer;
mod symbol_search;
pub mod symbols;
mod tree_drag;
mod tree_list;
mod tree_menu;
pub mod unsaved;
mod watcher;

pub use file_index::{FileList, index_files};
pub use file_view::{Ask, AskIntent, FileView, FileViewEvent, set_explains};
pub use files_panel::{FileTree, FilesPanel, FilesPanelEvent};
/// The syntax colouring the file editor uses, for other code editors (the
/// Utilities dialog's): one line of work per keystroke.
pub use highlight::factory as highlighter;
pub use tree_drag::DraggedFiles;
pub use watcher::{
    FilesChanged, Follower, IgnoredChanged, ProjectWatcher, WatchLimitReached, WatcherHub,
};

use gpui_kit::{App, KeyBinding, actions};

actions!(
    files,
    [
        /// Fuzzy-find a file and open it (⌘P).
        QuickOpen,
        /// Find a function, class or type by name in the workspace (⌘T).
        GoToSymbol,
        /// Open the file selected in the tree (Enter; arrows move and fold).
        OpenSelected,
        /// Search the whole project for text (⌘⇧F).
        FindInProject,
        /// Save the file in the focused editor (⌘S).
        SaveFile,
        /// Close the active file tab (⌘W).
        CloseFile,
        /// Every use of the symbol at the cursor (⇧F12).
        FindReferences,
        /// Rename the symbol at the cursor across the project (F2).
        RenameSymbol,
        /// The file's symbols (⌘⇧O).
        ShowOutline,
        /// Send the selected code to the chat with a question (⌘L).
        AskAboutSelection,
        /// Ask the agent to explain the selected code.
        ExplainSelection,
        /// Ask the agent to look for bugs in the selected code.
        FindBugsInSelection,
        /// Ask the agent to write tests for the selected code.
        WriteTestsForSelection,
        /// Say why the line at the cursor is there: the explanation of the
        /// change that wrote it.
        WhyIsThisHere,
        /// A new file in the selected folder of the tree.
        NewFile,
        /// A new folder in the selected folder of the tree.
        NewFolder,
        /// Rename the selected file or folder (F2).
        RenameEntry,
        /// Move the selected file or folder to the trash.
        TrashEntry,
        /// Pick the selected file or folder to paste elsewhere.
        CopyEntry,
        /// Pick the selected file or folder to move elsewhere.
        CutEntry,
        /// Paste what was copied or cut into the selected folder.
        PasteEntry,
        /// Copy the selected file or folder beside itself.
        DuplicateEntry,
        /// Show the selected file or folder in the system's file manager.
        RevealEntry,
        /// Copy the selected file's full path.
        CopyEntryPath,
        /// Copy the selected file's path within its folder.
        CopyRelativePath,
        /// Copy the selected code fenced as Markdown, with where it is from.
        CopyAsMarkdown,
        /// Copy where the selected lines are (`src/app.rs:10-14`).
        CopyReference,
        /// Copy a link to the selected lines on the repository's host.
        CopyLinkToLines,
        /// Copy the open file's full path.
        CopyFilePath,
        /// Copy the open file's path within its folder.
        CopyFileRelativePath,
        /// Show the open file in the system's file manager.
        RevealFile,
        /// Select the open file in the Files tree.
        RevealInFiles,
        /// Comment out the selected lines, or uncomment them (⌘/).
        ToggleComment,
        /// Delete the word before the cursor, never past the line's start
        /// (⌥⌫, Ctrl+Backspace).
        DeleteWordLeft,
        /// Delete the word after the cursor, never past the line's end.
        DeleteWordRight,
        /// Move the selected lines up (⌥↑).
        MoveLineUp,
        /// Move the selected lines down (⌥↓).
        MoveLineDown,
        /// Copy the selected lines above them (⇧⌥↑).
        CopyLineUp,
        /// Copy the selected lines below them (⇧⌥↓).
        CopyLineDown,
        /// Delete the selected lines (⌘⇧K).
        DeleteLine,
        /// Start a new line below the cursor's (⌘↵).
        InsertLineBelow,
        /// Start a new line above the cursor's (⌘⇧↵).
        InsertLineAbove,
        /// Select the word, then each next place it appears (⌘D).
        SelectNextOccurrence,
        /// Jump to a line (Ctrl+G).
        GoToLine,
        /// Back to where the cursor was before a jump or another file
        /// (⌃- on a Mac, Alt+← elsewhere).
        NavigateBack,
        /// Forward again after Back (⌃⇧-, Alt+→).
        NavigateForward,
    ]
);

/// The code editor's text, inside an open file (its keys win over the text
/// input's own).
const EDITOR_TEXT_CONTEXT: &str = "FileView > Input";

/// The key context of the Files tree, where its keys act on the selection.
pub const FILE_TREE_CONTEXT: &str = "FileTree";

/// Registers the file actions' key bindings. `QuickOpen` and `FindInProject`
/// are bound in the workspace context so they work from anywhere.
pub fn init(cx: &mut App, workspace_context: &'static str) {
    cx.bind_keys([
        KeyBinding::new(
            ph_ui::keys("secondary-p"),
            QuickOpen,
            Some(workspace_context),
        ),
        KeyBinding::new(
            ph_ui::keys("secondary-t"),
            GoToSymbol,
            Some(workspace_context),
        ),
        KeyBinding::new(ph_ui::keys("enter"), OpenSelected, Some("Tree")),
        KeyBinding::new(
            ph_ui::keys("secondary-shift-f"),
            FindInProject,
            Some(workspace_context),
        ),
        KeyBinding::new(
            ph_ui::keys("secondary-s"),
            SaveFile,
            Some(file_view::FILE_VIEW_CONTEXT),
        ),
        KeyBinding::new(
            ph_ui::keys("shift-f12"),
            FindReferences,
            Some(file_view::FILE_VIEW_CONTEXT),
        ),
        KeyBinding::new(
            ph_ui::keys("f2"),
            RenameSymbol,
            Some(file_view::FILE_VIEW_CONTEXT),
        ),
        KeyBinding::new(
            ph_ui::keys("secondary-shift-o"),
            ShowOutline,
            Some(file_view::FILE_VIEW_CONTEXT),
        ),
        KeyBinding::new(
            ph_ui::keys("secondary-l"),
            AskAboutSelection,
            Some(file_view::FILE_VIEW_CONTEXT),
        ),
        KeyBinding::new(
            ph_ui::keys("secondary-w"),
            CloseFile,
            Some(files_panel::FILES_PANEL_CONTEXT),
        ),
        // In the editor, ⌘N makes a file (beside the open one), as in VS
        // Code; elsewhere it starts a chat.
        KeyBinding::new(
            ph_ui::keys("secondary-n"),
            NewFile,
            Some(files_panel::FILES_PANEL_CONTEXT),
        ),
    ]);
    // Zoom takes ⌘- on a Mac (Ctrl+- elsewhere), as in VS Code; Back takes
    // what VS Code gives it there.
    let (back, forward) = if cfg!(target_os = "macos") {
        ("ctrl--", "ctrl-shift--")
    } else {
        ("alt-left", "alt-right")
    };
    cx.bind_keys([
        KeyBinding::new(back, NavigateBack, Some(files_panel::FILES_PANEL_CONTEXT)),
        KeyBinding::new(
            forward,
            NavigateForward,
            Some(files_panel::FILES_PANEL_CONTEXT),
        ),
    ]);
    // Over the editor's own keys (the same keys in its text input), so
    // these are bound after it and scoped to the input inside a file view.
    let text = Some(EDITOR_TEXT_CONTEXT);
    let word_left = if cfg!(target_os = "macos") {
        "alt-backspace"
    } else {
        "ctrl-backspace"
    };
    let word_right = if cfg!(target_os = "macos") {
        "alt-delete"
    } else {
        "ctrl-delete"
    };
    cx.bind_keys([
        KeyBinding::new(ph_ui::keys("secondary-/"), ToggleComment, text),
        KeyBinding::new(word_left, DeleteWordLeft, text),
        KeyBinding::new(word_right, DeleteWordRight, text),
        KeyBinding::new(ph_ui::keys("alt-up"), MoveLineUp, text),
        KeyBinding::new(ph_ui::keys("alt-down"), MoveLineDown, text),
        KeyBinding::new(ph_ui::keys("shift-alt-up"), CopyLineUp, text),
        KeyBinding::new(ph_ui::keys("shift-alt-down"), CopyLineDown, text),
        KeyBinding::new(ph_ui::keys("secondary-shift-k"), DeleteLine, text),
        KeyBinding::new(ph_ui::keys("secondary-enter"), InsertLineBelow, text),
        KeyBinding::new(ph_ui::keys("secondary-shift-enter"), InsertLineAbove, text),
        KeyBinding::new(ph_ui::keys("secondary-d"), SelectNextOccurrence, text),
        KeyBinding::new(ph_ui::keys("ctrl-g"), GoToLine, text),
    ]);
    let tree = Some(FILE_TREE_CONTEXT);
    let trash = if cfg!(target_os = "macos") {
        "secondary-backspace"
    } else {
        "delete"
    };
    cx.bind_keys([
        KeyBinding::new(ph_ui::keys("f2"), RenameEntry, tree),
        KeyBinding::new(ph_ui::keys(trash), TrashEntry, tree),
        KeyBinding::new(ph_ui::keys("secondary-c"), CopyEntry, tree),
        KeyBinding::new(ph_ui::keys("secondary-x"), CutEntry, tree),
        KeyBinding::new(ph_ui::keys("secondary-v"), PasteEntry, tree),
        KeyBinding::new(ph_ui::keys("secondary-d"), DuplicateEntry, tree),
        KeyBinding::new(ph_ui::keys("alt-secondary-r"), RevealEntry, tree),
        KeyBinding::new(ph_ui::keys("alt-secondary-c"), CopyEntryPath, tree),
        KeyBinding::new(ph_ui::keys("alt-shift-secondary-c"), CopyRelativePath, tree),
    ]);
}
