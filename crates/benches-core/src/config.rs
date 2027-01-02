use std::collections::BTreeMap;
use std::fs::Permissions;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use libghostty_vt::color::Rgb;
use libghostty_vt::terminal::CursorStyle;
use schemars::JsonSchema;
use serde::de::value::{Error as ValueError, StrDeserializer};
use serde::de::{DeserializeOwned, IntoDeserializer};
use serde::{Deserialize, Serialize};

use crate::LogErr;
use crate::grid::{DEFAULT_BG, DEFAULT_FG, DEFAULT_SCROLLBACK_LINES};
use crate::process::quote;
use benches_font::DEFAULT_FONT_FAMILY;
use benches_font::constraint::Modifier;
use benches_platform::FALLBACK_SHELL;
use benches_platform::dirs::{self, Env};

const DEFAULT_FONT_SIZE: f64 = 18.0;
/// Ghostty's default for `undo-timeout`.
const DEFAULT_UNDO_TIMEOUT: Duration = Duration::from_secs(5);
/// Ghostty's default for `notify-on-command-finish-after`.
const DEFAULT_COMMAND_FINISH_AFTER: Duration = Duration::from_secs(5);
/// Ghostty's default `selection-word-chars`.
const DEFAULT_SELECTION_WORD_CHARS: &str = " \t'\"│`|:;,()[]{}<>$";
/// Ghostty's: a program that dies mid-task never removes its progress.
const PROGRESS_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub shell: PathBuf,
    pub font: FontConfig,
    pub themes: Themes,
    /// `background-opacity`, from 0 to 1: how much the terminal's default background and the
    /// window's chrome hide what is behind the window.
    pub background_opacity: f32,
    /// `background-blur`: blur what shows through a translucent background.
    pub background_blur: bool,
    /// `overlay-opacity`, from 0 to 1: how much the git overlay hides the terminal behind it.
    pub overlay_opacity: f32,
    /// `shortcut-popup`: list the shortcuts of the modifiers held.
    pub shortcut_popup: bool,
    /// The tabs a new project opens with.
    pub tabs: Vec<TabSpec>,
    /// `jump-command`: a command such as `j` or `zoxide query` that the command centre runs
    /// through `shell` with the query to find a folder to open as a project.
    pub jump_command: Option<String>,
    /// `git-command`: the command the git overlay runs; unset is `lazygit`, blank disables it.
    pub git_command: Option<String>,
    /// `editor-command`: what opens a clicked file, with `{path}` and `{line}` filled in; unset
    /// shows the file in the file manager instead.
    pub editor_command: Option<String>,
    /// `editor-in-tab`: run `editor_command` in a tab, as a terminal editor needs.
    pub editor_in_tab: bool,
    /// `term-program`: what programs see as `TERM_PROGRAM`.
    pub term_program: String,
    /// `working-directory`: the folder new projects start in, already checked to exist.
    pub working_directory: PathBuf,
    /// `auto-secure-input`: turn secure keyboard entry on while a program reads a password.
    pub auto_secure_input: bool,
    /// `notify-on-command-finish` and `-after`: how long a command must run before finishing out
    /// of sight marks its tab for attention; `None` never does.
    pub command_finish_after: Option<Duration>,
    pub clipboard_read: ClipboardAccess,
    pub clipboard_write: ClipboardAccess,
    /// `selection-word-chars`: where a double-click's word ends, with U+0000 always first.
    pub selection_word_chars: Vec<char>,
    /// `cursor-style`: the cursor until a program asks for another.
    pub cursor_style: CursorShape,
    /// `cursor-style-blink`: whether that cursor blinks.
    pub cursor_blink: bool,
    pub option_as_alt: OptionAsAlt,
    /// `undo-timeout`: how long a closed tab's process runs on, so that it can be reopened.
    pub undo_timeout: Duration,
    /// `window-close-tab-focus`: the side of a closed tab that the next one shown is on.
    pub close_tab_focus: Side,
    /// `cursor-click-to-move`: move the shell's cursor to a click at its prompt.
    pub click_to_move: bool,
    /// `mouse-hide-while-typing`: hide the pointer over a terminal from a key until it moves.
    pub hide_pointer_while_typing: bool,
    /// `scrollback-limit-lines`: how many lines above the screen a terminal keeps.
    pub scrollback_lines: usize,
    /// The names of command palette plugins to leave out: those `plugins.disabled` lists or whose
    /// own table turns them off.
    pub disabled_plugins: Vec<String>,
    /// What each plugin's table gives its settings, by the plugin's name. The plugin's manifest
    /// says which it has.
    pub plugin_settings: BTreeMap<String, BTreeMap<String, serde_json::Value>>,
    /// `[keys]`: the chord for a command, by the command's id; a blank one takes its shortcut
    /// away. The app checks these, as it knows the commands and the chords.
    pub keys: BTreeMap<String, String>,
    /// How long a progress report lasts without an update; not read from `config.toml`.
    pub progress_timeout: Duration,
}

/// Ghostty's `clipboard-read` and `clipboard-write` values.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ClipboardAccess {
    Allow,
    Deny,
    Ask,
}

/// Ghostty's `cursor-style` values.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CursorShape {
    Block,
    Bar,
    Underline,
    BlockHollow,
}

impl From<CursorShape> for CursorStyle {
    fn from(shape: CursorShape) -> Self {
        match shape {
            CursorShape::Block => Self::Block,
            CursorShape::Bar => Self::Bar,
            CursorShape::Underline => Self::Underline,
            CursorShape::BlockHollow => Self::BlockHollow,
        }
    }
}

/// Ghostty's `macos-option-as-alt` values: which Option keys act as Alt, rather than type the
/// characters that macOS gives them.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(untagged)]
pub enum OptionAsAlt {
    Both(bool),
    One(Side),
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FontConfig {
    pub family: String,
    pub size: f64,
    /// The first choice for private-use icons, before the main font and `fallback_families`.
    pub symbols_family: Option<String>,
    /// Ghostty's `font-family` lines after the first.
    pub fallback_families: Vec<String>,
    /// Ghostty's `font-feature` syntax: `calt`, `-liga`, `ss01=2`.
    pub features: Vec<String>,
    /// Ghostty's `font-shaping-break = cursor`: the cursor splits a ligature.
    pub shaping_breaks_at_cursor: bool,
    /// Ghostty's `adjust-icon-height`: the icons' maximum height, by a percentage or in pixels.
    pub adjust_icon_height: Option<Modifier>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq)]
pub struct TabSpec {
    /// The tab's label.
    pub title: String,
    /// The command to run through the launch shell; omit to open the shell itself.
    pub command: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor: Option<Rgb>,
    pub selection_background: Option<Rgb>,
    pub selection_foreground: Option<Rgb>,
    /// Overrides of the built-in 256-colour palette.
    pub palette: Vec<(u8, Rgb)>,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            foreground: DEFAULT_FG,
            background: DEFAULT_BG,
            cursor: None,
            selection_background: None,
            selection_foreground: None,
            palette: Vec::new(),
        }
    }
}

/// The themes for a light and a dark system appearance; a single theme is both.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Themes {
    pub light: Theme,
    pub dark: Theme,
}

impl Themes {
    pub fn pick(&self, dark: bool) -> &Theme {
        if dark { &self.dark } else { &self.light }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            shell: default_shell(
                std::env::var_os("SHELL"),
                nix::unistd::User::from_uid(nix::unistd::getuid())
                    .ok()
                    .flatten()
                    .map(|user| user.shell),
                is_executable_file,
            ),
            font: FontConfig {
                family: DEFAULT_FONT_FAMILY.to_owned(),
                size: DEFAULT_FONT_SIZE,
                symbols_family: None,
                fallback_families: Vec::new(),
                features: Vec::new(),
                shaping_breaks_at_cursor: true,
                adjust_icon_height: None,
            },
            themes: Themes::default(),
            background_opacity: 1.0,
            background_blur: false,
            overlay_opacity: 0.7,
            shortcut_popup: true,
            tabs: default_tabs(claude_installed(
                std::env::var_os("PATH"),
                &home_dir(),
                is_executable_file,
            )),
            jump_command: None,
            git_command: None,
            editor_command: None,
            editor_in_tab: true,
            term_program: "ghostty".to_owned(),
            working_directory: home_dir(),
            auto_secure_input: true,
            command_finish_after: None,
            clipboard_read: ClipboardAccess::Ask,
            clipboard_write: ClipboardAccess::Allow,
            selection_word_chars: word_chars(DEFAULT_SELECTION_WORD_CHARS),
            cursor_style: CursorShape::Block,
            cursor_blink: false,
            undo_timeout: DEFAULT_UNDO_TIMEOUT,
            close_tab_focus: Side::Right,
            click_to_move: true,
            option_as_alt: OptionAsAlt::Both(true),
            hide_pointer_while_typing: false,
            scrollback_lines: DEFAULT_SCROLLBACK_LINES,
            disabled_plugins: Vec::new(),
            plugin_settings: BTreeMap::new(),
            keys: BTreeMap::new(),
            progress_timeout: PROGRESS_TIMEOUT,
        }
    }
}

/// How Ghostty's lines for a key come together.
enum Merge {
    Last,
    /// The later ones are fallbacks.
    First,
    All,
}

/// The settings that fall back to Ghostty's config, each with its key there.
const GHOSTTY_KEYS: &[(&str, &str, Merge)] = &[
    ("theme", "theme", Merge::Last),
    ("background-opacity", "background-opacity", Merge::Last),
    ("background-blur", "background-blur", Merge::Last),
    ("working-directory", "working-directory", Merge::Last),
    ("auto-secure-input", "macos-auto-secure-input", Merge::Last),
    (
        "notify-on-command-finish",
        "notify-on-command-finish",
        Merge::Last,
    ),
    (
        "notify-on-command-finish-after",
        "notify-on-command-finish-after",
        Merge::Last,
    ),
    ("undo-timeout", "undo-timeout", Merge::Last),
    (
        "window-close-tab-focus",
        "window-close-tab-focus",
        Merge::Last,
    ),
    ("clipboard-read", "clipboard-read", Merge::Last),
    ("clipboard-write", "clipboard-write", Merge::Last),
    ("selection-word-chars", "selection-word-chars", Merge::Last),
    ("cursor-style", "cursor-style", Merge::Last),
    ("cursor-style-blink", "cursor-style-blink", Merge::Last),
    ("cursor-click-to-move", "cursor-click-to-move", Merge::Last),
    ("option-as-alt", "macos-option-as-alt", Merge::Last),
    (
        "mouse-hide-while-typing",
        "mouse-hide-while-typing",
        Merge::Last,
    ),
    (
        "scrollback-limit-lines",
        "scrollback-limit-lines",
        Merge::Last,
    ),
    ("font.family", "font-family", Merge::First),
    ("font.size", "font-size", Merge::Last),
    ("font.features", "font-feature", Merge::All),
    ("font.shaping-break", "font-shaping-break", Merge::Last),
    ("font.adjust-icon-height", "adjust-icon-height", Merge::Last),
];

/// Ghostty's lines for the setting `key`, in order.
fn ghostty_lines<'a>(ghostty: &'a str, key: &str) -> Vec<&'a str> {
    (GHOSTTY_KEYS.iter())
        .find(|(name, ..)| *name == key)
        .map_or_else(Vec::new, |(_, ghostty_key, _)| {
            ghostty_values(ghostty, ghostty_key)
        })
}

/// What Ghostty's config gives the setting `key`, with a list joined by commas.
fn ghostty_text(ghostty: &str, key: &str) -> Option<String> {
    let (.., merge) = GHOSTTY_KEYS.iter().find(|(name, ..)| *name == key)?;
    let lines = ghostty_lines(ghostty, key);
    match merge {
        Merge::Last => lines.last().map(|line| (*line).to_owned()),
        Merge::First => lines.first().map(|line| (*line).to_owned()),
        Merge::All => (!lines.is_empty()).then(|| lines.join(", ")),
    }
}

/// Names the setting `key` of the table at `path`, such as `font.size`.
fn dotted(path: &[impl AsRef<str>], key: &str) -> String {
    let path = path.iter().map(AsRef::as_ref);
    path.chain([key]).collect::<Vec<_>>().join(".")
}

/// The settings the user's files give, as written and before any check, for the settings window.
#[derive(Debug, Default)]
pub struct Written {
    file: toml::Table,
    ghostty: String,
}

/// Which file gives a setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Config,
    Ghostty,
}

impl Written {
    pub fn read(paths: &Paths) -> Result<Self> {
        let file = read_optional(&paths.config())?.unwrap_or_default();
        Ok(Self {
            file: file.parse().context("parse config.toml")?,
            ghostty: read_optional(&paths.ghostty_dir.join("config"))?.unwrap_or_default(),
        })
    }

    /// `key` in the table at `path`, empty for the top level, else what Ghostty's config has for
    /// it. Lists are joined with commas.
    pub fn get(&self, path: &[&str], key: &str) -> Option<(String, Origin)> {
        let table = path
            .iter()
            .try_fold(&self.file, |table, part| table.get(*part)?.as_table());
        if let Some(value) = table.and_then(|table| table.get(key)) {
            return Some((plain(value), Origin::Config));
        }
        ghostty_text(&self.ghostty, &dotted(path, key)).map(|text| (text, Origin::Ghostty))
    }

    /// The changes that turn plugin `name` on or off in its own table, which take it out of
    /// `plugins.disabled`.
    pub fn plugin_changes(&self, name: &str, on: bool) -> Vec<Change> {
        let off = (!on).then(|| false.into());
        let mut changes = vec![Change::new(&["plugins", name], "enabled", off)];
        let plugins = self.file.get("plugins").and_then(toml::Value::as_table);
        let listed = plugins.and_then(|plugins| plugins.get("disabled")?.as_array());
        if let Some(listed) = listed {
            let mut others = listed.clone();
            others.retain(|other| other.as_str() != Some(name));
            if others.len() < listed.len() {
                let others = (!others.is_empty()).then(|| others.into());
                changes.push(Change::new(&["plugins"], "disabled", others));
            }
        }
        changes
    }
}

/// `value` as a person types it, without TOML's quotes.
pub fn plain(value: &toml::Value) -> String {
    match value {
        toml::Value::String(text) => text.clone(),
        toml::Value::Array(values) => values.iter().map(plain).collect::<Vec<_>>().join(", "),
        value => value.to_string(),
    }
}

/// The `config.toml` format. Every key is optional.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct File {
    /// The shell new tabs run, as an absolute path.
    shell: Option<PathBuf>,
    /// A Ghostty theme name or absolute path; `light:X,dark:Y` follows the system's appearance.
    /// Falls back to Ghostty's theme.
    theme: Option<String>,
    /// How opaque the window's background is, from 0 to 1, as Ghostty's `background-opacity`;
    /// backgrounds that programs set stay opaque. Falls back to Ghostty's setting, then 1.
    #[serde(rename = "background-opacity")]
    background_opacity: Option<f32>,
    /// Whether to blur what shows through a translucent background, on macOS and on Wayland
    /// compositors that offer blur. Falls back to Ghostty's `background-blur`, then false.
    #[serde(rename = "background-blur")]
    background_blur: Option<bool>,
    /// How opaque the git overlay's background is, from 0 to 1; what shows through is blurred.
    /// Defaults to 0.7.
    #[serde(rename = "overlay-opacity")]
    overlay_opacity: Option<f32>,
    /// Whether holding a shortcut's modifiers, such as ⌘, lists the shortcuts that use them in
    /// a corner of the window (the default).
    #[serde(rename = "shortcut-popup")]
    shortcut_popup: Option<bool>,
    /// The terminal font. Each key falls back to Ghostty's config.
    #[serde(default)]
    font: FontFile,
    /// The tabs a new project opens with.
    tabs: Option<Vec<TabSpec>>,
    /// A command such as `j` or `zoxide query` that the command centre runs through `shell`
    /// with the query to find a folder to open as a project.
    #[serde(rename = "jump-command")]
    jump_command: Option<String>,
    /// The command the git overlay runs in the project's folder through `shell`. Unset runs
    /// `lazygit`; an empty value hides the overlay's command, chord and menu item.
    #[serde(rename = "git-command")]
    git_command: Option<String>,
    /// The command that opens a text file clicked in the terminal, run through `shell`. `{path}`
    /// becomes the file's path, already quoted, and `{line}` the line number, or 1; a command
    /// without `{path}` gets it at the end. Unset shows the file in the file manager.
    /// Images and PDFs open in their default app, and other binary files are only shown.
    #[serde(rename = "editor-command")]
    editor_command: Option<String>,
    /// Whether `editor-command` runs in a tab (the default), as terminal editors need. Turn it
    /// off for an editor with its own window.
    #[serde(rename = "editor-in-tab")]
    editor_in_tab: Option<bool>,
    /// The terminal that new tabs' programs take Benches for, as `TERM_PROGRAM`. The default,
    /// `ghostty`, turns on features such as short hyperlinks in programs that only know some
    /// terminals by name.
    #[serde(rename = "term-program")]
    term_program: Option<String>,
    /// The folder new projects start in: an absolute path, `~/...`, `home`, or `inherit` (the
    /// folder Benches was launched from, which is home unless that was a terminal). Falls back to
    /// Ghostty's `working-directory`, then home.
    #[serde(rename = "working-directory")]
    working_directory: Option<String>,
    /// Whether to turn on secure keyboard entry, which only macOS has, while a program reads a
    /// password. Falls back to Ghostty's `macos-auto-secure-input`, then on.
    #[serde(rename = "auto-secure-input")]
    auto_secure_input: Option<bool>,
    /// Whether a command finishing out of sight marks its tab: `never`, or `unfocused` or
    /// `always`, which mean the same here as a tab in view needs no mark. Falls back to Ghostty's
    /// `notify-on-command-finish`, then `never`.
    #[serde(rename = "notify-on-command-finish")]
    notify_on_command_finish: Option<String>,
    /// How long a command must run to mark its tab, such as `5s` or `1m30s`. Falls back to
    /// Ghostty's `notify-on-command-finish-after`, then `5s`.
    #[serde(rename = "notify-on-command-finish-after")]
    notify_on_command_finish_after: Option<String>,
    /// How long a closed tab can be reopened, such as `5s` or `1m30s`, while its process runs on.
    /// `0s` ends it at once. Falls back to Ghostty's setting, then `5s`.
    #[serde(rename = "undo-timeout")]
    undo_timeout: Option<String>,
    /// Which tab shows after the selected one closes: the one on its `"left"` or `"right"`, or
    /// the other if there is none. Falls back to Ghostty's setting, then `"right"`.
    #[serde(rename = "window-close-tab-focus")]
    window_close_tab_focus: Option<Side>,
    /// Whether programs may read the clipboard through OSC 52: `allow`, `deny` or `ask`
    /// (the default). Falls back to Ghostty's setting.
    #[serde(rename = "clipboard-read")]
    clipboard_read: Option<ClipboardAccess>,
    /// Whether programs may set the clipboard through OSC 52: `allow` (the default), `deny` or
    /// `ask`. Falls back to Ghostty's setting.
    #[serde(rename = "clipboard-write")]
    clipboard_write: Option<ClipboardAccess>,
    /// The characters a double-click's word stops at, as Ghostty's `selection-word-chars`.
    /// Falls back to Ghostty's setting, then its default.
    #[serde(rename = "selection-word-chars")]
    selection_word_chars: Option<String>,
    /// The cursor's shape until a program asks for another: `block`, `bar`, `underline` or
    /// `block_hollow`. Falls back to Ghostty's setting, then `block`.
    #[serde(rename = "cursor-style")]
    cursor_style: Option<CursorShape>,
    /// Whether the cursor blinks until a program says otherwise. Falls back to Ghostty's setting,
    /// then false.
    #[serde(rename = "cursor-style-blink")]
    cursor_style_blink: Option<bool>,
    /// Whether a click at a shell's prompt moves its cursor there. Falls back to Ghostty's
    /// setting, then true.
    #[serde(rename = "cursor-click-to-move")]
    cursor_click_to_move: Option<bool>,
    /// Which Option keys act as Alt on macOS, rather than type characters such as `å`: `true` for
    /// both, `false` for neither, `"left"` or `"right"`. Falls back to Ghostty's
    /// `macos-option-as-alt`, then true.
    #[serde(rename = "option-as-alt")]
    option_as_alt: Option<OptionAsAlt>,
    /// Whether typing hides the pointer over a terminal until it moves. Falls back to Ghostty's
    /// setting, then false.
    #[serde(rename = "mouse-hide-while-typing")]
    mouse_hide_while_typing: Option<bool>,
    /// About how many lines above the screen each terminal keeps. Falls back to Ghostty's
    /// setting, then 10000.
    #[serde(rename = "scrollback-limit-lines")]
    scrollback_limit_lines: Option<usize>,
    /// Command palette plugins.
    #[serde(default)]
    plugins: PluginsFile,
    /// Shortcuts for Benches' commands, such as `toggle_drawer = "mod+shift+d"`, where `mod` is ⌘
    /// on macOS and Ctrl on Linux. An empty value takes a command's shortcut away.
    #[serde(default)]
    keys: BTreeMap<String, String>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
struct PluginsFile {
    /// The names of plugins to leave out, such as `worktrunk`.
    #[serde(default)]
    disabled: Vec<String>,
    /// Each plugin's own table, such as `[plugins.worktrunk]`.
    #[serde(flatten)]
    tables: BTreeMap<String, PluginTable>,
}

impl PluginsFile {
    /// The plugins to leave out, where a plugin's own table goes before the list.
    fn left_out(&self) -> Vec<String> {
        let mut disabled = self.disabled.clone();
        for (name, table) in &self.tables {
            if let Some(enabled) = table.enabled {
                disabled.retain(|other| other != name);
                if !enabled {
                    disabled.push(name.clone());
                }
            }
        }
        disabled
    }
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
struct PluginTable {
    /// Whether to load the plugin. Goes before `plugins.disabled`.
    enabled: Option<bool>,
    /// The settings that the plugin's manifest declares.
    #[serde(flatten)]
    settings: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FontFile {
    /// The font family. Falls back to Ghostty's first `font-family`.
    family: Option<String>,
    /// The font size in points. Falls back to Ghostty's `font-size`.
    size: Option<f64>,
    /// The first choice for private-use icons. An icon it lacks comes from the main font, then
    /// Ghostty's other `font-family` lines, then the bundled Symbols Nerd Font.
    #[serde(rename = "symbols-family")]
    symbols_family: Option<String>,
    /// OpenType features in Ghostty's `font-feature` syntax, such as `-calt` or `ss01`; replaces
    /// Ghostty's list, and `[]` turns them all off.
    features: Option<Vec<String>>,
    /// Where to split ligatures, in Ghostty's `font-shaping-break` syntax: `cursor` (the default)
    /// or `no-cursor`. Replaces Ghostty's setting.
    #[serde(rename = "shaping-break")]
    shaping_break: Option<Vec<String>>,
    /// The maximum height of icons, in Ghostty's `adjust-icon-height` syntax: a percentage such as
    /// `-10%` or a pixel change such as `-2`. Falls back to Ghostty's setting.
    #[serde(rename = "adjust-icon-height")]
    adjust_icon_height: Option<String>,
}

/// Where to look for the files the config names.
#[derive(Clone)]
pub struct Paths {
    /// Holds `config.toml` and a `themes` folder.
    pub dir: PathBuf,
    pub ghostty_dir: PathBuf,
    /// Holds `state.json`.
    pub state_dir: PathBuf,
    /// Ghostty's own themes, searched after the user's.
    pub ghostty_themes: Vec<PathBuf>,
    /// The source tree's plugins, for a debug build, which isn't bundled with any. `cargo build`
    /// leaves their executables beside its own.
    pub source_plugins: Option<PathBuf>,
}

impl Paths {
    /// The folders this OS and the environment name.
    pub fn from_env() -> Option<Self> {
        let env: Env = &|name| std::env::var_os(name);
        let config = dirs::config_home(env)?;
        Some(Self {
            dir: config.join("benches"),
            ghostty_dir: config.join("ghostty"),
            state_dir: dirs::state_dir(env)?,
            ghostty_themes: dirs::ghostty_theme_dirs(env),
            source_plugins: cfg!(debug_assertions)
                .then(|| Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2))
                .flatten()
                .map(|root| root.join("plugins")),
        })
    }

    /// Every folder under `root`, for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn under(root: &Path) -> Self {
        Self {
            dir: root.join("benches"),
            ghostty_dir: root.join("ghostty"),
            state_dir: root.join("benches"),
            ghostty_themes: Vec::new(),
            source_plugins: None,
        }
    }

    pub fn state(&self) -> PathBuf {
        self.state_dir.join("state.json")
    }

    pub fn config(&self) -> PathBuf {
        self.dir.join("config.toml")
    }

    /// Holds the user's palette plugins, one per folder.
    pub fn plugins(&self) -> PathBuf {
        self.dir.join("plugins")
    }

    fn schema(&self) -> PathBuf {
        self.dir.join("config.schema.json")
    }
}

const SCHEMA_DIRECTIVE: &str = "#:schema ./config.schema.json";

pub fn schema() -> String {
    format!("{:#}\n", schemars::schema_for!(File).as_value())
}

fn write_schema(paths: &Paths) -> Result<()> {
    std::fs::create_dir_all(&paths.dir)
        .with_context(|| format!("create {}", paths.dir.display()))?;
    std::fs::write(paths.schema(), schema())
        .with_context(|| format!("write {}", paths.schema().display()))
}

pub fn init(paths: &Paths) -> Result<()> {
    if paths.config().exists() {
        bail!(
            "{} already exists; run `benches config migrate` to update it",
            paths.config().display()
        );
    }
    write_schema(paths)?;
    std::fs::write(paths.config(), default_config_text())
        .with_context(|| format!("write {}", paths.config().display()))
}

/// Edits the first line as text, which keeps every comment and the key order as written.
pub fn migrate(paths: &Paths) -> Result<()> {
    let text = read_optional(&paths.config())?
        .with_context(|| format!("no {}; run `benches config init`", paths.config().display()))?;
    text.parse::<toml_edit::DocumentMut>()
        .context("parse config.toml")?;
    write_schema(paths)?;
    let body = match text.split_once('\n') {
        Some((first, rest)) if first.starts_with("#:schema") => rest,
        _ => &text,
    };
    std::fs::write(paths.config(), format!("{SCHEMA_DIRECTIVE}\n{body}"))
        .with_context(|| format!("write {}", paths.config().display()))
}

fn default_config_text() -> String {
    use toml_edit::Value;
    let defaults = Config::default();
    let shell = Value::from(defaults.shell.to_string_lossy().as_ref());
    let family = Value::from(defaults.font.family.as_str());
    let tabs: String = defaults
        .tabs
        .iter()
        .map(|tab| {
            let command = tab.command.as_deref().map_or_else(
                || "# command = \"...\"\n".to_owned(),
                |command| format!("command = {}\n", Value::from(command)),
            );
            format!(
                "\n[[tabs]]\ntitle = {}\n{command}",
                Value::from(tab.title.as_str())
            )
        })
        .collect();
    format!(
        "{SCHEMA_DIRECTIVE}\n\
         # The shell new tabs run.\n\
         # shell = {shell}\n\
         # A Ghostty theme name or absolute path; unset uses Ghostty's theme.\n\
         # theme = \"dusk\"\n\
         # How opaque the background is, from 0 to 1, and whether to blur what shows through;\n\
         # unset uses Ghostty's, then 1 and false.\n\
         # background-opacity = 0.85\n\
         # background-blur = true\n\
         # How opaque the git overlay is, from 0 to 1.\n\
         # overlay-opacity = 0.7\n\
         # List the shortcuts of the modifiers held, such as ⌘, in a corner of the window.\n\
         # shortcut-popup = false\n\
         # A command the command centre runs through `shell` with the query to find a folder.\n\
         # jump-command = \"zoxide query\"\n\
         # The command the git overlay runs in the project's folder; unset runs `lazygit`, and an\n\
         # empty value hides the overlay.\n\
         # git-command = \"gitui\"\n\
         # What opens a text file clicked in the terminal, and whether it runs in a tab, as\n\
         # terminal editors need; unset shows the file in the file manager. Images and PDFs open\n\
         # in their default app.\n\
         # editor-command = \"nvim +{{line}} {{path}}\"   # or \"zed {{path}}:{{line}}\"\n\
         # editor-in-tab = true\n\
         # What programs see as TERM_PROGRAM; many only turn on features for names they know.\n\
         # term-program = \"benches\"\n\
         # The folder new projects start in: a path, `~/...`, `home` or `inherit`; unset uses\n\
         # Ghostty's `working-directory`, then home.\n\
         # working-directory = \"~/dev\"\n\
         # Turn on secure keyboard entry (macOS) while a program reads a password; unset uses\n\
         # Ghostty's `macos-auto-secure-input`, then true.\n\
         # auto-secure-input = false\n\
         # Mark a tab when a command finishes out of sight (`unfocused`, or `never`) and how long\n\
         # it must have run, as in Ghostty; unset uses Ghostty's, then `never` and 5s.\n\
         # notify-on-command-finish = \"unfocused\"\n\
         # notify-on-command-finish-after = \"30s\"\n\
         # How long a closed tab can be reopened, its process running on; unset uses Ghostty's,\n\
         # then \"5s\".\n\
         # undo-timeout = \"1m\"\n\
         # Which tab closing the selected one shows, the one on its \"left\" or \"right\"; unset\n\
         # uses Ghostty's, then \"right\".\n\
         # window-close-tab-focus = \"left\"\n\
         # Whether programs may read or set the clipboard through OSC 52: \"allow\", \"deny\" or\n\
         # \"ask\". Unset uses Ghostty's, then \"ask\" for reads and \"allow\" for writes.\n\
         # clipboard-read = \"ask\"\n\
         # clipboard-write = \"allow\"\n\
         # The characters a double-click's word stops at; unset uses Ghostty's. Ghostty's\n\
         # default plus `/`:\n\
         # selection-word-chars = \" \\t'\\\"│`|:;,()[]{{}}<>$/\"\n\
         # The cursor's shape, \"block\", \"bar\", \"underline\" or \"block_hollow\", and whether it\n\
         # blinks, until a program asks for another; unset uses Ghostty's, then \"block\" and false.\n\
         # cursor-style = \"bar\"\n\
         # cursor-style-blink = true\n\
         # Move the shell's cursor to a click at its prompt; unset uses Ghostty's, then true.\n\
         # cursor-click-to-move = false\n\
         # Which Option keys act as Alt (macOS): true, false, \"left\" or \"right\"; the others type\n\
         # characters. Unset uses Ghostty's `macos-option-as-alt`, then true.\n\
         # option-as-alt = \"left\"\n\
         # Hide the pointer while typing in a terminal; unset uses Ghostty's, then false.\n\
         # mouse-hide-while-typing = true\n\
         # How many lines of scrollback to keep; unset uses Ghostty's, then {scrollback}.\n\
         # scrollback-limit-lines = 50000\n\
         \n\
         [font]\n\
         # family = {family}\n\
         # size = {size:?}\n\
         # The first choice for private-use icons, before the main font.\n\
         # symbols-family = \"Symbols Nerd Font Mono\"\n\
         # OpenType features in Ghostty's `font-feature` syntax; unset uses Ghostty's.\n\
         # features = [\"-calt\", \"ss01\"]\n\
         # Where to split ligatures, in Ghostty's `font-shaping-break` syntax: `cursor` (the\n\
         # default) shows the characters under the cursor; `no-cursor` keeps the ligature.\n\
         # shaping-break = [\"no-cursor\"]\n\
         # The maximum height of icons, as a percentage or in pixels, like Ghostty's\n\
         # `adjust-icon-height`; unset uses Ghostty's.\n\
         # adjust-icon-height = \"-10%\"\n\
         \n\
         [plugins]\n\
         # Each plugin has a table of its own, such as this one.\n\
         # [plugins.worktrunk]\n\
         # enabled = false\n\
         \n\
         [keys]\n\
         # Shortcuts for commands; `mod` is Cmd on macOS and Ctrl on Linux, and an empty value\n\
         # takes a shortcut away.\n\
         # toggle_drawer = \"mod+shift+d\"\n\
         {tabs}",
        size = defaults.font.size,
        scrollback = defaults.scrollback_lines,
    )
}

/// One setting to write to `config.toml`.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    /// The table the setting is in, empty for the top level.
    pub path: Vec<String>,
    pub key: String,
    /// Without one, the setting is taken away.
    pub value: Option<toml::Value>,
}

impl Change {
    pub fn new(path: &[&str], key: &str, value: Option<toml::Value>) -> Self {
        Self {
            path: path.iter().map(|part| (*part).to_owned()).collect(),
            key: key.to_owned(),
            value,
        }
    }
}

/// Writes `changes` to `config.toml`, keeping the rest of it as written, and answers the config
/// it then gives. Nothing is written if a changed value has a problem, the file wouldn't load or
/// `check` refuses it.
pub fn save(
    paths: &Paths,
    changes: &[Change],
    defaults: Config,
    check: impl Fn(&Config) -> Result<()>,
) -> Result<Config> {
    let written = read_optional(&paths.config())?;
    let new = written.is_none();
    let mut text = written.unwrap_or_else(|| format!("{SCHEMA_DIRECTIVE}\n"));
    for change in changes {
        let path: Vec<&str> = change.path.iter().map(String::as_str).collect();
        text = crate::config_edit::set(&text, &path, &change.key, change.value.as_ref())?;
    }
    let file = toml::from_str::<File>(&text).context("parse config.toml")?;
    let (config, problems) = Config::resolve(file, paths, defaults);
    let changed: Vec<String> = (changes.iter())
        .map(|change| dotted(&change.path, &change.key))
        .collect();
    let (refused, other): (Vec<_>, Vec<_>) =
        (problems.into_iter()).partition(|problem| changed.iter().any(|key| key == problem.key));
    if let Some(problem) = refused.into_iter().next() {
        return Err(problem.error);
    }
    log_problems(&other);
    check(&config)?;
    if new {
        write_schema(paths)?;
    }
    replace_file(&paths.config(), &text)?;
    Ok(config)
}

/// What is wrong with the value `config.toml` gives the setting `key`.
struct Problem {
    key: &'static str,
    error: anyhow::Error,
}

fn log_problems(problems: &[Problem]) {
    for Problem { key, error } in problems {
        eprintln!("benches: {key}: {error:#}");
    }
}

/// Reads each setting from `config.toml`, else from Ghostty's config.
struct Resolver<'a> {
    ghostty: &'a str,
    /// Those with `config.toml`'s values. Ghostty's are only logged.
    problems: Vec<Problem>,
}

impl Resolver<'_> {
    /// `written`, which `config.toml` gives, else Ghostty's as `parse` reads it.
    fn value<T>(
        &self,
        key: &str,
        written: Option<T>,
        parse: impl FnOnce(&str) -> Result<T>,
    ) -> Option<T> {
        written.or_else(|| parse(&ghostty_text(self.ghostty, key)?).log_err(key))
    }

    /// As `value`, for a setting that `config.toml` has as text for `parse` to read too.
    fn text<T>(
        &mut self,
        key: &'static str,
        written: Option<String>,
        parse: impl FnOnce(&str) -> Result<T>,
    ) -> Option<T> {
        let Some(text) = written else {
            return self.value(key, None, parse);
        };
        match parse(&text) {
            Ok(value) => Some(value),
            Err(error) => {
                self.problems.push(Problem { key, error });
                None
            }
        }
    }

    /// Notes a problem with `written`, which `config.toml` gives, unless it's `valid`.
    fn check<T>(
        &mut self,
        key: &'static str,
        written: Option<&T>,
        valid: impl FnOnce(&T) -> bool,
        needs: &'static str,
    ) {
        if !written.is_none_or(valid) {
            let error = anyhow!(needs);
            self.problems.push(Problem { key, error });
        }
    }

    fn themes(&mut self, written: Option<String>, paths: &Paths) -> Option<Themes> {
        let in_config = written.is_some();
        let text = written.or_else(|| ghostty_text(self.ghostty, "theme"))?;
        load_themes(&ThemeNames::parse(&text), paths, |error| {
            if in_config {
                self.problems.push(Problem {
                    key: "theme",
                    error,
                });
            } else {
                eprintln!("benches: theme: {error:#}");
            }
        })
    }
}

/// Replaces a file, keeping its permissions.
pub fn replace_file(path: &Path, text: &str) -> Result<()> {
    let permissions = path.metadata().ok().map(|metadata| metadata.permissions());
    replace_with(path, text, permissions)
}

/// Replaces a file with one that only its owner can read, whatever its permissions were.
pub fn replace_private_file(path: &Path, text: &str) -> Result<()> {
    replace_with(path, text, None)
}

/// Writes a temporary file and renames it into place, so a crash never leaves half a file. A
/// symlink stays one, as its target is replaced. Without `permissions`, the file keeps those of a
/// temporary file, which only its owner can read.
fn replace_with(path: &Path, text: &str, permissions: Option<Permissions>) -> Result<()> {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(directory)
        .with_context(|| format!("create {}", directory.display()))?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)
        .with_context(|| format!("create temporary file in {}", directory.display()))?;
    temporary
        .as_file_mut()
        .write_all(text.as_bytes())
        .with_context(|| format!("write {}", temporary.path().display()))?;
    if let Some(permissions) = permissions {
        std::fs::set_permissions(temporary.path(), permissions)
            .with_context(|| format!("set the permissions of {}", temporary.path().display()))?;
    }
    temporary
        .as_file()
        .sync_all()
        .with_context(|| format!("sync {}", temporary.path().display()))?;
    temporary
        .persist(&path)
        .map_err(|error| error.error)
        .with_context(|| format!("replace {}", path.display()))?;
    Ok(())
}

/// What a running session takes from the config; the rest applies to tabs opened later.
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalSettings {
    pub theme: Theme,
    pub command_finish_after: Option<Duration>,
    pub clipboard_read: ClipboardAccess,
    pub clipboard_write: ClipboardAccess,
    pub selection_word_chars: Vec<char>,
    pub cursor_style: CursorShape,
    pub cursor_blink: bool,
    pub click_to_move: bool,
    pub scrollback_lines: usize,
    /// How long a progress report lasts without an update.
    pub progress_timeout: Duration,
}

fn read_file(paths: &Paths) -> Result<File> {
    let text = read_optional(&paths.config())?;
    let file = text.map(|text| toml::from_str::<File>(&text).context("parse config.toml"));
    Ok(file.transpose()?.unwrap_or_default())
}

impl Config {
    pub fn overlay_translucent(&self) -> bool {
        self.overlay_opacity < 1.0
    }

    /// The git overlay's command, or `None` when `git-command` is blank.
    pub fn git_command(&self) -> Option<&str> {
        let command = self.git_command.as_deref().unwrap_or("lazygit").trim();
        (!command.is_empty()).then_some(command)
    }

    /// What opens `path` at `line`, or `None` when `editor-command` is unset or blank.
    pub fn editor_command(&self, path: &Path, line: Option<u32>) -> Option<String> {
        let command = self.editor_command.as_deref()?.trim();
        if command.is_empty() {
            return None;
        }
        let path = quote(&self.shell, path.to_str()?);
        // The path goes in last, as it may itself hold `{line}`.
        let command = command.replace("{line}", &line.unwrap_or(1).to_string());
        Some(if command.contains("{path}") {
            command.replace("{path}", &path)
        } else {
            format!("{command} {path}")
        })
    }

    /// `config.toml`, then Ghostty's config for the font and theme it leaves out, then `defaults`.
    /// Problems fall back, so the app always starts; the error is why `config.toml` was skipped.
    pub fn load(paths: &Paths, defaults: Self) -> (Self, Option<anyhow::Error>) {
        match read_file(paths) {
            Ok(file) => (Self::resolve_logged(file, paths, defaults), None),
            Err(error) => {
                let config = Self::resolve_logged(File::default(), paths, defaults);
                (config, Some(error))
            }
        }
    }

    /// As `load`, but a `config.toml` that can't be read is an error, so the running config stays.
    pub fn reload(paths: &Paths, defaults: Self) -> Result<Self> {
        Ok(Self::resolve_logged(read_file(paths)?, paths, defaults))
    }

    /// What a session takes, with the theme for a `dark` or light appearance.
    pub fn terminal(&self, dark: bool) -> TerminalSettings {
        TerminalSettings {
            theme: self.themes.pick(dark).clone(),
            command_finish_after: self.command_finish_after,
            clipboard_read: self.clipboard_read,
            clipboard_write: self.clipboard_write,
            selection_word_chars: self.selection_word_chars.clone(),
            cursor_style: self.cursor_style,
            cursor_blink: self.cursor_blink,
            click_to_move: self.click_to_move,
            scrollback_lines: self.scrollback_lines,
            progress_timeout: self.progress_timeout,
        }
    }

    /// What `config.toml` would have for the setting `key`, such as `font.size`, to give this
    /// config, or `None` for one whose default isn't a value.
    pub fn text(&self, key: &str) -> Option<String> {
        fn name(value: impl Serialize) -> Option<String> {
            let value = toml::Value::try_from(value).log_err("name a setting's value")?;
            Some(plain(&value))
        }
        let finish_after = self.command_finish_after;
        Some(match key {
            "background-opacity" => self.background_opacity.to_string(),
            "background-blur" => self.background_blur.to_string(),
            "overlay-opacity" => self.overlay_opacity.to_string(),
            "shortcut-popup" => self.shortcut_popup.to_string(),
            "git-command" => self.git_command()?.to_owned(),
            "editor-in-tab" => self.editor_in_tab.to_string(),
            "term-program" => self.term_program.clone(),
            "auto-secure-input" => self.auto_secure_input.to_string(),
            "notify-on-command-finish" => {
                let mode = finish_after.map_or("never", |_| "unfocused");
                mode.to_owned()
            }
            "notify-on-command-finish-after" => {
                duration_text(finish_after.unwrap_or(DEFAULT_COMMAND_FINISH_AFTER))
            }
            "undo-timeout" => duration_text(self.undo_timeout),
            "window-close-tab-focus" => name(self.close_tab_focus)?,
            "clipboard-read" => name(self.clipboard_read)?,
            "clipboard-write" => name(self.clipboard_write)?,
            "selection-word-chars" => self.selection_word_chars.iter().skip(1).collect(),
            "cursor-style" => name(self.cursor_style)?,
            "cursor-style-blink" => self.cursor_blink.to_string(),
            "cursor-click-to-move" => self.click_to_move.to_string(),
            "option-as-alt" => name(self.option_as_alt)?,
            "mouse-hide-while-typing" => self.hide_pointer_while_typing.to_string(),
            "scrollback-limit-lines" => self.scrollback_lines.to_string(),
            "font.family" => self.font.family.clone(),
            "font.size" => self.font.size.to_string(),
            "font.shaping-break" => {
                let breaks = self.font.shaping_breaks_at_cursor;
                (if breaks { "cursor" } else { "no-cursor" }).to_owned()
            }
            _ => return None,
        })
    }

    fn resolve_logged(file: File, paths: &Paths, defaults: Self) -> Self {
        let (config, problems) = Self::resolve(file, paths, defaults);
        log_problems(&problems);
        config
    }

    /// The config that `file` and Ghostty's give, with the problems of `file`'s values.
    fn resolve(file: File, paths: &Paths, defaults: Self) -> (Self, Vec<Problem>) {
        let ghostty = read_optional(&paths.ghostty_dir.join("config"))
            .log_err("ghostty config")
            .flatten()
            .unwrap_or_default();
        let ghostty_list = |key: &str| -> Vec<String> {
            let lines = ghostty_lines(&ghostty, key).into_iter();
            lines.map(str::to_owned).collect()
        };
        let flag = |text: &str| Ok(text.parse::<bool>()?);
        let mut from = Resolver {
            ghostty: &ghostty,
            problems: Vec::new(),
        };
        from.check(
            "shell",
            file.shell.as_ref(),
            |shell| shell.is_absolute() && is_executable_file(shell),
            "Needs the absolute path of a program",
        );
        for (key, opacity) in [
            ("background-opacity", &file.background_opacity),
            ("overlay-opacity", &file.overlay_opacity),
        ] {
            from.check(
                key,
                opacity.as_ref(),
                |opacity| (0.0..=1.0).contains(opacity),
                "Needs a number from 0 to 1",
            );
        }
        let within_bounds = |opacity: f32| (!opacity.is_nan()).then(|| opacity.clamp(0.0, 1.0));
        from.check(
            "font.size",
            file.font.size.as_ref(),
            |size| (1.0..=1000.0).contains(size),
            "Needs a size in points",
        );
        let finish_marks = from
            .text(
                "notify-on-command-finish",
                file.notify_on_command_finish,
                |mode| match mode {
                    "unfocused" | "always" => Ok(true),
                    "never" => Ok(false),
                    other => bail!("unknown value {other}"),
                },
            )
            .unwrap_or(false);
        let finish_after = from
            .text(
                "notify-on-command-finish-after",
                file.notify_on_command_finish_after,
                parse_duration,
            )
            .unwrap_or(DEFAULT_COMMAND_FINISH_AFTER);
        let config = Self {
            shell: file.shell.unwrap_or(defaults.shell),
            font: FontConfig {
                family: from
                    .value("font.family", file.font.family, |family| {
                        Ok(family.to_owned())
                    })
                    .unwrap_or(defaults.font.family),
                size: from
                    .value("font.size", file.font.size, |size| Ok(size.parse()?))
                    .unwrap_or(defaults.font.size),
                symbols_family: file.font.symbols_family,
                fallback_families: ghostty_list("font.family").into_iter().skip(1).collect(),
                features: (file.font.features).unwrap_or_else(|| ghostty_list("font.features")),
                shaping_breaks_at_cursor: shaping_breaks_at_cursor(
                    &(file.font.shaping_break)
                        .unwrap_or_else(|| ghostty_list("font.shaping-break")),
                ),
                adjust_icon_height: from.text(
                    "font.adjust-icon-height",
                    file.font.adjust_icon_height,
                    |height| height.parse().map_err(|error| anyhow!("{error}")),
                ),
            },
            themes: from.themes(file.theme, paths).unwrap_or_default(),
            background_opacity: from
                .value("background-opacity", file.background_opacity, |opacity| {
                    Ok(opacity.parse()?)
                })
                .and_then(within_bounds)
                .unwrap_or(defaults.background_opacity),
            background_blur: from
                .value("background-blur", file.background_blur, |blur| {
                    Ok(ghostty_blur(blur))
                })
                .unwrap_or(defaults.background_blur),
            overlay_opacity: file
                .overlay_opacity
                .and_then(within_bounds)
                .unwrap_or(defaults.overlay_opacity),
            shortcut_popup: file.shortcut_popup.unwrap_or(defaults.shortcut_popup),
            tabs: file.tabs.unwrap_or(defaults.tabs),
            jump_command: file.jump_command,
            git_command: file.git_command,
            editor_command: file.editor_command,
            editor_in_tab: file.editor_in_tab.unwrap_or(defaults.editor_in_tab),
            term_program: file.term_program.unwrap_or(defaults.term_program),
            working_directory: from
                .text("working-directory", file.working_directory, |directory| {
                    working_directory(directory, &home_dir(), std::env::current_dir().ok())
                })
                .unwrap_or_else(home_dir),
            auto_secure_input: from
                .value("auto-secure-input", file.auto_secure_input, flag)
                .unwrap_or(defaults.auto_secure_input),
            command_finish_after: finish_marks.then_some(finish_after),
            undo_timeout: from
                .text("undo-timeout", file.undo_timeout, parse_duration)
                .unwrap_or(defaults.undo_timeout),
            close_tab_focus: from
                .value(
                    "window-close-tab-focus",
                    file.window_close_tab_focus,
                    parse_name,
                )
                .unwrap_or(defaults.close_tab_focus),
            clipboard_read: from
                .value("clipboard-read", file.clipboard_read, parse_name)
                .unwrap_or(defaults.clipboard_read),
            clipboard_write: from
                .value("clipboard-write", file.clipboard_write, parse_name)
                .unwrap_or(defaults.clipboard_write),
            selection_word_chars: from
                .value("selection-word-chars", file.selection_word_chars, |chars| {
                    Ok(chars.to_owned())
                })
                .map_or(defaults.selection_word_chars, |chars| word_chars(&chars)),
            cursor_style: from
                .value("cursor-style", file.cursor_style, parse_name)
                .unwrap_or(defaults.cursor_style),
            cursor_blink: from
                .value("cursor-style-blink", file.cursor_style_blink, flag)
                .unwrap_or(defaults.cursor_blink),
            click_to_move: from
                .value("cursor-click-to-move", file.cursor_click_to_move, flag)
                .unwrap_or(defaults.click_to_move),
            option_as_alt: from
                .value("option-as-alt", file.option_as_alt, |keys| {
                    Ok(match keys.parse() {
                        Ok(both) => OptionAsAlt::Both(both),
                        Err(_) => OptionAsAlt::One(parse_name(keys)?),
                    })
                })
                .unwrap_or(defaults.option_as_alt),
            hide_pointer_while_typing: from
                .value(
                    "mouse-hide-while-typing",
                    file.mouse_hide_while_typing,
                    flag,
                )
                .unwrap_or(defaults.hide_pointer_while_typing),
            scrollback_lines: from
                .value(
                    "scrollback-limit-lines",
                    file.scrollback_limit_lines,
                    |lines| match lines {
                        "unlimited" => Ok(usize::MAX),
                        lines => Ok(lines.parse()?),
                    },
                )
                .unwrap_or(defaults.scrollback_lines),
            disabled_plugins: file.plugins.left_out(),
            plugin_settings: (file.plugins.tables.into_iter())
                .map(|(name, table)| (name, table.settings))
                .collect(),
            keys: file.keys,
            progress_timeout: defaults.progress_timeout,
        };
        (config, from.problems)
    }
}

/// `$SHELL`, else the login shell from the password database, else `FALLBACK_SHELL`; the first
/// that is an executable file. Unlike the environment, the password database is right when Finder
/// launches the app.
fn default_shell(
    env_shell: Option<std::ffi::OsString>,
    login_shell: Option<PathBuf>,
    is_executable: impl Fn(&Path) -> bool,
) -> PathBuf {
    env_shell
        .map(PathBuf::from)
        .into_iter()
        .chain(login_shell)
        .find(|path| path.is_absolute() && is_executable(path))
        .unwrap_or_else(|| PathBuf::from(FALLBACK_SHELL))
}

fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// Whether `claude` is installed. Tabs run through the login shell, whose `PATH` a Finder-launched
/// app doesn't have, so the usual install directories are checked as well.
fn claude_installed(
    path: Option<std::ffi::OsString>,
    home: &Path,
    is_executable: impl Fn(&Path) -> bool,
) -> bool {
    let known = [
        home.join(".local/bin"),
        home.join(".claude/local"),
        "/opt/homebrew/bin".into(),
        "/usr/local/bin".into(),
    ];
    path.iter()
        .flat_map(std::env::split_paths)
        .chain(known)
        .any(|dir| is_executable(&dir.join("claude")))
}

fn default_tabs(claude: bool) -> Vec<TabSpec> {
    let claude = claude.then(|| TabSpec {
        title: "claude".to_owned(),
        command: Some("claude".to_owned()),
    });
    claude
        .into_iter()
        .chain([TabSpec {
            title: "shell".to_owned(),
            command: None,
        }])
        .collect()
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

/// Ghostty's `working-directory` values. A bundled app launches in `/`, so `inherit` only differs
/// from home when Benches was started from a terminal.
fn working_directory(
    value: &str,
    home: &Path,
    launch_directory: Option<PathBuf>,
) -> Result<PathBuf> {
    match value {
        "home" => Ok(home.to_owned()),
        "inherit" => Ok(launch_directory
            .filter(|directory| directory != Path::new("/"))
            .unwrap_or_else(|| home.to_owned())),
        path => {
            let folder = expand_home(path, home);
            ensure!(
                folder.is_absolute() && folder.is_dir(),
                "{path} isn't an existing folder"
            );
            Ok(folder)
        }
    }
}

/// `path` with a leading `~` as the `home` folder.
pub fn expand_home(path: &str, home: &Path) -> PathBuf {
    match path.strip_prefix('~') {
        Some("") => home.to_owned(),
        Some(rest) if rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
        _ => PathBuf::from(path),
    }
}

pub fn read_optional(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

/// Every value of `key` in a Ghostty-style `key = value` file, in order. An empty value resets
/// the key, dropping it and everything before it.
fn ghostty_values<'a>(text: &'a str, key: &str) -> Vec<&'a str> {
    let mut values = Vec::new();
    for (_, value) in text
        .lines()
        .filter_map(|line| line.trim().split_once('='))
        .filter(|(name, _)| name.trim() == key)
    {
        match value.trim().trim_matches('"') {
            "" => values.clear(),
            value => values.push(value),
        }
    }
    values
}

/// One of an enum's names, as `config.toml` spells it.
fn parse_name<T: DeserializeOwned>(name: &str) -> Result<T> {
    let name: StrDeserializer<'_, ValueError> = name.into_deserializer();
    Ok(T::deserialize(name)?)
}

/// Ghostty's word boundaries always include U+0000, which fills an empty cell.
fn word_chars(chars: &str) -> Vec<char> {
    std::iter::once('\0').chain(chars.chars()).collect()
}

/// Ghostty's duration syntax: units such as `500ms`, `5s` and `1m30s`, added up.
pub(crate) fn parse_duration(text: &str) -> Result<Duration> {
    let mut total = Duration::ZERO;
    let mut rest = text.trim();
    anyhow::ensure!(!rest.is_empty(), "empty duration");
    while !rest.is_empty() {
        let digits = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        let (number, tail) = rest.split_at(digits);
        let number: u64 = number.parse().with_context(|| format!("duration {text}"))?;
        let letters = tail
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(tail.len());
        let (unit, next) = tail.split_at(letters);
        total += match unit.trim() {
            "ms" => Duration::from_millis(number),
            "s" => Duration::from_secs(number),
            "m" => Duration::from_secs(number * 60),
            "h" => Duration::from_secs(number * 3600),
            "d" => Duration::from_secs(number * 86400),
            _ => bail!("unknown unit {unit:?} in duration {text}"),
        };
        rest = next.trim_start();
    }
    Ok(total)
}

/// `duration` as `parse_duration` reads it back.
fn duration_text(duration: Duration) -> String {
    match duration.subsec_millis() {
        0 => format!("{}s", duration.as_secs()),
        _ => format!("{}ms", duration.as_millis()),
    }
}

/// Ghostty's `font-shaping-break`: comma-separated options, where `no-` turns one off, and the
/// cursor is on unless a later mention says otherwise.
fn shaping_breaks_at_cursor(values: &[String]) -> bool {
    values
        .iter()
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .fold(true, |breaks, option| match option {
            "cursor" => true,
            "no-cursor" => false,
            _ => breaks,
        })
}

/// Ghostty's `background-blur`: `false` or a radius of 0 is off, and `true`, another radius or
/// a glass style is on.
fn ghostty_blur(value: &str) -> bool {
    !matches!(value, "false" | "0")
}

/// The themes that `theme` names, as Ghostty takes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThemeNames {
    /// The same theme for a light and a dark system appearance.
    One(Option<String>),
    /// `light:X,dark:Y`, where one left out is the built-in theme.
    Split {
        light: Option<String>,
        dark: Option<String>,
    },
}

impl Default for ThemeNames {
    fn default() -> Self {
        Self::One(None)
    }
}

impl ThemeNames {
    pub fn parse(text: &str) -> Self {
        let half = |prefix| {
            text.split(',')
                .find_map(|part| part.trim().strip_prefix(prefix))
                .map(|name| name.trim().to_owned())
        };
        match (half("light:"), half("dark:")) {
            (None, None) => Self::One(Some(text.trim().to_owned())),
            (light, dark) => Self::Split { light, dark },
        }
    }

    /// What `parse` reads back, or `None` if no theme is named.
    pub fn text(&self) -> Option<String> {
        let (light, dark) = match self {
            Self::One(name) => return name.clone(),
            Self::Split { light, dark } => (light, dark),
        };
        let light = light.as_ref().map(|name| format!("light:{name}"));
        let dark = dark.as_ref().map(|name| format!("dark:{name}"));
        let halves: Vec<String> = light.into_iter().chain(dark).collect();
        (!halves.is_empty()).then(|| halves.join(","))
    }

    /// Splits one theme into two, or keeps only the one for a `dark` or light appearance, else the
    /// other.
    pub fn toggled(self, in_dark: bool) -> Self {
        match self {
            Self::One(name) => Self::Split {
                light: name.clone(),
                dark: name,
            },
            Self::Split { light, dark } if in_dark => Self::One(dark.or(light)),
            Self::Split { light, dark } => Self::One(light.or(dark)),
        }
    }
}

/// Loads the themes `names` has, handing `refuse` why any can't be. A half that can't takes the
/// other's theme, so a typo in one doesn't lose both.
fn load_themes(
    names: &ThemeNames,
    paths: &Paths,
    mut refuse: impl FnMut(anyhow::Error),
) -> Option<Themes> {
    let mut load = |name: &Option<String>| match name {
        Some(name) => load_theme(name, paths).map_err(&mut refuse).ok(),
        None => Some(Theme::default()),
    };
    let (light, dark) = match names {
        ThemeNames::One(name) => {
            let theme = load(name);
            (theme.clone(), theme)
        }
        ThemeNames::Split { light, dark } => (load(light), load(dark)),
    };
    Some(Themes {
        light: light.clone().or_else(|| dark.clone())?,
        dark: dark.or(light)?,
    })
}

/// The folders themes are looked for in, in order.
fn theme_dirs(paths: &Paths) -> impl Iterator<Item = PathBuf> {
    [paths.dir.join("themes"), paths.ghostty_dir.join("themes")]
        .into_iter()
        .chain(paths.ghostty_themes.iter().cloned())
}

/// The names of the installed themes, in alphabetical order.
pub fn theme_names(paths: &Paths) -> Vec<String> {
    let mut names: Vec<String> = theme_dirs(paths)
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            (!name.starts_with('.') && entry.path().is_file()).then_some(name)
        })
        .collect();
    names.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
    names.dedup();
    names
}

fn load_theme(name: &str, paths: &Paths) -> Result<Theme> {
    let path = if Path::new(name).is_absolute() {
        PathBuf::from(name)
    } else {
        theme_dirs(paths)
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
            .with_context(|| format!("no theme named {name}"))?
    };
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    parse_theme(&text).with_context(|| format!("parse {}", path.display()))
}

fn parse_theme(text: &str) -> Result<Theme> {
    let color = |key: &str| {
        ghostty_values(text, key)
            .last()
            .map(|value| parse_color(value))
            .transpose()
    };
    let mut theme = Theme::default();
    theme.foreground = color("foreground")?.unwrap_or(theme.foreground);
    theme.background = color("background")?.unwrap_or(theme.background);
    theme.cursor = color("cursor-color")?;
    theme.selection_background = color("selection-background")?;
    theme.selection_foreground = color("selection-foreground")?;
    for entry in ghostty_values(text, "palette") {
        let (index, value) = entry
            .split_once('=')
            .with_context(|| format!("palette entry {entry}"))?;
        theme
            .palette
            .push((index.trim().parse()?, parse_color(value)?));
    }
    Ok(theme)
}

fn parse_color(value: &str) -> Result<Rgb> {
    let hex = value.trim().trim_start_matches('#');
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("colour {value} isn't #rrggbb");
    }
    let channel =
        |range| u8::from_str_radix(&hex[range], 16).with_context(|| format!("colour {value}"));
    Ok(Rgb {
        r: channel(0..2)?,
        g: channel(2..4)?,
        b: channel(4..6)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_color_rejects_non_hex_without_panicking() {
        for value in ["#1ä234", "#+f+f+f", "#12345g", "#12345"] {
            assert!(parse_color(value).is_err(), "{value}");
        }
        assert_eq!(parse_color("#0a1B2c").unwrap().g, 0x1b);
    }

    fn paths(config: Option<&str>, ghostty: Option<&str>) -> (tempfile::TempDir, Paths) {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        for (dir, text) in [(&paths.dir, config), (&paths.ghostty_dir, ghostty)] {
            std::fs::create_dir_all(dir.join("themes")).unwrap();
            std::fs::write(
                dir.join("themes/dusk"),
                "palette = 1=#ff0000\nbackground = #101010\nforeground = #eeeeee\n",
            )
            .unwrap();
            std::fs::write(dir.join("themes/dawn"), "background = #f0f0f0\n").unwrap();
            if let Some(text) = text {
                let name = if dir == &paths.dir {
                    "config.toml"
                } else {
                    "config"
                };
                std::fs::write(dir.join(name), text).unwrap();
            }
        }
        (root, paths)
    }

    #[test]
    fn written_settings_say_which_file_gives_them() {
        let (_root, paths) = paths(
            Some("shell = \"/bin/zsh\"\n[font]\nsize = 12.5\nfeatures = [\"-calt\", \"ss01\"]\n"),
            Some("font-size = 14\nfont-family = Iosevka\n"),
        );
        let written = Written::read(&paths).unwrap();
        let get = |path: &[&str], key| written.get(path, key);
        let config = |text: &str| Some((text.to_owned(), Origin::Config));
        assert_eq!(get(&[], "shell"), config("/bin/zsh"));
        assert_eq!(get(&["font"], "size"), config("12.5"));
        assert_eq!(get(&["font"], "features"), config("-calt, ss01"));
        assert_eq!(
            get(&["font"], "family"),
            Some(("Iosevka".to_owned(), Origin::Ghostty))
        );
        assert_eq!(get(&[], "theme"), None);
    }

    #[test]
    fn ghosttys_keys_are_for_settings_that_exist() {
        let schema: serde_json::Value = serde_json::from_str(&schema()).unwrap();
        for (key, ..) in GHOSTTY_KEYS {
            let (table, name) = match key.strip_prefix("font.") {
                Some(name) => (&schema["$defs"]["FontFile"], name),
                None => (&schema, *key),
            };
            assert!(table["properties"].get(name).is_some(), "{key}");
        }
    }

    #[test]
    fn working_directory_resolves_ghostty_values_and_refuses_missing_folders() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let project = home.join("dev");
        std::fs::create_dir_all(&project).unwrap();
        let launched = root.path().to_owned();
        let resolve = |value: &str, launch| working_directory(value, &home, launch).ok();
        assert_eq!(resolve("home", None).as_ref(), Some(&home));
        assert_eq!(resolve("~", None).as_ref(), Some(&home));
        assert_eq!(resolve("~/dev", None).as_ref(), Some(&project));
        assert_eq!(resolve(project.to_str().unwrap(), None), Some(project));
        assert_eq!(resolve("inherit", Some(launched.clone())), Some(launched));
        assert_eq!(resolve("inherit", Some("/".into())).as_ref(), Some(&home));
        assert_eq!(resolve("inherit", None).as_ref(), Some(&home));
        assert_eq!(resolve("~/missing", None), None);
        assert_eq!(resolve("relative", None), None);
    }

    #[test]
    fn working_directory_comes_from_config_toml_then_ghostty() {
        let folder = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let toml = format!("working-directory = {:?}\n", folder.path());
        let ghostty = format!(
            "working-directory = /nope\nworking-directory = {}\n",
            other.path().display()
        );
        let load = |config: Option<&str>, ghostty: Option<&str>| {
            let (_root, paths) = paths(config, ghostty);
            Config::load(&paths, Config::default()).0.working_directory
        };
        assert_eq!(load(Some(&toml), Some(&ghostty)), folder.path());
        assert_eq!(load(None, Some(&ghostty)), other.path());
        assert_eq!(load(None, Some("working-directory = /nope\n")), home_dir());
        assert_eq!(load(None, None), home_dir());
    }

    #[test]
    fn ghostty_empty_value_resets_a_list() {
        let ghostty = "font-family = Old\nfont-family = \"\"\nfont-family = JetBrains Mono\nfont-family = Symbols\nfont-feature = -calt\nfont-feature =\n";
        let (_root, paths) = paths(None, Some(ghostty));
        let font = Config::load(&paths, Config::default()).0.font;
        assert_eq!(font.family, "JetBrains Mono");
        assert_eq!(font.fallback_families, ["Symbols"]);
        assert!(font.features.is_empty());
    }

    #[test]
    fn the_default_shell_prefers_the_environment_then_the_login_shell_then_the_fallback() {
        let exists = |path: &Path| path.starts_with("/usr/bin");
        let shell = |env: Option<&str>, login: Option<&str>| {
            default_shell(env.map(Into::into), login.map(PathBuf::from), exists)
        };
        assert_eq!(
            shell(Some("/usr/bin/fish"), Some("/usr/bin/bash")),
            Path::new("/usr/bin/fish")
        );
        assert_eq!(
            shell(Some("/gone/fish"), Some("/usr/bin/bash")),
            Path::new("/usr/bin/bash")
        );
        assert_eq!(
            shell(Some(""), Some("/usr/bin/bash")),
            Path::new("/usr/bin/bash")
        );
        assert_eq!(shell(None, None), Path::new(FALLBACK_SHELL));
        assert_eq!(
            shell(Some("fish"), Some("/gone/bash")),
            Path::new(FALLBACK_SHELL)
        );
    }

    #[test]
    fn claude_is_found_on_the_path_or_in_the_usual_install_directories() {
        let home = Path::new("/home/me");
        let check = |path: Option<&str>, found: &'static str| {
            claude_installed(path.map(Into::into), home, |p| p == Path::new(found))
        };
        assert!(check(Some("/a:/opt/x"), "/opt/x/claude"));
        assert!(check(None, "/home/me/.local/bin/claude"));
        assert!(check(None, "/home/me/.claude/local/claude"));
        assert!(check(Some("/a"), "/opt/homebrew/bin/claude"));
        assert!(check(Some("/a"), "/usr/local/bin/claude"));
        assert!(!check(Some("/a:/b"), "/elsewhere/claude"));
    }

    #[test]
    fn without_claude_the_default_tabs_are_just_the_shell() {
        let titles = |claude| -> Vec<String> {
            default_tabs(claude)
                .into_iter()
                .map(|tab| tab.title)
                .collect()
        };
        assert_eq!(titles(true), ["claude", "shell"]);
        assert_eq!(titles(false), ["shell"]);
    }

    #[test]
    fn missing_files_give_the_defaults() {
        let (_root, paths) = paths(None, None);
        assert_eq!(Config::load(&paths, Config::default()).0, Config::default());
    }

    #[test]
    fn ghostty_fills_the_font_and_theme_with_the_last_theme_winning() {
        let ghostty = "# comment\nfont-size = 14\nfont-family = Iosevka\nfont-family = Symbols\ntheme = nope\ntheme = dusk\n";
        let (_root, paths) = paths(None, Some(ghostty));
        let config = Config::load(&paths, Config::default()).0;
        assert_eq!(
            config.font,
            FontConfig {
                family: "Iosevka".to_owned(),
                size: 14.0,
                symbols_family: None,
                fallback_families: vec!["Symbols".to_owned()],
                features: Vec::new(),
                shaping_breaks_at_cursor: true,
                adjust_icon_height: None,
            }
        );
        assert_eq!(
            config.themes.dark.background,
            Rgb {
                r: 0x10,
                g: 0x10,
                b: 0x10
            }
        );
        assert_eq!(
            config.themes.dark.palette,
            [(
                1,
                Rgb {
                    r: 0xff,
                    g: 0,
                    b: 0
                }
            )]
        );
    }

    #[test]
    fn adjust_icon_height_comes_from_config_toml_then_ghostty() {
        let adjust = |config: Option<&str>, ghostty: Option<&str>| {
            let (_root, paths) = paths(config, ghostty);
            Config::load(&paths, Config::default())
                .0
                .font
                .adjust_icon_height
        };
        assert_eq!(adjust(None, None), None);
        assert_eq!(
            adjust(None, Some("adjust-icon-height = -10%\n")),
            Some(Modifier::Percent(0.9))
        );
        assert_eq!(
            adjust(
                Some("[font]\nadjust-icon-height = \"3\"\n"),
                Some("adjust-icon-height = 20%\n")
            ),
            Some(Modifier::Absolute(3))
        );
        assert_eq!(
            adjust(Some("[font]\nadjust-icon-height = \"big\"\n"), None),
            None
        );
    }

    #[test]
    fn background_comes_from_config_toml_then_ghostty_within_bounds() {
        let background = |config: Option<&str>, ghostty: Option<&str>| {
            let (_root, paths) = paths(config, ghostty);
            let config = Config::load(&paths, Config::default()).0;
            (config.background_opacity, config.background_blur)
        };
        assert_eq!(background(None, None), (1.0, false));
        assert_eq!(
            background(
                None,
                Some("background-opacity = 0.8\nbackground-blur = 20\n")
            ),
            (0.8, true)
        );
        assert_eq!(
            background(None, Some("background-blur = macos-glass-regular\n")),
            (1.0, true)
        );
        assert_eq!(
            background(None, Some("background-blur = 0\n")),
            (1.0, false)
        );
        assert_eq!(
            background(
                Some("background-opacity = 0.5\nbackground-blur = false\n"),
                Some("background-opacity = 0.8\nbackground-blur = true\n")
            ),
            (0.5, false)
        );
        assert_eq!(
            background(Some("background-opacity = 1.5\n"), None),
            (1.0, false)
        );
        assert_eq!(
            background(Some("background-opacity = -1\n"), None),
            (0.0, false)
        );
        assert_eq!(
            background(Some("background-opacity = nan\n"), None),
            (1.0, false)
        );
    }

    #[test]
    fn overlay_opacity_is_its_own_within_bounds() {
        let overlay = |config: &str| {
            let (_root, paths) = paths(Some(config), None);
            Config::load(&paths, Config::default()).0.overlay_opacity
        };
        assert_eq!(overlay(""), 0.7);
        assert_eq!(overlay("background-opacity = 0.8\n"), 0.7);
        assert_eq!(overlay("overlay-opacity = 0.5\n"), 0.5);
        assert_eq!(overlay("overlay-opacity = 1.5\n"), 1.0);
    }

    #[test]
    fn clipboard_access_defaults_to_asking_for_reads_and_allowing_writes() {
        let (_root, paths) = paths(None, None);
        let config = Config::load(&paths, Config::default()).0;
        assert_eq!(config.clipboard_read, ClipboardAccess::Ask);
        assert_eq!(config.clipboard_write, ClipboardAccess::Allow);
    }

    #[test]
    fn clipboard_access_comes_from_config_toml_then_ghostty() {
        let (_root, paths) = paths(
            Some("clipboard-read = \"allow\"\n"),
            Some("clipboard-read = deny\nclipboard-write = ask\n"),
        );
        let config = Config::load(&paths, Config::default()).0;
        assert_eq!(config.clipboard_read, ClipboardAccess::Allow);
        assert_eq!(config.clipboard_write, ClipboardAccess::Ask);
    }

    #[test]
    fn an_unknown_ghostty_clipboard_value_falls_back_to_the_default() {
        let (_root, paths) = paths(None, Some("clipboard-read = sometimes\n"));
        assert_eq!(
            Config::load(&paths, Config::default()).0.clipboard_read,
            ClipboardAccess::Ask
        );
    }

    #[test]
    fn selection_word_chars_come_from_config_toml_then_ghostty_then_the_default() {
        let word_chars = |toml, ghostty| {
            let (_root, paths) = paths(toml, ghostty);
            Config::load(&paths, Config::default())
                .0
                .selection_word_chars
        };
        let default: Vec<char> = "\0 \t'\"│`|:;,()[]{}<>$".chars().collect();
        assert_eq!(word_chars(None, None), default);
        assert_eq!(
            word_chars(None, Some("selection-word-chars = \" .\"\n")),
            ['\0', ' ', '.']
        );
        assert_eq!(
            word_chars(
                Some("selection-word-chars = \"\\t/\"\n"),
                Some("selection-word-chars = .\n")
            ),
            ['\0', '\t', '/']
        );
    }

    #[test]
    fn git_command_defaults_to_lazygit_and_blank_disables_it() {
        let git_command = |config: Option<&str>| {
            let (_root, paths) = paths(config, None);
            Config::load(&paths, Config::default())
                .0
                .git_command()
                .map(str::to_owned)
        };
        assert_eq!(git_command(None).as_deref(), Some("lazygit"));
        assert_eq!(
            git_command(Some("git-command = \"gitui -t mocha\"\n")).as_deref(),
            Some("gitui -t mocha")
        );
        assert_eq!(git_command(Some("git-command = \"\"\n")), None);
        assert_eq!(git_command(Some("git-command = \"  \"\n")), None);
    }

    #[test]
    fn the_editor_command_takes_the_path_and_line() {
        let command = |editor: Option<&str>, path: &str, line| {
            let config = Config {
                shell: "/bin/zsh".into(),
                editor_command: editor.map(str::to_owned),
                ..Config::default()
            };
            config.editor_command(Path::new(path), line)
        };
        assert_eq!(command(None, "/a", None), None);
        assert_eq!(command(Some(" "), "/a", None), None);
        let expect = |editor, path, line, want: &str| {
            assert_eq!(command(Some(editor), path, line).as_deref(), Some(want));
        };
        expect("nvim +{line} {path}", "/a b", Some(7), "nvim +7 '/a b'");
        expect("zed {path}:{line}", "/a", None, "zed '/a':1");
        expect("vim", "/a", Some(7), "vim '/a'");
        expect("vim +{line}", "/{line}'", Some(7), r"vim +7 '/{line}'\'''");
    }

    #[test]
    fn plugins_can_be_disabled_by_name() {
        let (_root, paths) = paths(Some("[plugins]\ndisabled = [\"worktrunk\"]\n"), None);
        let config = Config::load(&paths, Config::default()).0;
        assert_eq!(config.disabled_plugins, ["worktrunk"]);
        assert!(Config::default().disabled_plugins.is_empty());
    }

    #[test]
    fn a_plugins_own_table_goes_before_the_disabled_list() {
        let text = "[plugins]\ndisabled = [\"a\", \"b\"]\n[plugins.a]\nenabled = true\n[plugins.c]\nenabled = false\n[plugins.d]\n";
        let (_root, paths) = paths(Some(text), None);
        assert_eq!(
            Config::reload(&paths, Config::default())
                .unwrap()
                .disabled_plugins,
            ["b", "c"]
        );
        let written = Written::read(&paths).unwrap();
        let on = |name: &str| Change::new(&["plugins", name], "enabled", None);
        let others = Change::new(&["plugins"], "disabled", Some(vec!["a"].into()));
        assert_eq!(written.plugin_changes("b", true), [on("b"), others]);
        assert_eq!(written.plugin_changes("c", true), [on("c")]);
    }

    #[test]
    fn a_plugins_table_gives_its_settings() {
        let text = "[plugins.a]\nenabled = true\nsort = \"name\"\nlimit = 5\n";
        let (_root, paths) = paths(Some(text), None);
        let config = Config::reload(&paths, Config::default()).unwrap();
        let settings = serde_json::to_value(&config.plugin_settings["a"]).unwrap();
        assert_eq!(settings, serde_json::json!({"sort": "name", "limit": 5}));
    }

    #[test]
    fn saving_writes_a_change_and_answers_the_config_it_gives() {
        let (_root, paths) = paths(None, Some("font-size = 13\n"));
        let size = |value| Change::new(&["font"], "size", value);
        let save = |change| save(&paths, &[change], Config::default(), |_| Ok(())).unwrap();
        assert_eq!(save(size(Some(15.into()))).font.size, 15.0);
        let text = std::fs::read_to_string(paths.config()).unwrap();
        assert_eq!(text, format!("{SCHEMA_DIRECTIVE}\n\n[font]\nsize = 15\n"));
        assert!(paths.schema().exists());
        assert_eq!(save(size(None)).font.size, 13.0);
    }

    #[test]
    fn a_change_that_wouldnt_load_is_refused_and_leaves_the_file() {
        let file = "theme = \"/none\" # mine\n";
        let (_root, paths) = paths(Some(file), None);
        let refused = |path: &[&str], key: &str, value: toml::Value| {
            let changes = [Change::new(path, key, Some(value))];
            let error = save(&paths, &changes, Config::default(), |_| Ok(())).unwrap_err();
            assert_eq!(std::fs::read_to_string(paths.config()).unwrap(), file);
            format!("{error:#}")
        };
        refused(&[], "shell", "zsh".into());
        refused(&[], "working-directory", "/no/such/folder".into());
        refused(&[], "background-opacity", 2.into());
        refused(&[], "overlay-opacity", 2.into());
        refused(&[], "notify-on-command-finish", "sometimes".into());
        refused(&[], "notify-on-command-finish-after", "5 parsecs".into());
        refused(&[], "undo-timeout", "5 parsecs".into());
        refused(&["font"], "size", 0.into());
        refused(&["font"], "adjust-icon-height", "tall".into());
        refused(&[], "clipboard-read", "maybe".into());
        assert!(refused(&[], "theme", "light:nope".into()).contains("no theme named nope"));
        let changes = [Change::new(&["keys"], "find", Some("x".into()))];
        let checked = save(&paths, &changes, Config::default(), |_| bail!("no"));
        assert!(checked.is_err());
        assert_eq!(std::fs::read_to_string(paths.config()).unwrap(), file);
    }

    #[test]
    fn saving_through_a_symlink_keeps_it_and_the_files_permissions() {
        let (root, paths) = paths(None, None);
        let target = root.path().join("dotfile");
        std::fs::write(&target, "shell = \"/bin/sh\"\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::create_dir_all(&paths.dir).unwrap();
        std::os::unix::fs::symlink(&target, paths.config()).unwrap();
        let changes = [Change::new(&[], "shell", None)];
        save(&paths, &changes, Config::default(), |_| Ok(())).unwrap();
        assert!(paths.config().is_symlink());
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "# shell = \"/bin/sh\"\n"
        );
        assert_eq!(
            target.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn config_toml_overrides_ghostty_key_by_key() {
        let config = "shell = \"/bin/zsh\"\njump-command = \"j\"\n[font]\nsize = 12\nsymbols-family = \"Icons NF\"\n[[tabs]]\ntitle = \"shell\"\n";
        let (_root, paths) = paths(
            Some(config),
            Some("font-size = 14\nfont-family = Iosevka\n"),
        );
        let config = Config::load(&paths, Config::default()).0;
        assert_eq!(config.shell, PathBuf::from("/bin/zsh"));
        assert_eq!(config.jump_command.as_deref(), Some("j"));
        assert_eq!(
            config.font,
            FontConfig {
                family: "Iosevka".to_owned(),
                size: 12.0,
                symbols_family: Some("Icons NF".to_owned()),
                fallback_families: Vec::new(),
                features: Vec::new(),
                shaping_breaks_at_cursor: true,
                adjust_icon_height: None,
            }
        );
        assert_eq!(
            config.tabs,
            [TabSpec {
                title: "shell".to_owned(),
                command: None
            }]
        );
    }

    #[test]
    fn ghostty_font_features_fill_in_and_config_toml_replaces_them() {
        let ghostty = "font-feature = -calt\nfont-feature = ss01\n";
        let features = |config: Option<&str>| {
            let (_root, paths) = paths(config, Some(ghostty));
            Config::load(&paths, Config::default()).0.font.features
        };
        assert_eq!(features(None), ["-calt", "ss01"]);
        assert_eq!(
            features(Some("[font]\nfeatures = [\"+liga\"]\n")),
            ["+liga"]
        );
        assert!(features(Some("[font]\nfeatures = []\n")).is_empty());
    }

    #[test]
    fn auto_secure_input_reads_ghostty_and_config_toml_replaces_it() {
        let auto = |config: Option<&str>, ghostty: Option<&str>| {
            let (_root, paths) = paths(config, ghostty);
            Config::load(&paths, Config::default()).0.auto_secure_input
        };
        assert!(auto(None, None));
        assert!(!auto(None, Some("macos-auto-secure-input = false\n")));
        assert!(auto(
            Some("auto-secure-input = true\n"),
            Some("macos-auto-secure-input = false\n")
        ));
        assert!(!auto(Some("auto-secure-input = false\n"), None));
    }

    #[test]
    fn typing_and_cursor_settings_read_ghostty_and_config_toml_replaces_them() {
        let load = |config: Option<&str>, ghostty: Option<&str>| {
            let (_root, paths) = paths(config, ghostty);
            let (config, error) = Config::load(&paths, Config::default());
            assert!(error.is_none(), "{error:?}");
            (
                config.cursor_style,
                config.cursor_blink,
                config.click_to_move,
                config.option_as_alt,
                config.hide_pointer_while_typing,
                config.scrollback_lines,
            )
        };
        let defaults = (
            CursorShape::Block,
            false,
            true,
            OptionAsAlt::Both(true),
            false,
            10_000,
        );
        assert_eq!(load(None, None), defaults);
        let ghostty = "cursor-style = block_hollow\ncursor-style-blink = true\n\
                       cursor-click-to-move = false\n\
                       macos-option-as-alt = left\nmouse-hide-while-typing = true\n\
                       scrollback-limit-lines = 500\n";
        assert_eq!(
            load(None, Some(ghostty)),
            (
                CursorShape::BlockHollow,
                true,
                false,
                OptionAsAlt::One(Side::Left),
                true,
                500
            )
        );
        let config = "cursor-style = \"bar\"\ncursor-style-blink = false\n\
                      cursor-click-to-move = true\n\
                      option-as-alt = \"right\"\nmouse-hide-while-typing = false\n\
                      scrollback-limit-lines = 20\n";
        assert_eq!(
            load(Some(config), Some(ghostty)),
            (
                CursorShape::Bar,
                false,
                true,
                OptionAsAlt::One(Side::Right),
                false,
                20
            )
        );
        let invalid = "cursor-style = beam\ncursor-style-blink = maybe\n\
                       cursor-click-to-move = 0\n\
                       macos-option-as-alt = both\nmouse-hide-while-typing = 1\n\
                       scrollback-limit-lines = lots\n";
        assert_eq!(load(None, Some(invalid)), defaults);
        assert_eq!(
            load(
                Some("option-as-alt = false\n"),
                Some("scrollback-limit-lines = unlimited\n")
            ),
            (
                CursorShape::Block,
                false,
                true,
                OptionAsAlt::Both(false),
                false,
                usize::MAX
            )
        );
    }

    #[test]
    fn close_tab_focus_reads_ghostty_and_config_toml_replaces_it() {
        let focus = |config: Option<&str>, ghostty: Option<&str>| {
            let (_root, paths) = paths(config, ghostty);
            Config::load(&paths, Config::default()).0.close_tab_focus
        };
        let ghostty = Some("window-close-tab-focus = left\n");
        assert_eq!(focus(None, None), Side::Right);
        assert_eq!(focus(None, ghostty), Side::Left);
        let config = Some("window-close-tab-focus = \"right\"\n");
        assert_eq!(focus(config, ghostty), Side::Right);
        let invalid = Some("window-close-tab-focus = up\n");
        assert_eq!(focus(None, invalid), Side::Right);
    }

    #[test]
    fn undo_timeout_reads_ghostty_and_config_toml_replaces_it() {
        let timeout = |config: Option<&str>, ghostty: Option<&str>| {
            let (_root, paths) = paths(config, ghostty);
            Config::load(&paths, Config::default()).0.undo_timeout
        };
        let ghostty = Some("undo-timeout = 1m30s\n");
        assert_eq!(timeout(None, None), Duration::from_secs(5));
        assert_eq!(timeout(None, ghostty), Duration::from_secs(90));
        let off = Some("undo-timeout = \"0s\"\n");
        assert_eq!(timeout(off, ghostty), Duration::ZERO);
        let invalid = Some("undo-timeout = \"soon\"\n");
        assert_eq!(timeout(invalid, None), Duration::from_secs(5));
    }

    #[test]
    fn command_finish_reads_ghostty_and_config_toml_replaces_it() {
        let after = |config: Option<&str>, ghostty: Option<&str>| {
            let (_root, paths) = paths(config, ghostty);
            Config::load(&paths, Config::default())
                .0
                .command_finish_after
        };
        let seconds = |seconds| Some(Duration::from_secs(seconds));
        assert_eq!(after(None, None), None);
        assert_eq!(
            after(None, Some("notify-on-command-finish-after = 1m30s\n")),
            None
        );
        assert_eq!(
            after(None, Some("notify-on-command-finish = unfocused\n")),
            seconds(5)
        );
        assert_eq!(
            after(
                None,
                Some("notify-on-command-finish = always\nnotify-on-command-finish-after = 1m30s\n")
            ),
            seconds(90)
        );
        assert_eq!(
            after(None, Some("notify-on-command-finish = never\n")),
            None
        );
        assert_eq!(
            after(
                Some(
                    "notify-on-command-finish = \"always\"\nnotify-on-command-finish-after = \"500ms\"\n"
                ),
                Some("notify-on-command-finish = never\n")
            ),
            Some(Duration::from_millis(500))
        );
        assert_eq!(
            after(
                Some(
                    "notify-on-command-finish = \"unfocused\"\nnotify-on-command-finish-after = \"soon\"\n"
                ),
                None
            ),
            seconds(5)
        );
    }

    #[test]
    fn shaping_break_reads_ghostty_and_config_toml_replaces_it() {
        let breaks = |config: Option<&str>, ghostty: Option<&str>| {
            let (_root, paths) = paths(config, ghostty);
            Config::load(&paths, Config::default())
                .0
                .font
                .shaping_breaks_at_cursor
        };
        assert!(breaks(None, None));
        assert!(!breaks(None, Some("font-shaping-break = no-cursor\n")));
        assert!(breaks(
            None,
            Some("font-shaping-break = no-cursor,cursor\n")
        ));
        assert!(!breaks(
            None,
            Some("font-shaping-break = cursor\nfont-shaping-break = no-cursor\n")
        ));
        let off = "[font]\nshaping-break = [\"no-cursor\"]\n";
        assert!(!breaks(Some(off), None));
        assert!(!breaks(Some(off), Some("font-shaping-break = cursor\n")));
        assert!(breaks(
            Some("[font]\nshaping-break = []\n"),
            Some("font-shaping-break = no-cursor\n")
        ));
    }

    #[test]
    fn a_light_and_dark_theme_loads_both() {
        let (_root, paths) = paths(Some("theme = \"dark:dusk, light:dawn\"\n"), None);
        let themes = Config::load(&paths, Config::default()).0.themes;
        assert_eq!(
            themes.dark.foreground,
            Rgb {
                r: 0xee,
                g: 0xee,
                b: 0xee
            }
        );
        assert_eq!(
            themes.light.background,
            Rgb {
                r: 0xf0,
                g: 0xf0,
                b: 0xf0
            }
        );
    }

    #[test]
    fn a_half_that_does_not_load_takes_the_other_theme() {
        let (_root, paths) = paths(Some("theme = \"light:nope,dark:dusk\"\n"), None);
        let themes = Config::load(&paths, Config::default()).0.themes;
        assert_eq!(themes.light, themes.dark);
        assert_eq!(
            themes.dark.foreground,
            Rgb {
                r: 0xee,
                g: 0xee,
                b: 0xee
            }
        );
    }

    #[test]
    fn a_half_left_out_is_the_built_in_theme() {
        let (_root, paths) = paths(Some("theme = \"light:dawn\"\n"), None);
        let themes = Config::load(&paths, Config::default()).0.themes;
        assert_eq!(themes.dark, Theme::default());
        assert_ne!(themes.light, Theme::default());
    }

    #[test]
    fn theme_names_read_back() {
        let name = |name: &str| Some(name.to_owned());
        let split = |light, dark| ThemeNames::Split { light, dark };
        for (names, text) in [
            (ThemeNames::One(name("a")), "a"),
            (split(name("a"), name("b")), "light:a,dark:b"),
            (split(name("a"), name("a")), "light:a,dark:a"),
            (split(name("a"), None), "light:a"),
            (split(None, name("b")), "dark:b"),
        ] {
            assert_eq!(names.text().as_deref(), Some(text));
            assert_eq!(ThemeNames::parse(text), names);
        }
        assert_eq!(split(None, None).text(), None);
        assert_eq!(ThemeNames::parse(" a "), ThemeNames::One(name("a")));
    }

    #[test]
    fn installed_themes_are_listed_once_in_order() {
        let (_root, mut paths) = paths(None, None);
        let app = paths.dir.join("app-themes");
        std::fs::create_dir_all(app.join("folder")).unwrap();
        for name in ["dawn", "Aura", "zen", ".DS_Store"] {
            std::fs::write(app.join(name), "").unwrap();
        }
        paths.ghostty_themes = vec![app, PathBuf::from("/no/such/folder")];
        assert_eq!(theme_names(&paths), ["Aura", "dawn", "dusk", "zen"]);
    }

    #[test]
    fn a_single_theme_is_both() {
        let (_root, paths) = paths(Some("theme = \"dawn\"\n"), None);
        let themes = Config::load(&paths, Config::default()).0.themes;
        assert_eq!(themes.light, themes.dark);
        assert_eq!(
            themes.light.background,
            Rgb {
                r: 0xf0,
                g: 0xf0,
                b: 0xf0
            }
        );
    }

    #[test]
    fn a_broken_config_falls_back_to_the_defaults() {
        let (_root, paths) = paths(Some("shel = 1"), None);
        assert_eq!(Config::load(&paths, Config::default()).0, Config::default());
    }

    #[test]
    fn reload_refuses_a_broken_config_rather_than_fall_back() {
        let (_root, broken) = paths(Some("shel = 1"), None);
        assert!(Config::reload(&broken, Config::default()).is_err());
        let (_root, good) = paths(Some("shell = \"/bin/zsh\"\n"), None);
        assert_eq!(
            Config::reload(&good, Config::default()).unwrap().shell,
            PathBuf::from("/bin/zsh")
        );
    }
}

#[cfg(test)]
mod schema_tests {
    use super::*;

    fn dir_paths() -> (tempfile::TempDir, Paths) {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        (root, paths)
    }

    fn run(paths: &Paths, args: &[&str]) -> Result<String> {
        match args {
            ["init"] => {
                init(paths)?;
                Ok(String::new())
            }
            ["migrate"] => {
                migrate(paths)?;
                Ok(String::new())
            }
            ["schema"] => Ok(schema()),
            _ => bail!("unexpected args: {args:?}"),
        }
    }

    fn read(paths: &Paths, name: &str) -> String {
        std::fs::read_to_string(paths.dir.join(name)).unwrap()
    }

    #[test]
    fn committed_schema_is_up_to_date() {
        let committed = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../schema/config.schema.json"
        ))
        .unwrap_or_default();
        assert!(
            committed == schema(),
            "schema/config.schema.json is out of date; run `cargo run -- config schema > schema/config.schema.json`"
        );
    }

    #[test]
    fn schema_denies_unknown_keys_and_uses_renamed_keys() {
        let schema: serde_json::Value = serde_json::from_str(&schema()).unwrap();
        assert_eq!(schema["additionalProperties"], false);
        assert!(schema["properties"]["jump-command"].is_object());
        let font = &schema["$defs"]["FontFile"];
        assert_eq!(font["additionalProperties"], false);
        assert!(font["properties"]["symbols-family"].is_object());
    }

    #[test]
    fn the_docs_describe_every_setting() {
        let page = include_str!("../../../docs/configuration.md");
        let schema: serde_json::Value = serde_json::from_str(&schema()).unwrap();
        let tables = schema["$defs"]
            .as_object()
            .into_iter()
            .flat_map(|defs| defs.values());
        let missing: Vec<&String> = std::iter::once(&schema)
            .chain(tables)
            .filter_map(|table| table["properties"].as_object())
            .flat_map(|properties| properties.keys())
            .filter(|key| {
                !page
                    .lines()
                    .any(|line| line.starts_with(&format!("| `{key}` |")))
            })
            .collect();
        assert!(
            missing.is_empty(),
            "docs/configuration.md has no table row for {missing:?}"
        );
    }

    #[test]
    fn init_writes_the_config_with_the_schema_line_and_the_schema_file() {
        let (_root, paths) = dir_paths();
        run(&paths, &["init"]).unwrap();
        assert!(read(&paths, "config.toml").starts_with("#:schema ./config.schema.json\n"));
        assert_eq!(read(&paths, "config.schema.json"), schema());
    }

    #[test]
    fn init_refuses_to_overwrite_a_config() {
        let (_root, paths) = dir_paths();
        std::fs::create_dir_all(&paths.dir).unwrap();
        std::fs::write(paths.dir.join("config.toml"), "mine").unwrap();
        assert!(run(&paths, &["init"]).is_err());
        assert_eq!(read(&paths, "config.toml"), "mine");
    }

    #[test]
    fn init_output_loads_as_the_defaults() {
        let (_root, paths) = dir_paths();
        run(&paths, &["init"]).unwrap();
        toml::from_str::<File>(&read(&paths, "config.toml")).unwrap();
        assert_eq!(Config::load(&paths, Config::default()).0, Config::default());
    }

    #[test]
    fn init_output_keeps_the_ghostty_fallbacks() {
        let (_root, paths) = dir_paths();
        std::fs::create_dir_all(&paths.ghostty_dir).unwrap();
        std::fs::write(
            paths.ghostty_dir.join("config"),
            "font-family = Iosevka\nfont-size = 14\n",
        )
        .unwrap();
        let without_config = Config::load(&paths, Config::default()).0;
        run(&paths, &["init"]).unwrap();
        assert_eq!(Config::load(&paths, Config::default()).0, without_config);
        assert_eq!(without_config.font.family, "Iosevka");
    }

    #[test]
    fn migrate_adds_the_line_and_keeps_comments_and_order() {
        let (_root, paths) = dir_paths();
        std::fs::create_dir_all(&paths.dir).unwrap();
        let original = "# mine\nshell = \"/bin/zsh\"  # sh\n\n[font]\nsize = 12\n";
        std::fs::write(paths.dir.join("config.toml"), original).unwrap();
        run(&paths, &["migrate"]).unwrap();
        assert_eq!(
            read(&paths, "config.toml"),
            format!("#:schema ./config.schema.json\n{original}")
        );
        assert!(paths.dir.join("config.schema.json").is_file());
    }

    #[test]
    fn migrate_replaces_a_stale_schema_line_and_is_idempotent() {
        let (_root, paths) = dir_paths();
        std::fs::create_dir_all(&paths.dir).unwrap();
        std::fs::write(
            paths.dir.join("config.toml"),
            "#:schema https://example.com/old.json\nshell = \"/bin/zsh\"\n",
        )
        .unwrap();
        run(&paths, &["migrate"]).unwrap();
        let once = read(&paths, "config.toml");
        assert_eq!(
            once,
            "#:schema ./config.schema.json\nshell = \"/bin/zsh\"\n"
        );
        run(&paths, &["migrate"]).unwrap();
        assert_eq!(read(&paths, "config.toml"), once);
    }

    #[test]
    fn schema_prints_the_schema() {
        let (_root, paths) = dir_paths();
        assert_eq!(run(&paths, &["schema"]).unwrap(), schema());
    }

    #[test]
    fn replace_file_uses_a_unique_temp_file_and_cleans_up_on_failure() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("config.toml");
        let unrelated_tmp = root.path().join("config.toml.tmp");
        std::fs::write(&target, "old").unwrap();
        std::fs::write(&unrelated_tmp, "keep me").unwrap();

        replace_file(&target, "new").unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(&unrelated_tmp).unwrap(), "keep me");

        let directory_target = root.path().join("subdir");
        std::fs::create_dir(&directory_target).unwrap();
        assert!(replace_file(&directory_target, "data").is_err());
        let entries: Vec<_> = std::fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 3, "unexpected leftover files: {entries:?}");
    }

    #[test]
    fn replace_file_preserves_symlinks_and_permissions() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real.toml");
        let link = root.path().join("config.toml");
        std::fs::write(&real, "old").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        replace_file(&link, "new").unwrap();
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "new");
        let mode = real.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
