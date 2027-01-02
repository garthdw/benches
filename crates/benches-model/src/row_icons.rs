//! The icons before the command centre's rows.

use rune::Icon;

use crate::keymap::Command;
use benches_plugin::RowIcon;

/// A row's icon, drawn in lines of the text's colour, as the sidebar's are.
macro_rules! row_icon {
    ($name:literal, $paths:literal) => {
        Icon {
            name: $name,
            view: 24.0,
            body: concat!(
                r#"<g fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round">"#,
                $paths,
                "</g>"
            ),
        }
    };
}

static COMMAND_ICON: Icon = row_icon!(
    "command",
    r#"<path d="M15 6v12a3 3 0 1 0 3-3H6a3 3 0 1 0 3 3V6a3 3 0 1 0-3 3h12a3 3 0 1 0-3-3"/>"#
);
static FOLDER_ICON: Icon = row_icon!(
    "folder",
    r#"<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>"#
);
static PROJECT_ICON: Icon = row_icon!(
    "project",
    r#"<path d="M12 3 3 8l9 5 9-5z"/><path d="m3 13 9 5 9-5"/>"#
);
static TAB_ICON: Icon = row_icon!(
    "tab",
    r#"<rect x="3" y="5" width="18" height="14" rx="2"/><path d="M3 9.5h8V5"/>"#
);
static TERMINAL_ICON: Icon = row_icon!(
    "terminal",
    r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="m7 9 3 3-3 3"/><path d="M12 15h5"/>"#
);
static DRAWER_ICON: Icon = row_icon!(
    "drawer",
    r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M3 14h18"/>"#
);
static BRANCH_ICON: Icon = row_icon!(
    "branch",
    r#"<circle cx="6" cy="18" r="2.5"/><circle cx="18" cy="6" r="2.5"/><path d="M6 3v12.5"/><path d="M18 8.5a9 9 0 0 1-9 9H8.5"/>"#
);
static PLUGIN_ICON: Icon = row_icon!(
    "plugin",
    r#"<path d="M12 3 4 7v10l8 4 8-4V7z"/><path d="m4 7 8 4 8-4"/><path d="M12 11v10"/>"#
);
static NEW_TAB_ICON: Icon = row_icon!(
    "new-tab",
    r#"<path d="M12 19H5a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2v5"/><path d="M3 9.5h8V5"/><path d="M18 15v6"/><path d="M15 18h6"/>"#
);
static CLOSE_TAB_ICON: Icon = row_icon!(
    "close-tab",
    r#"<path d="M12 19H5a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2v5"/><path d="M3 9.5h8V5"/><path d="m16 16 5 5"/><path d="m21 16-5 5"/>"#
);
static REOPEN_TAB_ICON: Icon = row_icon!(
    "reopen-tab",
    r#"<path d="M4 9h10.5a5 5 0 0 1 0 10H10"/><path d="M8 5 4 9l4 4"/>"#
);
static OPEN_PROJECT_ICON: Icon = row_icon!(
    "open-project",
    r#"<path d="M12 19H5a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v3"/><path d="M18 15v6"/><path d="M15 18h6"/>"#
);
static CHANGE_FOLDER_ICON: Icon = row_icon!(
    "change-folder",
    r#"<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/><path d="M8 13h8"/><path d="m13 10 3 3-3 3"/>"#
);
static TAB_TO_WINDOW_ICON: Icon = row_icon!(
    "tab-to-window",
    r#"<path d="M12 5H5a2 2 0 0 0-2 2v10a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-5"/><path d="M3 9.5h6V5"/><path d="M16 3h5v5"/><path d="m21 3-8 8"/>"#
);
static TO_NEW_WINDOW_ICON: Icon = row_icon!(
    "to-new-window",
    r#"<path d="M12 5H5a2 2 0 0 0-2 2v10a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-5"/><path d="M16 3h5v5"/><path d="m21 3-9 9"/>"#
);
static TO_MAIN_WINDOW_ICON: Icon = row_icon!(
    "to-main-window",
    r#"<path d="M12 5H5a2 2 0 0 0-2 2v10a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-5"/><path d="M12 7v5h5"/><path d="m21 3-9 9"/>"#
);
static MERGE_ICON: Icon = row_icon!(
    "merge",
    r#"<path d="m8 7 4-4 4 4"/><path d="M12 3v9.5L5 20"/><path d="m19 20-4.5-4.5"/>"#
);
static FIND_ICON: Icon = row_icon!(
    "find",
    r#"<circle cx="10.5" cy="10.5" r="6.5"/><path d="m20 20-4.9-4.9"/>"#
);
static ZOOM_IN_ICON: Icon = row_icon!(
    "zoom-in",
    r#"<circle cx="10.5" cy="10.5" r="6.5"/><path d="m20 20-4.9-4.9"/><path d="M10.5 8v5"/><path d="M8 10.5h5"/>"#
);
static ZOOM_OUT_ICON: Icon = row_icon!(
    "zoom-out",
    r#"<circle cx="10.5" cy="10.5" r="6.5"/><path d="m20 20-4.9-4.9"/><path d="M8 10.5h5"/>"#
);
static ZOOM_RESET_ICON: Icon = row_icon!(
    "zoom-reset",
    r#"<circle cx="10.5" cy="10.5" r="6.5"/><path d="m20 20-4.9-4.9"/><path d="M8 9h5"/><path d="M8 12h5"/>"#
);
static TOGGLE_SIDEBAR_ICON: Icon = row_icon!(
    "toggle-sidebar",
    r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M9.5 4v16"/>"#
);
static FOCUS_PANEL_ICON: Icon = row_icon!(
    "focus-panel",
    r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M14.5 4v16"/><path d="m7.5 9 3 3-3 3"/>"#
);
static SECURE_INPUT_ICON: Icon = row_icon!(
    "secure-input",
    r#"<rect x="5" y="11" width="14" height="9.5" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/>"#
);
static PREVIOUS_TAB_ICON: Icon = row_icon!(
    "previous-tab",
    r#"<path d="M19 12H5"/><path d="m11 6-6 6 6 6"/>"#
);
static NEXT_TAB_ICON: Icon = row_icon!(
    "next-tab",
    r#"<path d="M5 12h14"/><path d="m13 6 6 6-6 6"/>"#
);
static PREVIOUS_PROMPT_ICON: Icon = row_icon!(
    "previous-prompt",
    r#"<path d="m4 8 4 4-4 4"/><path d="M16 18V6"/><path d="m12 10 4-4 4 4"/>"#
);
static NEXT_PROMPT_ICON: Icon = row_icon!(
    "next-prompt",
    r#"<path d="m4 8 4 4-4 4"/><path d="M16 6v12"/><path d="m12 14 4 4 4-4"/>"#
);
static SCROLL_PAGE_UP_ICON: Icon = row_icon!(
    "scroll-page-up",
    r#"<path d="m6 12 6-6 6 6"/><path d="m6 18 6-6 6 6"/>"#
);
static SCROLL_PAGE_DOWN_ICON: Icon = row_icon!(
    "scroll-page-down",
    r#"<path d="m6 6 6 6 6-6"/><path d="m6 12 6 6 6-6"/>"#
);
static SCROLL_TO_TOP_ICON: Icon = row_icon!(
    "scroll-to-top",
    r#"<path d="M5 4h14"/><path d="M12 20V8.5"/><path d="m6 14 6-6 6 6"/>"#
);
static SCROLL_TO_BOTTOM_ICON: Icon = row_icon!(
    "scroll-to-bottom",
    r#"<path d="M5 20h14"/><path d="M12 4v11.5"/><path d="m6 10 6 6 6-6"/>"#
);
static CLEAR_ICON: Icon = row_icon!(
    "clear",
    r#"<path d="m9 20-5-5a2 2 0 0 1 0-2.8L12.2 4a2 2 0 0 1 2.8 0l5 5a2 2 0 0 1 0 2.8L11.8 20z"/><path d="M20 20H9"/><path d="m8 8.2 7.8 7.8"/>"#
);
static SELECT_ALL_ICON: Icon = row_icon!(
    "select-all",
    r#"<path d="M4 8V6a2 2 0 0 1 2-2h2"/><path d="M16 4h2a2 2 0 0 1 2 2v2"/><path d="M20 16v2a2 2 0 0 1-2 2h-2"/><path d="M8 20H6a2 2 0 0 1-2-2v-2"/><rect x="8.5" y="8.5" width="7" height="7" rx="1"/>"#
);
static SELECT_OUTPUT_ICON: Icon = row_icon!(
    "select-output",
    r#"<path d="M4 8V6a2 2 0 0 1 2-2h2"/><path d="M16 4h2a2 2 0 0 1 2 2v2"/><path d="M20 16v2a2 2 0 0 1-2 2h-2"/><path d="M8 20H6a2 2 0 0 1-2-2v-2"/><path d="M8 10h8"/><path d="M8 14h5"/>"#
);
static SETTINGS_ICON: Icon = row_icon!(
    "settings",
    r#"<path d="M4 7h9M17 7h3M4 17h3M11 17h9"/><circle cx="15" cy="7" r="2"/><circle cx="9" cy="17" r="2"/>"#
);
static RELOAD_ICON: Icon = row_icon!(
    "reload",
    r#"<path d="M20 12a8 8 0 1 1-2.3-5.7L20 8.6"/><path d="M20 4v4.6h-4.6"/>"#
);

pub(crate) fn icon_of(row_icon: RowIcon) -> &'static Icon {
    match row_icon {
        RowIcon::Command => &COMMAND_ICON,
        RowIcon::Folder => &FOLDER_ICON,
        RowIcon::Project => &PROJECT_ICON,
        RowIcon::Tab => &TAB_ICON,
        RowIcon::Terminal => &TERMINAL_ICON,
        RowIcon::Drawer => &DRAWER_ICON,
        RowIcon::Branch => &BRANCH_ICON,
        RowIcon::Plugin => &PLUGIN_ICON,
    }
}

pub(crate) fn command_icon(command: Command) -> &'static Icon {
    match command {
        Command::NewShell => &NEW_TAB_ICON,
        Command::ToggleGit => &BRANCH_ICON,
        Command::OpenProject => &OPEN_PROJECT_ICON,
        Command::ChangeFolder => &CHANGE_FOLDER_ICON,
        Command::MoveTabToNewWindow => &TAB_TO_WINDOW_ICON,
        Command::MoveToNewWindow => &TO_NEW_WINDOW_ICON,
        Command::MoveToMainWindow => &TO_MAIN_WINDOW_ICON,
        Command::MergeIntoMain => &MERGE_ICON,
        Command::Palette => &COMMAND_ICON,
        Command::Find => &FIND_ICON,
        Command::ToggleSidebar => &TOGGLE_SIDEBAR_ICON,
        Command::ToggleDrawer => &DRAWER_ICON,
        Command::FocusPanel => &FOCUS_PANEL_ICON,
        Command::ToggleSecureInput => &SECURE_INPUT_ICON,
        Command::CloseTab => &CLOSE_TAB_ICON,
        Command::ReopenTab => &REOPEN_TAB_ICON,
        Command::ZoomIn => &ZOOM_IN_ICON,
        Command::ZoomOut => &ZOOM_OUT_ICON,
        Command::ZoomReset => &ZOOM_RESET_ICON,
        Command::PrevTab => &PREVIOUS_TAB_ICON,
        Command::NextTab => &NEXT_TAB_ICON,
        Command::PrevPrompt => &PREVIOUS_PROMPT_ICON,
        Command::NextPrompt => &NEXT_PROMPT_ICON,
        Command::ScrollPageUp => &SCROLL_PAGE_UP_ICON,
        Command::ScrollPageDown => &SCROLL_PAGE_DOWN_ICON,
        Command::ScrollToTop => &SCROLL_TO_TOP_ICON,
        Command::ScrollToBottom => &SCROLL_TO_BOTTOM_ICON,
        Command::Clear => &CLEAR_ICON,
        Command::SelectAll => &SELECT_ALL_ICON,
        Command::SelectLastOutput => &SELECT_OUTPUT_ICON,
        Command::Settings => &SETTINGS_ICON,
        Command::ReloadConfig => &RELOAD_ICON,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::COMMANDS;
    use std::collections::HashSet;

    #[test]
    fn every_command_has_its_own_icon() {
        let icons = COMMANDS.iter().map(|spec| command_icon(spec.command));
        let names: HashSet<_> = icons.clone().map(|icon| icon.name).collect();
        let bodies: HashSet<_> = icons.map(|icon| icon.body).collect();
        assert_eq!(names.len(), COMMANDS.len());
        assert_eq!(bodies.len(), COMMANDS.len());
    }
}
