// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The commands of Arke: one list that the command palette (Ctrl+Shift+P) searches and the
//! Keyboard shortcuts settings edit.
//!
//! Each command is an action that already exists, plus its name (a locale key), where its keys are
//! bound and what they are by default. The defaults are still bound where the actions are declared
//! (`explorer.rs`, `workspace.rs`, ...); a test checks that this list agrees with them.
//!
//! Changed shortcuts are stored in `Settings::shortcuts` (only the changes). Whenever they change
//! the key map is built again: the defaults of a changed command are dropped and its new keys are
//! bound in the same places. Keys of text boxes are bound deeper than any command, so they keep
//! working whatever is assigned.

use std::collections::BTreeMap;

use gpui::{
    Action, App, Entity, Global, KeyBinding, KeyBindingContextPredicate, KeybindingKeystroke,
    Keystroke, OperatingSystem,
};
use rust_i18n::t;

use crate::custom_commands::CustomCommand;
use crate::settings::SettingsStore;

/// Where each kind of command is bound.
const WORKSPACE: &[&str] = &["Workspace"];
/// Workspace commands that yield to text boxes, where Option/Alt digits type characters.
pub(crate) const WORKSPACE_NOT_INPUT: &str = "Workspace && !TextInput";
const EXPLORER: &[&str] = &["Explorer"];
/// Also bound on the pages that cover a tab (`workspace.rs`).
const EXPLORER_PAGES: &[&str] = &[
    "Explorer",
    "HomePage",
    "SettingsPage",
    "RecycleBin",
    "WhatsNewPage",
];
const LIST: &[&str] = &["FileList"];
/// Where Tab walks the window's stops (`workspace/sidebar_keys.rs`).
const TAB_STOPS: &[&str] = &[
    "FileList",
    "Sidebar",
    "HomePage",
    "Toolbar",
    "PathBar",
    "FilterBar",
];

/// Command palette rows for recently run commands.
const RECENT_MAX: usize = 8;

/// The spelling used for persisted shortcut overrides.
const OS: OperatingSystem = OperatingSystem::Windows;

pub(crate) use default_keys::*;

#[cfg(target_os = "macos")]
mod default_keys {
    pub(crate) const FILE_COPY_KEYS: &[&str] = &["win-c", "ctrl-c"];
    pub(crate) const FILE_CUT_KEYS: &[&str] = &["win-x", "ctrl-x"];
    pub(crate) const FILE_PASTE_KEYS: &[&str] = &["win-v", "ctrl-v"];
    pub(crate) const FILE_UNDO_KEYS: &[&str] = &["win-z", "ctrl-z"];
    pub(crate) const FILE_REDO_KEYS: &[&str] = &["win-shift-z", "ctrl-y", "ctrl-shift-z"];
    pub(crate) const FILE_DELETE_KEYS: &[&str] = &["win-backspace", "delete"];
    pub(crate) const FILE_DELETE_PERMANENTLY_KEYS: &[&str] = &["alt-win-backspace", "shift-delete"];
    pub(crate) const COMMAND_PALETTE_KEYS: &[&str] = &["win-shift-p"];
    pub(crate) const GO_TO_FOLDER_KEYS: &[&str] = &["win-t"];
    pub(crate) const TOGGLE_SYNC_BROWSING_KEYS: &[&str] = &["win-shift-s"];
    pub(crate) const COMPARE_FOLDERS_KEYS: &[&str] = &["win-shift-d"];
    pub(crate) const TOGGLE_SIDEBAR_KEYS: &[&str] = &["win-b"];
    pub(crate) const CLOSE_TAB_KEYS: &[&str] = &["win-w"];
    pub(crate) const REOPEN_TAB_KEYS: &[&str] = &["win-shift-t"];
    pub(crate) const NEW_WINDOW_KEYS: &[&str] = &["win-n"];
    pub(crate) const OPEN_SETTINGS_KEYS: &[&str] = &["win-,"];
    pub(crate) const NEW_FOLDER_KEYS: &[&str] = &["win-shift-n"];
    pub(crate) const FIT_COLUMNS_KEYS: &[&str] = &["win-+"];
    pub(crate) const OPEN_IN_NEW_TAB_KEYS: &[&str] = &["win-enter", "ctrl-enter"];
    pub(crate) const PROPERTIES_KEYS: &[&str] = &["win-i"];
}

#[cfg(not(target_os = "macos"))]
mod default_keys {
    pub(crate) const FILE_COPY_KEYS: &[&str] = &["ctrl-c", "ctrl-insert"];
    pub(crate) const FILE_CUT_KEYS: &[&str] = &["ctrl-x"];
    pub(crate) const FILE_PASTE_KEYS: &[&str] = &["ctrl-v", "shift-insert"];
    pub(crate) const FILE_UNDO_KEYS: &[&str] = &["ctrl-z"];
    pub(crate) const FILE_REDO_KEYS: &[&str] = &["ctrl-y", "ctrl-shift-z"];
    pub(crate) const FILE_DELETE_KEYS: &[&str] = &["delete", "ctrl-d"];
    pub(crate) const FILE_DELETE_PERMANENTLY_KEYS: &[&str] = &["shift-delete"];
    pub(crate) const COMMAND_PALETTE_KEYS: &[&str] = &["ctrl-shift-p"];
    pub(crate) const GO_TO_FOLDER_KEYS: &[&str] = &["ctrl-t"];
    pub(crate) const TOGGLE_SYNC_BROWSING_KEYS: &[&str] = &["ctrl-shift-s"];
    pub(crate) const COMPARE_FOLDERS_KEYS: &[&str] = &["ctrl-shift-d"];
    pub(crate) const TOGGLE_SIDEBAR_KEYS: &[&str] = &["ctrl-b"];
    pub(crate) const CLOSE_TAB_KEYS: &[&str] = &["ctrl-w", "ctrl-f4"];
    pub(crate) const REOPEN_TAB_KEYS: &[&str] = &["ctrl-shift-t"];
    pub(crate) const NEW_WINDOW_KEYS: &[&str] = &["ctrl-n"];
    pub(crate) const OPEN_SETTINGS_KEYS: &[&str] = &["ctrl-,"];
    pub(crate) const NEW_FOLDER_KEYS: &[&str] = &["ctrl-shift-n"];
    pub(crate) const FIT_COLUMNS_KEYS: &[&str] = &["ctrl-+"];
    pub(crate) const OPEN_IN_NEW_TAB_KEYS: &[&str] = &["ctrl-enter"];
    pub(crate) const PROPERTIES_KEYS: &[&str] = &["alt-enter"];
}

/// The primary action modifier label for click/prose hints (`⌘` on macOS, `Ctrl` elsewhere).
pub(crate) const fn secondary_modifier_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl"
    }
}

pub(crate) struct Command {
    /// Stable name, stored in settings.
    pub(crate) id: &'static str,
    /// Locale key of the name.
    name: &'static str,
    /// Key contexts the keys are bound in.
    contexts: &'static [&'static str],
    /// Default keys, the first one is shown.
    keys: &'static [&'static str],
    explorer_defaults: bool,
    /// Keys bound outside the customisable defaults, left as they are when `keys` change.
    also: &'static [&'static str],
    /// Changes files (paste, delete, new folder, undo...), or ends Arke or changes what Windows
    /// opens folders with: never run through the integration API (`api.rs`), which only lists and
    /// runs the others. Mark new commands like these too.
    pub(crate) changes_files: bool,
    /// Works in every program, not only in Arke's windows (`global_hotkey.rs`): its keys are
    /// registered with the system instead of bound in the key map, and it has none by default.
    pub(crate) global: bool,
    make: Make,
}

/// What a command runs.
enum Make {
    /// An action of Arke's.
    Action(fn() -> Box<dyn Action>),
    /// One of the user's own commands (`custom_commands.rs`), by its key: `Command::name` is what
    /// the user called it.
    Own(&'static str),
}

impl Command {
    pub(crate) fn available(&self) -> bool {
        !cfg!(target_os = "macos") || !self.global
    }

    pub(crate) fn action(&self) -> Box<dyn Action> {
        match self.make {
            Make::Action(make) => make(),
            Make::Own(key) => Box::new(crate::custom_commands::RunCustomCommand(key)),
        }
    }

    /// The name in the current language. Ctrl+T's is that of the "+" button, which does the same:
    /// what it does is chosen in Settings (#2397).
    pub(crate) fn label(&self, cx: &App) -> String {
        if self.id == "go_to_folder" {
            return crate::workspace::new_tab_label(cx);
        }
        self.plain_label()
    }

    /// [`Self::label`] whatever is set, for other programs.
    pub(crate) fn plain_label(&self) -> String {
        match self.make {
            Make::Action(_) => t!(self.name).into_owned(),
            Make::Own(_) => self.name.to_owned(),
        }
    }

    /// The user's command `own`, as a command of the palette and the shortcuts: without a key
    /// until it is given one, and none for the integration API, as it can change files.
    fn of_own(own: &CustomCommand) -> Self {
        let key = own.key();
        Self {
            id: key,
            name: crate::custom_commands::intern(&own.name),
            contexts: EXPLORER,
            keys: &[],
            also: &[],
            changes_files: true,
            global: false,
            explorer_defaults: false,
            make: Make::Own(key),
        }
    }

    #[cfg(test)]
    pub(crate) const fn default_keys(&self) -> &'static [&'static str] {
        self.keys
    }

    #[cfg(test)]
    pub(crate) const fn also_keys(&self) -> &'static [&'static str] {
        self.also
    }
}

macro_rules! command {
    (@make $files:expr, $id:literal, $contexts:expr, $keys:expr, also [$($also:literal),*], $action:expr) => {
        command!(@entry $files, $id, $contexts, $keys, &[$($also),*], $action, false)
    };
    (@entry $files:expr, $id:literal, $contexts:expr, $keys:expr, $also:expr, $action:expr, $explorer:expr) => {
        Command {
            id: $id,
            // Braces: the locale key check reads `t!(` at the end of `concat!(` as a lookup.
            name: concat! { "cmd.", $id },
            contexts: $contexts,
            keys: $keys,
            also: $also,
            explorer_defaults: $explorer,
            changes_files: $files,
            global: false,
            make: Make::Action(|| Box::new($action)),
        }
    };
    // A command that changes files (`Command::changes_files`).
    (files $id:literal, $contexts:expr, [$($key:literal),*], $action:expr) => {
        command!(@make true, $id, $contexts, &[$($key),*], also [], $action)
    };
    (files $id:literal, $contexts:expr, $keys:expr, $action:expr) => {
        command!(@make true, $id, $contexts, $keys, also [], $action)
    };
    ($id:literal, $contexts:expr, [$($key:literal),*], also [$($also:literal),*], $action:expr) => {
        command!(@make false, $id, $contexts, &[$($key),*], also [$($also),*], $action)
    };
    ($id:literal, $contexts:expr, [$($key:literal),*], $action:expr) => {
        command!(@make false, $id, $contexts, &[$($key),*], also [], $action)
    };
    ($id:literal, $contexts:expr, $keys:expr, $action:expr) => {
        command!(@make false, $id, $contexts, $keys, also [], $action)
    };
}

macro_rules! explorer_command {
    ($id:literal, $contexts:expr, $mac:literal, [$($other:literal),+], $action:expr $(, $hardware:literal)?) => {
        command!(@entry false, $id, $contexts,
            if cfg!(target_os = "macos") { &[$mac] } else { &[$($other),+] },
            if cfg!(target_os = "macos") { &[] } else { &[$($hardware)?] },
            $action, true)
    };
}

pub(crate) static COMMANDS: &[Command] = &[
    command!(
        "command_palette",
        WORKSPACE,
        COMMAND_PALETTE_KEYS,
        crate::workspace::OpenCommandPalette
    ),
    command!(
        "go_to_folder",
        WORKSPACE,
        GO_TO_FOLDER_KEYS,
        crate::workspace::OpenPalette
    ),
    command!("new_tab", WORKSPACE, [], crate::workspace::NewTab),
    command!(
        "duplicate_tab",
        WORKSPACE,
        [],
        crate::workspace::DuplicateTab
    ),
    command!(
        "open_terminal",
        WORKSPACE,
        [],
        crate::workspace::OpenTerminal
    ),
    command!(
        "new_window",
        WORKSPACE,
        NEW_WINDOW_KEYS,
        crate::workspace::NewWindow
    ),
    command!(
        "close_tab",
        WORKSPACE,
        CLOSE_TAB_KEYS,
        crate::workspace::CloseTab
    ),
    command!(
        "reopen_closed_tab",
        WORKSPACE,
        REOPEN_TAB_KEYS,
        crate::workspace::ReopenClosedTab
    ),
    command!(
        "next_tab",
        WORKSPACE,
        ["ctrl-tab", "ctrl-pagedown"],
        crate::workspace::NextTab
    ),
    command!(
        "prev_tab",
        WORKSPACE,
        ["ctrl-shift-tab", "ctrl-pageup"],
        crate::workspace::PrevTab
    ),
    // No keys by default: which ones other file managers use for the split differs, and everyone
    // who asked wanted to choose their own (#1960, #2055, #2278).
    command!("toggle_split", WORKSPACE, [], crate::workspace::ToggleSplit),
    command!("swap_panes", WORKSPACE, [], crate::workspace::SwapPanes),
    command!(
        "same_folder_in_other_pane",
        WORKSPACE,
        [],
        crate::workspace::SameFolderInOtherPane
    ),
    command!(
        "switch_to_tab_1",
        &[WORKSPACE_NOT_INPUT],
        ["alt-1"],
        crate::workspace::SwitchToTab1
    ),
    command!(
        "switch_to_tab_2",
        &[WORKSPACE_NOT_INPUT],
        ["alt-2"],
        crate::workspace::SwitchToTab2
    ),
    command!(
        "switch_to_tab_3",
        &[WORKSPACE_NOT_INPUT],
        ["alt-3"],
        crate::workspace::SwitchToTab3
    ),
    command!(
        "toggle_sync_browsing",
        WORKSPACE,
        TOGGLE_SYNC_BROWSING_KEYS,
        crate::workspace::ToggleSyncBrowsing
    ),
    command!(
        "compare_folders",
        WORKSPACE,
        COMPARE_FOLDERS_KEYS,
        crate::workspace::CompareFolders
    ),
    command!(
        "toggle_sidebar",
        WORKSPACE,
        TOGGLE_SIDEBAR_KEYS,
        crate::workspace::ToggleSidebar
    ),
    command!(
        "focus_next_region",
        WORKSPACE,
        ["f6"],
        crate::workspace::sidebar_keys::FocusNextRegion
    ),
    command!(
        "focus_prev_region",
        WORKSPACE,
        ["shift-f6"],
        crate::workspace::sidebar_keys::FocusPrevRegion
    ),
    command!(
        "open_workspaces",
        WORKSPACE,
        [],
        crate::workspace::OpenWorkspaces
    ),
    command!(
        "open_settings",
        WORKSPACE,
        OPEN_SETTINGS_KEYS,
        crate::workspace::OpenSettings
    ),
    command!(
        "open_setup_guide",
        WORKSPACE,
        [],
        crate::workspace::OpenSetupGuide
    ),
    // The notification area icon's commands, for a PC that hides the icon (#2491). No keys by
    // default: quitting by a slip closes every window.
    command!(
        files "toggle_takeover",
        WORKSPACE,
        [],
        crate::workspace::ToggleTakeover
    ),
    command!(files "quit", WORKSPACE, [], crate::workspace::Quit),
    command!("edit_layout", WORKSPACE, [], crate::layout::EditLayout),
    // No key by default (#2206): there is no convention for screen reader commands, and Arke's
    // defaults stay off the keys screen readers use; it is in the palette and can be given one in
    // Settings.
    command!(
        "read_status_line",
        WORKSPACE,
        [],
        crate::workspace::ReadStatusLine
    ),
    // The shelf's buttons, for the keyboard (#2203); Ctrl+Shift+A, below, adds to it.
    command!("show_shelf", WORKSPACE, [], crate::workspace::ShowShelf),
    command!(
        files "shelf_copy_here",
        WORKSPACE,
        [],
        crate::workspace::ShelfCopyHere
    ),
    command!(
        files "shelf_move_here",
        WORKSPACE,
        [],
        crate::workspace::ShelfMoveHere
    ),
    command!("clear_shelf", WORKSPACE, [], crate::workspace::ClearShelf),
    command!(
        "go_up",
        EXPLORER_PAGES,
        ["alt-up"],
        also["backspace"],
        crate::explorer::GoUp
    ),
    // No key by default (#878): File Explorer on Windows 11 gives Alt+Home nothing, so neither
    // does Arke; it is in the palette and can be given one in Settings.
    command!("go_home", WORKSPACE, [], crate::workspace::GoHome),
    explorer_command!(
        "go_back",
        EXPLORER_PAGES,
        "win-[",
        ["alt-left"],
        crate::explorer::GoBack,
        "back"
    ),
    explorer_command!(
        "go_forward",
        EXPLORER_PAGES,
        "win-]",
        ["alt-right"],
        crate::explorer::GoForward,
        "forward"
    ),
    explorer_command!(
        "focus_path_bar",
        EXPLORER_PAGES,
        "win-l",
        ["ctrl-l", "alt-d"],
        crate::explorer::FocusPathBar
    ),
    explorer_command!(
        "focus_filter",
        EXPLORER_PAGES,
        "win-f",
        ["ctrl-f"],
        crate::explorer::FocusFilter
    ),
    explorer_command!(
        "focus_search",
        EXPLORER_PAGES,
        "win-shift-f",
        ["ctrl-shift-f"],
        crate::explorer::FocusSearch
    ),
    explorer_command!(
        "focus_computer_search",
        EXPLORER_PAGES,
        "win-k",
        ["ctrl-k"],
        crate::explorer::FocusComputerSearch
    ),
    // From any program: no key by default, registered with the system (`global_hotkey.rs`, #293).
    // Run from the palette it does what Ctrl+K does.
    Command {
        id: crate::global_hotkey::COMMAND_ID,
        name: "cmd.global_search",
        contexts: &[],
        keys: &[],
        also: &[],
        changes_files: false,
        global: true,
        explorer_defaults: false,
        make: Make::Action(|| Box::new(crate::explorer::FocusComputerSearch)),
    },
    explorer_command!(
        "refresh",
        if cfg!(target_os = "macos") {
            &["Explorer", "RecycleBin"]
        } else {
            EXPLORER
        },
        "win-r",
        ["f5", "ctrl-r"],
        crate::explorer::Refresh
    ),
    explorer_command!(
        "toggle_search_mode",
        EXPLORER,
        "alt-win-s",
        ["alt-s"],
        crate::explorer::ToggleSearchMode
    ),
    // AppKit reports Command-Shift-Period as Command with the shifted character.
    explorer_command!(
        "toggle_hidden",
        EXPLORER,
        "win->",
        ["ctrl-h"],
        crate::explorer::ToggleHidden
    ),
    // No key by default (#880): it is in the palette and can be given one in Settings.
    command!(
        "toggle_extensions",
        EXPLORER,
        [],
        crate::explorer::ToggleExtensions
    ),
    // No key by default (#180): the button over the preview pane's details does the same.
    command!(
        "toggle_preview_details",
        EXPLORER,
        [],
        crate::explorer::TogglePreviewDetails
    ),
    // No key by default (#489): a group header's menu does the same.
    command!(
        "collapse_all_groups",
        EXPLORER,
        [],
        crate::explorer::CollapseAllGroups
    ),
    command!(
        "expand_all_groups",
        EXPLORER,
        [],
        crate::explorer::ExpandAllGroups
    ),
    explorer_command!(
        "copy_as_path",
        EXPLORER,
        "alt-win-c",
        ["ctrl-shift-c"],
        crate::explorer::CopyAsPath
    ),
    explorer_command!(
        "add_to_shelf",
        EXPLORER,
        "win-shift-a",
        ["ctrl-shift-a"],
        crate::explorer::AddToShelf
    ),
    command!(@make false,
        "copy",
        EXPLORER,
        FILE_COPY_KEYS, also [],
        crate::explorer::ops::CopyFiles
    ),
    command!(@make false, "cut", EXPLORER, FILE_CUT_KEYS, also [], crate::explorer::ops::CutFiles),
    command!(@make true,
        "paste",
        EXPLORER,
        FILE_PASTE_KEYS, also [],
        crate::explorer::ops::PasteFiles
    ),
    command!(
        files "paste_shortcut",
        EXPLORER,
        [],
        crate::explorer::ops::PasteShortcut
    ),
    command!(
        files "delete",
        EXPLORER,
        FILE_DELETE_KEYS,
        crate::explorer::ops::DeleteFiles
    ),
    command!(
        files "delete_permanently",
        EXPLORER,
        FILE_DELETE_PERMANENTLY_KEYS,
        crate::explorer::ops::DeletePermanently
    ),
    command!("rename", EXPLORER, ["f2"], crate::explorer::ops::RenameFile),
    command!(
        "properties",
        LIST,
        PROPERTIES_KEYS,
        crate::explorer::ShowProperties
    ),
    command!(
        files "new_folder",
        EXPLORER,
        NEW_FOLDER_KEYS,
        crate::explorer::ops::NewFolder
    ),
    command!(@make true,
        "undo",
        crate::explorer::ops::UNDO_CONTEXTS,
        FILE_UNDO_KEYS, also [],
        crate::explorer::ops::UndoFileOp
    ),
    command!(
        files "redo",
        crate::explorer::ops::UNDO_CONTEXTS,
        FILE_REDO_KEYS,
        crate::explorer::ops::RedoFileOp
    ),
    command!(
        "view_details",
        EXPLORER,
        ["ctrl-shift-6"],
        crate::explorer::ViewDetails
    ),
    command!(
        "view_icons_extra_large",
        EXPLORER,
        ["ctrl-shift-1"],
        crate::explorer::ViewIconsExtraLarge
    ),
    command!(
        "view_icons",
        EXPLORER,
        ["ctrl-shift-2"],
        crate::explorer::ViewIcons
    ),
    command!(
        "view_icons_medium",
        EXPLORER,
        ["ctrl-shift-3"],
        crate::explorer::ViewIconsMedium
    ),
    command!(
        "view_icons_small",
        EXPLORER,
        ["ctrl-shift-4"],
        crate::explorer::ViewIconsSmall
    ),
    command!(
        "view_list",
        EXPLORER,
        ["ctrl-shift-5"],
        crate::explorer::ViewList
    ),
    command!("view_columns", EXPLORER, [], crate::explorer::ViewColumns),
    command!(
        "view_photos",
        EXPLORER,
        ["ctrl-shift-9"],
        crate::explorer::ViewPhotos
    ),
    command!("toggle_tree", EXPLORER, [], crate::explorer::ToggleTree),
    command!(
        "select_all",
        LIST,
        if cfg!(target_os = "macos") {
            &["win-a"]
        } else {
            &["ctrl-a"]
        },
        crate::explorer::SelectAll
    ),
    // Explorer's Ctrl+numpad plus (Command+numpad plus on macOS): fit every Details column.
    command!(
        "fit_columns",
        LIST,
        FIT_COLUMNS_KEYS,
        crate::explorer::FitColumns
    ),
    command!(
        "invert_selection",
        LIST,
        [],
        crate::explorer::InvertSelection
    ),
    command!(
        "quick_look",
        LIST,
        ["space", "shift-space"],
        crate::explorer::SpacePreview
    ),
    command!(
        "open_in_new_tab",
        LIST,
        OPEN_IN_NEW_TAB_KEYS,
        crate::explorer::OpenInNewTab
    ),
    // No key by default: Shift+Enter is "open location" in search results.
    command!("open_in_split", LIST, [], crate::explorer::OpenInSplit),
    command!(
        "open_location",
        LIST,
        ["shift-enter"],
        crate::explorer::OpenLocation
    ),
    command!(
        "focus_other_pane",
        LIST,
        [],
        crate::explorer::FocusOtherPane
    ),
    command!(
        "focus_next_stop",
        TAB_STOPS,
        ["tab"],
        crate::workspace::sidebar_keys::FocusNextStop
    ),
    command!(
        "focus_prev_stop",
        TAB_STOPS,
        ["shift-tab"],
        crate::workspace::sidebar_keys::FocusPrevStop
    ),
    command!(
        files "copy_to_peer",
        LIST,
        ["alt-c"],
        crate::explorer::CopyToPeer
    ),
    command!(
        files "move_to_peer",
        LIST,
        ["alt-m"],
        crate::explorer::MoveToPeer
    ),
];

pub(crate) fn find(id: &str) -> Option<&'static Command> {
    if crate::custom_commands::is_key(id) {
        return OWN.read().iter().copied().find(|c| c.id == id);
    }
    COMMANDS.iter().find(|c| c.id == id)
}

/// Commands that move keyboard focus into Arke's window (a box, the palette, a page). When one is
/// run through the integration API the window comes to the front, so typing goes where the
/// caller expects; the others leave the foreground alone.
const MOVES_FOCUS: &[&str] = &[
    "command_palette",
    "go_to_folder",
    "open_workspaces",
    "open_settings",
    "edit_layout",
    "focus_next_region",
    "focus_prev_region",
    "focus_path_bar",
    "focus_filter",
    "focus_search",
    "focus_computer_search",
    "global_search",
    "focus_other_pane",
    "show_shelf",
];

/// Whether running command `id` moves keyboard focus into Arke's window.
pub(crate) fn moves_focus(id: &str) -> bool {
    MOVES_FOCUS.contains(&id)
}

/// The commands the integration API may run (`api.rs`): all but the ones that change files.
pub(crate) fn runnable() -> impl Iterator<Item = &'static Command> {
    COMMANDS
        .iter()
        .filter(|c| c.available() && !c.changes_files)
}

/// Stored shortcut changes: command id to keys.
pub(crate) type Overrides = BTreeMap<String, Vec<String>>;

/// Default chord of `command` that yields to another command's persisted override.
fn yielded_default(command: &Command, overrides: &Overrides) -> Option<&'static str> {
    if overrides.contains_key(command.id) {
        return None;
    }
    if !cfg!(target_os = "macos") || !command.explorer_defaults {
        return None;
    }
    let reserved = *command.keys.first()?;
    overrides
        .iter()
        .any(|(other_id, keys)| {
            other_id != command.id
                && find(other_id).is_some_and(Command::available)
                && keys
                    .iter()
                    .any(|k| canonical(k).as_deref() == Some(reserved))
        })
        .then_some(reserved)
}

/// The keys of `command`, as changed in `overrides` or else its defaults.
pub(crate) fn keys_of(command: &Command, overrides: &Overrides) -> Vec<String> {
    if let Some(keys) = overrides.get(command.id) {
        return keys.clone();
    }
    let yielded = yielded_default(command, overrides);
    command
        .keys
        .iter()
        .copied()
        .filter(|k| yielded != Some(*k))
        .map(str::to_owned)
        .collect()
}

/// The key shown for `command`: its first one.
pub(crate) fn shown_key(command: &Command, overrides: &Overrides, cx: &App) -> Option<String> {
    let key = keys_of(command, overrides).into_iter().next()?;
    if cfg!(target_os = "macos") && command.id == "toggle_hidden" && key == "win->" {
        Some("⇧⌘.".to_owned())
    } else {
        Some(display(&key, cx))
    }
}

/// The key shown for command `id` under the current shortcut overrides.
pub(crate) fn hint(id: &str, cx: &App) -> Option<String> {
    let command = find(id)?;
    if let Some(store) = SettingsStore::try_global(cx) {
        shown_key(command, &store.read(cx).settings.shortcuts, cx)
    } else {
        shown_key(command, &Overrides::new(), cx)
    }
}

/// The key command `id` has now, as shown, for a text that names it (`None`: the user cleared
/// its keys, or there is no such command). Costs a lookup and no copy of the changes.
pub(crate) fn key_now(id: &str, cx: &App) -> Option<String> {
    let command = find(id)?;
    match SettingsStore::try_global(cx) {
        Some(store) => shown_key(command, &store.read(cx).settings.shortcuts, cx),
        None => shown_key(command, &Overrides::new(), cx),
    }
}

/// `label` followed by the key command `id` has now, in the brackets the language uses ("Back
/// (Alt+Left)"); the label alone when the user cleared its keys.
pub(crate) fn with_key(label: impl std::fmt::Display, id: &str, cx: &App) -> String {
    with_key_in(label, id, &rust_i18n::locale(), cx)
}

/// [`with_key`] with the brackets of `locale`, for a text made in another language than the one
/// shown.
pub(crate) fn with_key_in(
    label: impl std::fmt::Display,
    id: &str,
    locale: &str,
    cx: &App,
) -> String {
    let label = label.to_string();
    match key_now(id, cx) {
        Some(shortcut) => t!(
            "key.with",
            locale = locale,
            label = label,
            shortcut = shortcut
        )
        .into_owned(),
        None => label,
    }
}

/// `ctrl-shift-p` as `Ctrl+Shift+P`. A key Windows reports as the shifted symbol (`ctrl-_`, which
/// is what recording Ctrl+Shift+- stores and what older settings hold) is shown as the keys
/// pressed, `Ctrl+Shift+-`, using the current keyboard layout (#883).
pub(crate) fn display(chord: &str, cx: &App) -> String {
    let mapper = cx.keyboard_mapper();
    display_with(chord, |key| {
        KeybindingKeystroke::new_with_mapper(key, false, mapper.as_ref())
    })
}

/// [`display`] with `map` standing for the keyboard layout.
fn display_with(chord: &str, map: impl FnOnce(Keystroke) -> KeybindingKeystroke) -> String {
    let Ok(key) = Keystroke::parse_with_os(chord, OS) else {
        return chord.to_owned();
    };
    // The layout turns `ctrl-_` into Ctrl+Shift with the key `-`, the way the keymap matches it.
    let key = map(key);
    let m = *key.modifiers();
    let mut out = String::new();
    if cfg!(target_os = "macos") {
        for (on, glyph) in [
            (m.control, "⌃"),
            (m.alt, "⌥"),
            (m.shift, "⇧"),
            (m.platform, "⌘"),
        ] {
            if on {
                out.push_str(glyph);
            }
        }
    } else {
        for (on, name) in [
            (m.control, "Ctrl+"),
            (m.alt, "Alt+"),
            (m.platform, "Win+"),
            (m.shift, "Shift+"),
        ] {
            if on {
                out.push_str(name);
            }
        }
    }
    let mut chars = key.key().chars();
    if cfg!(target_os = "macos")
        && let Some(symbol) = match key.key() {
            "enter" => Some("↩"),
            "tab" => Some("⇥"),
            "backspace" => Some("⌫"),
            "delete" => Some("⌦"),
            "escape" => Some("⎋"),
            "up" => Some("↑"),
            "down" => Some("↓"),
            "left" => Some("←"),
            "right" => Some("→"),
            "home" => Some("↖"),
            "end" => Some("↘"),
            "pageup" => Some("⇞"),
            "pagedown" => Some("⇟"),
            _ => None,
        }
    {
        out.push_str(symbol);
        return out;
    }
    if let Some(first) = chars.next() {
        out.extend(first.to_uppercase());
        out.push_str(chars.as_str());
    }
    out
}

/// A key written the one way every key is stored in (modifier order, spelling), or `None` when it
/// is not a single keystroke.
pub(crate) fn canonical(chord: &str) -> Option<String> {
    let mut parts = chord.split_whitespace();
    let (Some(one), None) = (parts.next(), parts.next()) else {
        return None;
    };
    Keystroke::parse_with_os(one, OS)
        .ok()
        .map(|k| k.unparse(OS))
}

/// A pressed keystroke in the form shortcuts are stored in.
pub(crate) fn chord_of(key: &Keystroke) -> Option<String> {
    canonical(&key.unparse(OS))
}

/// Whether a recorded keystroke can be a shortcut: not a bare key that a text box would take as
/// typing. Control, Alt or Win with a key, a function key, Delete or Backspace (#881 #891; text
/// boxes bind both deeper, so they keep deleting), or Tab with or without Shift, which are a
/// command's own keys and could otherwise not be given back to it (#2768).
pub(crate) fn assignable(key: &Keystroke) -> bool {
    if key.is_modifier_key() {
        return false;
    }
    let m = key.modifiers;
    let function_key = key
        .key
        .strip_prefix('f')
        .is_some_and(|n| n.parse::<u8>().is_ok_and(|n| (1..=24).contains(&n)));
    let deleting = key.key == "delete" || (key.key == "backspace" && !m.shift);
    m.control || m.alt || m.platform || function_key || deleting || key.key == "tab"
}

/// Whether `binding` is a list-only key (`Command::also`) that another command has been given in
/// Settings: Backspace goes up in the list unless it was given to something else (#881 #891).
fn shadowed_also(binding: &KeyBinding, overrides: &Overrides) -> bool {
    let [key] = binding.keystrokes() else {
        return false;
    };
    let chord = key.unparse(OS);
    // Arke's own only: the user's commands have no such keys.
    COMMANDS.iter().any(|c| {
        c.available()
            && c.also
                .iter()
                .any(|a| canonical(a).as_deref() == Some(chord.as_str()))
            && binding.action().partial_eq(&*c.action())
            && holder(&chord, c.id, overrides).is_some()
    })
}

/// [`assignable`], and for a command that works in every program also a key the system can
/// register for it: with Control, Alt or Win, so it doesn't take a key from every text box.
pub(crate) fn assignable_to(command: &Command, key: &Keystroke) -> bool {
    assignable(key)
        && (!command.global
            || chord_of(key)
                .and_then(|c| crate::platform::hotkey::Chord::parse(&c))
                .is_some_and(|c| c.has_command_modifier()))
}

/// The command whose keys include `chord`, other than `except`.
pub(crate) fn holder(chord: &str, except: &str, overrides: &Overrides) -> Option<&'static Command> {
    all().into_iter().find(|c| {
        c.available()
            && c.id != except
            && keys_of(c, overrides)
                .iter()
                .any(|k| canonical(k).as_deref() == Some(chord))
    })
}

/// Gives `chord` to `id`: in the place of its key `at`, or as one more key (#2399). With `take`
/// the command that had it loses it, and gets the key it takes the place of. Stores only what
/// differs from the defaults.
pub(crate) fn assign(
    overrides: &mut Overrides,
    id: &str,
    at: Option<usize>,
    chord: &str,
    take: bool,
) {
    let Some(command) = find(id) else {
        return;
    };
    let mut keys = keys_of(command, overrides);
    let given_up = at.and_then(|at| keys.get(at)).cloned();
    if take && let Some(other) = holder(chord, id, overrides) {
        let mut left = without(keys_of(other, overrides), chord);
        left.extend(given_up);
        set(overrides, other, left);
    }
    match at.and_then(|at| keys.get_mut(at)) {
        Some(key) => chord.clone_into(key),
        None => keys.push(chord.to_owned()),
    }
    // Once, where it was first: a key the command has already is not added again.
    let mut seen = std::collections::HashSet::new();
    keys.retain(|k| seen.insert(canonical(k)));
    set(overrides, command, keys);
}

/// `keys` but `chord`.
fn without(mut keys: Vec<String>, chord: &str) -> Vec<String> {
    keys.retain(|k| canonical(k).as_deref() != Some(chord));
    keys
}

/// Takes the key `at` away from `id`, and leaves it the others.
pub(crate) fn remove_key(overrides: &mut Overrides, id: &str, at: usize) {
    if let Some(command) = find(id) {
        let mut keys = keys_of(command, overrides);
        if at < keys.len() {
            keys.remove(at);
            set(overrides, command, keys);
        }
    }
}

/// The default keys of `id` that other commands have been given since, each with the command that
/// has it now: what [`reset`] takes back from them (#2415).
pub(crate) fn taken_defaults(id: &str, overrides: &Overrides) -> Vec<(String, &'static Command)> {
    let Some(command) = find(id) else {
        return Vec::new();
    };
    command
        .keys
        .iter()
        .filter_map(|key| {
            let chord = canonical(key)?;
            let other = holder(&chord, id, overrides)?;
            Some((chord, other))
        })
        .collect()
}

/// Gives `id` its default keys back; a command that was given one of them loses it.
pub(crate) fn reset(overrides: &mut Overrides, id: &str) {
    for (chord, other) in taken_defaults(id, overrides) {
        let left = without(keys_of(other, overrides), &chord);
        set(overrides, other, left);
    }
    overrides.remove(id);
}

/// Takes every key away from `id`: stored as an empty list, which is a change like any other
/// (a command without keys by default has nothing to store). Resetting brings the defaults back.
pub(crate) fn clear(overrides: &mut Overrides, id: &str) {
    if let Some(command) = find(id) {
        set(overrides, command, Vec::new());
    }
}

/// Keeps `keys` for `command` unless they are its defaults.
fn set(overrides: &mut Overrides, command: &Command, keys: Vec<String>) {
    if keys
        .iter()
        .map(String::as_str)
        .eq(command.keys.iter().copied())
    {
        overrides.remove(command.id);
    } else {
        overrides.insert(command.id.to_owned(), keys);
    }
}

/// Remembers that `id` was just run.
pub(crate) fn remember(recent: &mut Vec<String>, id: &str) {
    recent.retain(|r| r != id);
    recent.insert(0, id.to_owned());
    recent.truncate(RECENT_MAX);
}

/// Commands for the palette: the ones run lately first, then the rest in list order.
pub(crate) fn palette_order(recent: &[String]) -> Vec<&'static Command> {
    let mut out: Vec<&Command> = recent
        .iter()
        .filter_map(|id| find(id))
        .filter(|command| command.available())
        .collect();
    for command in all().into_iter().filter(|command| command.available()) {
        if !out.iter().any(|c| c.id == command.id) {
            out.push(command);
        }
    }
    out
}

// --- Key map ---

/// Installs the selected Explorer defaults in their registered contexts. Legacy
/// hardware keys on other platforms stay in the Explorer context.
pub(crate) fn bind_explorer_defaults(cx: &mut App) {
    let mut bindings = Vec::new();
    for command in COMMANDS.iter().filter(|command| command.explorer_defaults) {
        let contexts = command
            .contexts
            .iter()
            .map(|&context| (context, command.keys));
        for (context, keys) in contexts.chain([("Explorer", command.also)]) {
            if keys.is_empty() {
                continue;
            }
            let Ok(predicate) = KeyBindingContextPredicate::parse(context) else {
                log::error!("Invalid key context {context} for {}", command.id);
                continue;
            };
            let predicate = std::rc::Rc::new(predicate);
            for key in keys {
                match KeyBinding::load(
                    key,
                    command.action(),
                    Some(std::rc::Rc::clone(&predicate)),
                    false,
                    None,
                    cx,
                ) {
                    Ok(binding) => bindings.push(binding),
                    Err(error) => log::error!("Invalid shortcut {key} for {}: {error}", command.id),
                }
            }
        }
    }
    cx.bind_keys(bindings);
}

/// Every default binding.
pub(crate) fn bind_defaults(cx: &mut App) {
    crate::text_input::bind_keys(cx);
    crate::explorer::bind_keys(cx);
    crate::workspace::bind_keys(cx);
    crate::palette::bind_keys(cx);
    #[cfg(target_os = "macos")]
    crate::platform::bind_app_menu_keys(cx);
}

/// What `key` is with the right Alt where that is AltGr, which presses Ctrl as well, if it is to
/// work there too. Only Alt+Enter does in File Explorer; AltGr with a letter types a character.
pub(crate) fn with_alt_gr(key: &str) -> Option<&'static str> {
    (!cfg!(target_os = "macos") && key == "alt-enter").then_some("ctrl-alt-enter")
}

/// Whether `binding` is `chord` bound to `command`'s action.
fn matches_binding(command: &Command, chord: &str, binding: &KeyBinding) -> bool {
    let [key] = binding.keystrokes() else {
        return false;
    };
    binding.action().partial_eq(&*command.action())
        && canonical(chord).is_some_and(|k| k == key.unparse(OS))
}

/// Whether `binding` is one of the default keys of `command`, which new keys replace.
fn replaces(command: &Command, binding: &KeyBinding) -> bool {
    command
        .keys
        .iter()
        .flat_map(|k| [Some(*k), with_alt_gr(k)])
        .flatten()
        .any(|k| matches_binding(command, k, binding))
}

/// The key map with `overrides` applied: bindings of changed commands are replaced.
fn rebuild(overrides: &Overrides, cx: &mut App) {
    cx.clear_key_bindings();
    bind_defaults(cx);
    if overrides.is_empty() {
        return;
    }
    let changed: Vec<&Command> = all()
        .into_iter()
        .filter(|c| c.available() && overrides.contains_key(c.id))
        .collect();
    let yielded: Vec<(&Command, &str)> = COMMANDS
        .iter()
        .filter_map(|c| yielded_default(c, overrides).map(|k| (c, k)))
        .collect();
    let map = cx.key_bindings();
    let kept: Vec<KeyBinding> = map
        .borrow()
        .bindings()
        .filter(|b| {
            !changed.iter().any(|c| replaces(c, b))
                && !yielded.iter().any(|(c, k)| matches_binding(c, k, b))
                && !shadowed_also(b, overrides)
        })
        .cloned()
        .collect();
    let mut bindings = Vec::new();
    for command in &changed {
        for context in command.contexts {
            let Ok(predicate) = KeyBindingContextPredicate::parse(context) else {
                continue;
            };
            let predicate = std::rc::Rc::new(predicate);
            let keys = keys_of(command, overrides);
            let alt_gr = keys.iter().filter_map(|key| with_alt_gr(key));
            for key in keys.iter().map(String::as_str).chain(alt_gr) {
                // `load` maps keys like Shift+2 the way the keyboard produces them.
                if let Ok(binding) = KeyBinding::load(
                    key,
                    command.action(),
                    Some(std::rc::Rc::clone(&predicate)),
                    false,
                    None,
                    cx,
                ) {
                    bindings.push(binding);
                }
            }
        }
    }
    {
        let mut map = map.borrow_mut();
        map.clear();
        map.add_bindings(kept);
    }
    cx.bind_keys(bindings);
}

/// The shortcuts last applied, and the user's commands they were applied with.
struct Applied(Overrides, Vec<&'static str>);

impl Global for Applied {}

/// Binds the keys and keeps them in step with the settings: a change of shortcuts rebinds at once.
pub(crate) fn init(store: &Entity<SettingsStore>, cx: &mut App) {
    apply(store, cx);
    cx.observe(store, |store, cx| apply(&store, cx)).detach();
    cx.on_keyboard_layout_change(rebind).detach();
}

/// Another keyboard layout: the same keys bound again. Shift with a digit types another character
/// there (Shift+6 is `^` on an English keyboard and `:` on a Russian one), and a binding keeps the
/// character of the layout it was loaded with.
pub(crate) fn rebind(cx: &mut App) {
    if let Some(overrides) = cx.try_global::<Applied>().map(|a| a.0.clone()) {
        rebuild(&overrides, cx);
    }
}

fn apply(store: &Entity<SettingsStore>, cx: &mut App) {
    let settings = &store.read(cx).settings;
    set_own(&settings.commands);
    let same = cx.try_global::<Applied>().is_some_and(|a| {
        a.0 == settings.shortcuts
            && (a.1.iter().copied()).eq(settings.commands.iter().map(CustomCommand::key))
    });
    if same {
        return;
    }
    let own = crate::custom_commands::keys(&settings.commands);
    let overrides = settings.shortcuts.clone();
    rebuild(&overrides, cx);
    cx.set_global(Applied(overrides, own));
}

/// The user's own commands, as commands: they follow [`COMMANDS`] in the palette and in Settings.
static OWN: parking_lot::RwLock<Vec<&'static Command>> = parking_lot::RwLock::new(Vec::new());

/// Takes `commands` as the user's own. One that was there with the same name is kept as it was;
/// each other is made once and stays for as long as Arke runs, as the ones built in do.
fn set_own(commands: &[CustomCommand]) {
    let is = |have: &&'static Command, own: &CustomCommand| {
        have.id == own.key() && have.name == own.name
    };
    let mut kept = OWN.write();
    if kept.len() == commands.len() && kept.iter().zip(commands).all(|(have, own)| is(have, own)) {
        return;
    }
    *kept = commands
        .iter()
        .map(|own| {
            let have = kept.iter().copied().find(|have| is(have, own));
            have.unwrap_or_else(|| Box::leak(Box::new(Command::of_own(own))))
        })
        .collect();
}

/// Every command: Arke's, then the user's own.
pub(crate) fn all() -> Vec<&'static Command> {
    let own = OWN.read();
    COMMANDS.iter().chain(own.iter().copied()).collect()
}

#[cfg(test)]
mod focus_tests {
    use super::*;

    #[test]
    fn explorer_defaults_select_only_the_current_platform() {
        for (id, mac, other) in [
            ("go_back", "win-[", &["alt-left"][..]),
            ("go_forward", "win-]", &["alt-right"][..]),
            ("refresh", "win-r", &["f5", "ctrl-r"][..]),
            ("focus_path_bar", "win-l", &["ctrl-l", "alt-d"][..]),
            ("focus_filter", "win-f", &["ctrl-f"][..]),
            ("focus_search", "win-shift-f", &["ctrl-shift-f"][..]),
            ("focus_computer_search", "win-k", &["ctrl-k"][..]),
            ("toggle_search_mode", "alt-win-s", &["alt-s"][..]),
            ("toggle_hidden", "win->", &["ctrl-h"][..]),
            ("copy_as_path", "alt-win-c", &["ctrl-shift-c"][..]),
            ("add_to_shelf", "win-shift-a", &["ctrl-shift-a"][..]),
        ] {
            let command = find(id).expect("registered Explorer command");
            let claimed = Overrides::from([("new_tab".to_owned(), vec![mac.to_owned()])]);
            if cfg!(target_os = "macos") {
                assert_eq!(command.default_keys(), [mac], "{id}");
                assert!(keys_of(command, &claimed).is_empty(), "{id}");
            } else {
                assert_eq!(command.default_keys(), other, "{id}");
                assert_eq!(keys_of(command, &claimed), other, "{id}");
            }
        }
    }

    #[test]
    fn focus_moving_commands_are_real_and_runnable() {
        for id in MOVES_FOCUS {
            let command = find(id).unwrap_or_else(|| panic!("no command {id}"));
            assert!(!command.changes_files, "{id} changes files");
        }
        assert!(moves_focus("focus_search"));
        assert!(!moves_focus("refresh"));
        assert!(!moves_focus("copy_as_path"));
        assert!(!moves_focus("toggle_hidden"));
    }

    #[test]
    fn focus_command_default_labels_match_platform() {
        let path_bar = find("focus_path_bar").unwrap();
        let filter = find("focus_filter").unwrap();
        if cfg!(target_os = "macos") {
            assert_eq!(path_bar.default_keys(), &["win-l"]);
            assert_eq!(filter.default_keys(), &["win-f"]);
            assert_eq!(
                holder("win-l", "refresh", &Overrides::new()).map(|c| c.id),
                Some("focus_path_bar")
            );
            assert_eq!(
                holder("win-f", "refresh", &Overrides::new()).map(|c| c.id),
                Some("focus_filter")
            );
        } else {
            assert_eq!(path_bar.default_keys(), &["ctrl-l", "alt-d"]);
            assert_eq!(filter.default_keys(), &["ctrl-f"]);
            assert_eq!(
                holder("win-l", "refresh", &Overrides::new()).map(|c| c.id),
                None
            );
            assert_eq!(
                holder("win-f", "refresh", &Overrides::new()).map(|c| c.id),
                None
            );
        }

        let displays: &[(&str, &str)] = if cfg!(target_os = "macos") {
            &[
                ("win-l", "⌘L"),
                ("win-f", "⌘F"),
                ("win-shift-f", "⇧⌘F"),
                ("alt-win-c", "⌥⌘C"),
                ("ctrl-alt-shift-win-x", "⌃⌥⇧⌘X"),
                ("ctrl-shift-u", "⌃⇧U"),
                ("alt-up", "⌥↑"),
                ("shift-tab", "⇧⇥"),
                ("win-enter", "⌘↩"),
                ("ctrl-enter", "⌃↩"),
            ]
        } else {
            &[
                ("win-l", "Win+L"),
                ("win-f", "Win+F"),
                ("win-shift-f", "Win+Shift+F"),
                ("alt-win-c", "Alt+Win+C"),
            ]
        };
        for (chord, expected) in displays {
            assert_eq!(
                display_with(chord, KeybindingKeystroke::from_keystroke),
                *expected,
                "{chord}"
            );
        }

        // Canonical persisted spelling stays Windows-pinned (`win-*`), never rewritten to `cmd-*`
        // or display glyphs.
        for (chord, expected) in [
            ("cmd-l", "win-l"),
            ("cmd-f", "win-f"),
            ("cmd-shift-f", "win-shift-f"),
            ("alt-cmd-c", "alt-win-c"),
        ] {
            assert_eq!(canonical(chord).as_deref(), Some(expected), "{chord}");
        }
        for (chord, expected) in [("cmd-l", "win-l"), ("cmd-f", "win-f")] {
            assert_eq!(
                chord_of(&Keystroke::parse(chord).unwrap()).as_deref(),
                Some(expected),
                "{chord}"
            );
        }
    }

    #[test]
    fn focus_command_defaults_and_override_precedence_match_platform() {
        let path_bar = find("focus_path_bar").unwrap();
        let filter = find("focus_filter").unwrap();
        // Explicit persisted overrides and unbinds override platform defaults cleanly.
        let mut overrides = Overrides::from([
            ("focus_path_bar".to_owned(), vec!["ctrl-l".to_owned()]),
            ("focus_filter".to_owned(), vec!["ctrl-f".to_owned()]),
        ]);
        assert_eq!(keys_of(path_bar, &overrides), vec!["ctrl-l"]);
        assert_eq!(keys_of(filter, &overrides), vec!["ctrl-f"]);

        clear(&mut overrides, "focus_path_bar");
        clear(&mut overrides, "focus_filter");
        assert!(keys_of(path_bar, &overrides).is_empty());
        assert!(keys_of(filter, &overrides).is_empty());

        // Persisted overrides on other commands claim the chord before a macOS default.
        let claimed = Overrides::from([
            ("new_tab".to_owned(), vec!["win-f".to_owned()]),
            ("toggle_sidebar".to_owned(), vec!["cmd-l".to_owned()]),
        ]);
        if cfg!(target_os = "macos") {
            assert!(keys_of(path_bar, &claimed).is_empty());
            assert!(keys_of(filter, &claimed).is_empty());
        } else {
            assert_eq!(keys_of(path_bar, &claimed), vec!["ctrl-l", "alt-d"]);
            assert_eq!(keys_of(filter, &claimed), vec!["ctrl-f"]);
        }
        assert_eq!(
            holder("win-f", "refresh", &claimed).map(|c| c.id),
            Some("new_tab")
        );
        assert_eq!(
            holder("win-l", "refresh", &claimed).map(|c| c.id),
            Some("toggle_sidebar")
        );

        // Terminal overrides claim their chord; unavailable global commands do not.
        let unavailable = Overrides::from([
            ("open_terminal".to_owned(), vec!["win-f".to_owned()]),
            ("global_search".to_owned(), vec!["win-l".to_owned()]),
        ]);
        if cfg!(target_os = "macos") {
            assert!(keys_of(filter, &unavailable).is_empty());
            assert_eq!(keys_of(path_bar, &unavailable), vec!["win-l"]);
            assert_eq!(
                holder("win-f", "refresh", &unavailable).map(|c| c.id),
                Some("open_terminal")
            );
            assert_eq!(
                holder("win-l", "refresh", &unavailable).map(|c| c.id),
                Some("focus_path_bar")
            );
        } else {
            assert_eq!(
                holder("win-f", "refresh", &unavailable).map(|c| c.id),
                Some("open_terminal")
            );
            assert_eq!(
                holder("win-l", "refresh", &unavailable).map(|c| c.id),
                Some("global_search")
            );
        }
    }
}

#[cfg(test)]
mod global_tests {
    use super::*;

    fn key(text: &str) -> Keystroke {
        Keystroke::parse_with_os(text, OS).unwrap()
    }

    #[test]
    fn the_global_command_has_no_key_and_needs_a_modifier() {
        let global = find("global_search").unwrap();
        assert!(global.global && global.keys.is_empty());
        assert_eq!(COMMANDS.iter().filter(|c| c.global).count(), 1);
        // A function key is a fine shortcut in Arke, but not for every program.
        let refresh = find("refresh").unwrap();
        assert!(assignable_to(refresh, &key("f9")));
        assert!(!assignable_to(global, &key("f9")));
        assert!(!assignable_to(global, &key("shift-delete")));
        // Tab goes between controls everywhere; in Arke it can be given to a command (#2768).
        for tab in ["tab", "shift-tab"] {
            assert!(assignable_to(refresh, &key(tab)), "{tab}");
            assert!(!assignable_to(global, &key(tab)), "{tab}");
        }
        assert!(assignable_to(global, &key("ctrl-alt-f")));
        assert!(assignable_to(global, &key("win-space")));
    }

    /// #1688: Windows hands over the character Shift made (`>`) with Shift gone, so Alt+Shift+.
    /// arrives as `alt->`. It has to be a key the system can register, like Ctrl+Alt+. is.
    #[test]
    fn the_global_command_takes_alt_shift_with_punctuation() {
        let global = find("global_search").unwrap();
        for pressed in [
            "alt->", "alt-<", "alt-\"", "alt-?", "alt-:", "alt-_", "alt-+",
        ] {
            assert!(assignable_to(global, &key(pressed)), "{pressed}");
        }
        assert!(assignable_to(global, &key("ctrl-alt-.")));
    }
}

/// #883: Shift with a symbol key is shown as the keys pressed, not as the symbol Windows reports.
/// Windows only: GPUI makes a keystroke shown apart from the one pressed only there.
#[cfg(all(test, windows))]
mod shifted_symbol_tests {
    use super::*;

    /// The shifted symbols of a US keyboard's number and punctuation rows, and their keys.
    const US_ROW: &[(&str, &str)] = &[
        ("~", "`"),
        ("!", "1"),
        ("@", "2"),
        ("#", "3"),
        ("$", "4"),
        ("%", "5"),
        ("^", "6"),
        ("&", "7"),
        ("*", "8"),
        ("(", "9"),
        (")", "0"),
        ("_", "-"),
        ("+", "="),
        ("{", "["),
        ("}", "]"),
        ("|", "\\"),
        (":", ";"),
        ("\"", "'"),
        ("<", ","),
        (">", "."),
        ("?", "/"),
    ];

    /// What the Windows keyboard mapper does on a US layout: `ctrl-_` and `ctrl-shift--` both
    /// become Control and Shift on the key `-`.
    fn us_layout(mut key: Keystroke) -> KeybindingKeystroke {
        let mut shown = key.modifiers;
        if let Some((_, base)) = US_ROW.iter().find(|(symbol, _)| *symbol == key.key) {
            shown.shift = true;
            key.modifiers.shift = false;
            return KeybindingKeystroke::new(key, shown, (*base).to_owned());
        }
        if key.modifiers.shift
            && let Some((symbol, base)) = US_ROW.iter().find(|(_, base)| *base == key.key)
        {
            let base = (*base).to_owned();
            (*symbol).clone_into(&mut key.key);
            key.modifiers.shift = false;
            return KeybindingKeystroke::new(key, shown, base);
        }
        KeybindingKeystroke::from_keystroke(key)
    }

    fn shown(chord: &str) -> String {
        display_with(chord, us_layout)
    }

    #[test]
    fn a_shifted_symbol_is_shown_as_the_keys_pressed() {
        assert_eq!(shown("ctrl-_"), "Ctrl+Shift+-");
        // The way a hand-written or default binding spells it.
        assert_eq!(shown("ctrl-shift--"), "Ctrl+Shift+-");
        for (symbol, base) in US_ROW {
            assert_eq!(
                shown(&format!("ctrl-{symbol}")),
                format!("Ctrl+Shift+{base}")
            );
            assert_eq!(
                shown(&format!("ctrl-alt-shift-{base}")),
                format!("Ctrl+Alt+Shift+{base}")
            );
        }
        assert_eq!(shown("ctrl-@"), "Ctrl+Shift+2");
    }

    #[test]
    fn letters_and_plain_keys_are_unchanged() {
        assert_eq!(shown("ctrl-shift-n"), "Ctrl+Shift+N");
        assert_eq!(shown("ctrl-n"), "Ctrl+N");
        assert_eq!(shown("alt-up"), "Alt+Up");
        assert_eq!(shown("ctrl--"), "Ctrl+-");
        assert_eq!(shown("ctrl-2"), "Ctrl+2");
        assert_eq!(shown("f5"), "F5");
    }
}
