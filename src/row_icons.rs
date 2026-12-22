//! The icons before the command centre's rows.

use rune::Icon;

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
