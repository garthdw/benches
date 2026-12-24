use std::fmt;

use anyhow::{Result, bail, ensure};
use rune::{Chord, ChordKey, ChordMod, Key, KeyEvent, KeyPlatform, Mods, Tx};

use crate::app::{State, run_command};
use crate::palette::run_plugin_command;
use crate::plugins;
use crate::reorder::List;
use crate::workspace::Workspace;
use benches_core::config::Config;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    NewShell,
    ToggleGit,
    OpenProject,
    ChangeFolder,
    MoveTabToNewWindow,
    MoveToNewWindow,
    MoveToMainWindow,
    MergeIntoMain,
    Palette,
    Find,
    ToggleSidebar,
    ToggleDrawer,
    FocusPanel,
    ToggleSecureInput,
    CloseTab,
    ReopenTab,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    PrevTab,
    NextTab,
    PrevPrompt,
    NextPrompt,
    ScrollPageUp,
    ScrollPageDown,
    ScrollToTop,
    ScrollToBottom,
    Clear,
    SelectAll,
    SelectLastOutput,
    Settings,
    ReloadConfig,
}

/// A shortcut's chord on macOS and on Linux. Ctrl is `mod` on Linux and programs in the
/// terminal need its plain chords, so app shortcuts there add Shift, as Ghostty's and GNOME
/// Terminal's do.
#[derive(Clone, Copy, Debug)]
pub struct Keys {
    mac: &'static str,
    linux: &'static str,
}

const fn keys(mac: &'static str, linux: &'static str) -> Keys {
    Keys { mac, linux }
}

impl Keys {
    pub const fn on(self, platform: KeyPlatform) -> &'static str {
        match platform {
            KeyPlatform::Mac => self.mac,
            KeyPlatform::Windows | KeyPlatform::Linux => self.linux,
        }
    }

    pub const fn here(self) -> &'static str {
        self.on(KeyPlatform::current())
    }
}

pub const COPY: Keys = keys("mod+c", "ctrl+shift+c");
pub const PASTE: Keys = keys("mod+v", "ctrl+shift+v");
/// Followed by a digit. Tabs follow GNOME Terminal and Ghostty on Linux.
pub(crate) const TAB_DIGIT: Keys = keys("mod+", "alt+");
pub(crate) const PROJECT_DIGIT: Keys = keys("ctrl+", "ctrl+shift+");

pub struct CommandSpec {
    pub command: Command,
    pub label: &'static str,
    pub keys: Option<Keys>,
    /// Listed in the palette before anything is typed.
    pub default: bool,
    /// Does what people expect of its shortcut in any app, so the shortcut popup leaves it out.
    pub familiar: bool,
    /// Offered for this workspace and config, in a torn-off window or not.
    pub enabled: fn(&Workspace, &Config, bool) -> bool,
}

const fn spec(command: Command, label: &'static str, keys: Option<Keys>) -> CommandSpec {
    CommandSpec {
        command,
        label,
        keys,
        default: false,
        familiar: false,
        enabled: |_, _, _| true,
    }
}

const fn default(mut spec: CommandSpec) -> CommandSpec {
    spec.default = true;
    spec
}

const fn familiar(mut spec: CommandSpec) -> CommandSpec {
    spec.familiar = true;
    spec
}

/// Palette rows appear in this order, ahead of every dynamic action.
pub const COMMANDS: &[CommandSpec] = &[
    familiar(default(spec(
        Command::NewShell,
        "New shell tab",
        Some(keys("mod+t", "ctrl+shift+t")),
    ))),
    default(CommandSpec {
        enabled: |_, config, _| config.git_command().is_some(),
        ..spec(
            Command::ToggleGit,
            "Toggle git",
            Some(keys("mod+g", "ctrl+shift+g")),
        )
    }),
    default(spec(
        Command::OpenProject,
        "Open project…",
        Some(keys("mod+n", "ctrl+shift+n")),
    )),
    default(CommandSpec {
        enabled: |workspace, _, _| workspace.project().is_some(),
        ..spec(Command::ChangeFolder, "Change project folder…", None)
    }),
    CommandSpec {
        enabled: |workspace, _, _| workspace.can_move_tab(),
        ..spec(Command::MoveTabToNewWindow, "Move tab to new window", None)
    },
    default(CommandSpec {
        enabled: |workspace, _, _| workspace.projects.len() > 1,
        ..spec(Command::MoveToNewWindow, "Move project to new window", None)
    }),
    default(CommandSpec {
        enabled: |workspace, _, torn_off| torn_off && workspace.project().is_some(),
        ..spec(
            Command::MoveToMainWindow,
            "Move project to main window",
            None,
        )
    }),
    default(CommandSpec {
        enabled: |_, _, torn_off| torn_off,
        ..spec(Command::MergeIntoMain, "Merge window into main", None)
    }),
    CommandSpec {
        enabled: |_, _, _| false,
        ..spec(
            Command::Palette,
            "Command centre",
            Some(keys("mod+p", "ctrl+shift+p")),
        )
    },
    familiar(spec(
        Command::Find,
        "Find in scrollback",
        Some(keys("mod+f", "ctrl+shift+f")),
    )),
    spec(
        Command::ToggleSidebar,
        "Toggle sidebar",
        Some(keys("mod+b", "ctrl+shift+b")),
    ),
    spec(
        Command::ToggleDrawer,
        "Toggle drawer",
        Some(keys("mod+j", "ctrl+shift+j")),
    ),
    CommandSpec {
        enabled: |workspace, _, _| {
            (workspace.project()).is_some_and(|project| !project.dock.is_empty())
        },
        ..spec(
            Command::FocusPanel,
            "Focus panel",
            Some(keys("mod+l", "ctrl+shift+l")),
        )
    },
    CommandSpec {
        enabled: |_, _, _| benches_platform::SECURE_INPUT_SUPPORTED,
        ..spec(
            Command::ToggleSecureInput,
            "Toggle secure keyboard entry",
            None,
        )
    },
    familiar(spec(
        Command::CloseTab,
        "Close tab",
        Some(keys("mod+w", "ctrl+shift+w")),
    )),
    CommandSpec {
        enabled: |workspace, _, _| workspace.can_reopen_tab(),
        ..spec(
            Command::ReopenTab,
            "Reopen closed tab",
            Some(keys("mod+shift+t", "ctrl+shift+z")),
        )
    },
    familiar(spec(
        Command::ZoomIn,
        "Zoom in",
        Some(keys("mod+=", "ctrl+shift+=")),
    )),
    familiar(spec(
        Command::ZoomOut,
        "Zoom out",
        Some(keys("mod+-", "ctrl+shift+-")),
    )),
    familiar(spec(
        Command::ZoomReset,
        "Reset zoom",
        Some(keys("mod+0", "ctrl+shift+0")),
    )),
    spec(
        Command::PrevTab,
        "Previous tab",
        Some(keys("mod+shift+[", "ctrl+pageup")),
    ),
    spec(
        Command::NextTab,
        "Next tab",
        Some(keys("mod+shift+]", "ctrl+pagedown")),
    ),
    spec(
        Command::PrevPrompt,
        "Jump to previous prompt",
        Some(keys("mod+up", "ctrl+shift+up")),
    ),
    spec(
        Command::NextPrompt,
        "Jump to next prompt",
        Some(keys("mod+down", "ctrl+shift+down")),
    ),
    familiar(spec(
        Command::ScrollPageUp,
        "Scroll up a page",
        Some(keys("mod+pageup", "ctrl+shift+pageup")),
    )),
    familiar(spec(
        Command::ScrollPageDown,
        "Scroll down a page",
        Some(keys("mod+pagedown", "ctrl+shift+pagedown")),
    )),
    familiar(spec(
        Command::ScrollToTop,
        "Scroll to top",
        Some(keys("mod+home", "ctrl+shift+home")),
    )),
    familiar(spec(
        Command::ScrollToBottom,
        "Scroll to bottom",
        Some(keys("mod+end", "ctrl+shift+end")),
    )),
    spec(
        Command::Clear,
        "Clear screen and scrollback",
        Some(keys("mod+k", "ctrl+shift+k")),
    ),
    familiar(spec(
        Command::SelectAll,
        "Select all",
        Some(keys("mod+a", "ctrl+shift+a")),
    )),
    spec(
        Command::SelectLastOutput,
        "Select last command output",
        None,
    ),
    spec(
        Command::Settings,
        "Settings…",
        Some(keys("mod+,", "ctrl+alt+,")),
    ),
    spec(
        Command::ReloadConfig,
        "Reload config",
        Some(keys("mod+shift+,", "ctrl+shift+,")),
    ),
];

/// `chord` as `platform` draws it, but with these keys' names, as few know their macOS symbols.
fn chord_label(chord: &Chord, platform: KeyPlatform) -> String {
    let label = chord.label_on(platform);
    let (symbol, name) = match chord.key() {
        ChordKey::PageUp => ("⇞", "Page Up"),
        ChordKey::PageDown => ("⇟", "Page Down"),
        ChordKey::Home => ("↖", "Home"),
        ChordKey::End => ("↘", "End"),
        _ => return label,
    };
    match label.strip_suffix(symbol) {
        Some(modifiers) => format!("{modifiers}{name}"),
        None => label,
    }
}

/// A chord as this platform draws it: `⇧⌘]` on macOS, `Ctrl+Shift+]` on Linux.
pub fn chord_hint(chord: &str) -> String {
    Chord::parse(chord)
        .map(|chord| chord_label(&chord, KeyPlatform::current()))
        .unwrap_or_default()
}

impl Command {
    /// The stable name that plugins and `[keys]` use.
    pub fn id(self) -> &'static str {
        match self {
            Command::NewShell => "new_shell",
            Command::ToggleGit => "toggle_git",
            Command::OpenProject => "open_project",
            Command::ChangeFolder => "change_folder",
            Command::MoveTabToNewWindow => "move_tab_to_new_window",
            Command::MoveToNewWindow => "move_to_new_window",
            Command::MoveToMainWindow => "move_to_main_window",
            Command::MergeIntoMain => "merge_into_main",
            Command::Palette => "palette",
            Command::Find => "find",
            Command::ToggleSidebar => "toggle_sidebar",
            Command::ToggleDrawer => "toggle_drawer",
            Command::FocusPanel => "focus_panel",
            Command::ToggleSecureInput => "toggle_secure_input",
            Command::CloseTab => "close_tab",
            Command::ReopenTab => "reopen_tab",
            Command::ZoomIn => "zoom_in",
            Command::ZoomOut => "zoom_out",
            Command::ZoomReset => "zoom_reset",
            Command::PrevTab => "prev_tab",
            Command::NextTab => "next_tab",
            Command::PrevPrompt => "prev_prompt",
            Command::NextPrompt => "next_prompt",
            Command::ScrollPageUp => "scroll_page_up",
            Command::ScrollPageDown => "scroll_page_down",
            Command::ScrollToTop => "scroll_to_top",
            Command::ScrollToBottom => "scroll_to_bottom",
            Command::Clear => "clear",
            Command::SelectAll => "select_all",
            Command::SelectLastOutput => "select_last_output",
            Command::Settings => "settings",
            Command::ReloadConfig => "reload_config",
        }
    }

    pub fn from_id(id: &str) -> Option<&'static CommandSpec> {
        COMMANDS.iter().find(|spec| spec.command.id() == id)
    }

    fn find_spec(self) -> Option<&'static CommandSpec> {
        COMMANDS.iter().find(|spec| spec.command == self)
    }

    pub fn label(self) -> &'static str {
        self.find_spec().map_or("", |spec| spec.label)
    }

    /// The shortcut `[keys]` gives the command, else its default, unless `[keys]` gives that to
    /// another command.
    pub fn chord(self, config: &Config) -> Option<Chord> {
        let configured = |text: &String| Chord::parse(text).ok();
        if let Some(text) = config.keys.get(self.id()) {
            return configured(text);
        }
        let keys = self.find_spec()?.keys?;
        let default = Chord::parse(keys.here()).ok()?;
        let taken = (config.keys.values().filter_map(configured))
            .any(|chord| chord.same_keys(&default, KeyPlatform::current()));
        (!taken).then_some(default)
    }

    pub fn hint(self, config: &Config) -> Option<String> {
        self.chord(config)
            .map(|chord| chord_label(&chord, KeyPlatform::current()))
    }
}

/// Whether a `[keys]` id is a plugin's command, as `plugin:command`.
pub(crate) fn is_plugin_command(id: &str) -> bool {
    id.contains(':')
}

/// The shortcut `[keys]` gives the plugin command `id`, as `chord_hint` draws it.
pub(crate) fn plugin_command_hint(config: &Config, id: &str) -> Option<String> {
    (config.keys.get(id))
        .map(|chord| chord_hint(chord))
        .filter(|hint| !hint.is_empty())
}

/// Why `[keys]` can't give a command its chord.
#[derive(Debug)]
pub(crate) enum KeyError {
    /// Both commands have `chord`.
    Clash {
        chord: String,
        ids: [String; 2],
    },
    Refused {
        id: String,
        reason: String,
    },
}

impl std::error::Error for KeyError {}

impl fmt::Display for KeyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Clash {
                chord,
                ids: [first, second],
            } => write!(formatter, "[keys] {second}: {chord} already runs {first}"),
            Self::Refused { id, reason } => write!(formatter, "[keys] {id}: {reason}"),
        }
    }
}

/// Checks `[keys]`: that it names commands, and that their chords can be pressed and clash
/// neither with each other nor with the shortcuts that aren't commands'. A plugin's command goes
/// unchecked, as its plugin may not be installed here.
pub(crate) fn check_keys(config: &Config) -> Result<()> {
    let digits = [
        (TAB_DIGIT, "selects a tab"),
        (PROJECT_DIGIT, "selects a project"),
    ]
    .into_iter()
    .flat_map(|(prefix, does)| {
        (1..=9).map(move |digit| (format!("{}{digit}", prefix.here()), does))
    });
    let fixed = [(COPY, "copies"), (PASTE, "pastes")]
        .into_iter()
        .map(|(keys, does)| (keys.here().to_owned(), does));
    let fixed = fixed
        .chain(digits)
        .map(|(chord, does)| Ok((Chord::parse(&chord)?, does)))
        .collect::<Result<Vec<_>>>()?;
    let mut bound: Vec<(Chord, &str)> = Vec::new();
    let platform = KeyPlatform::current();
    for (id, text) in &config.keys {
        ensure!(
            Command::from_id(id).is_some() || is_plugin_command(id),
            "[keys] names no command “{id}”"
        );
        if text.is_empty() {
            continue;
        }
        let refused = |reason: String| KeyError::Refused {
            id: id.clone(),
            reason,
        };
        let chord = Chord::parse(text).map_err(|error| refused(error.to_string()))?;
        ensure!(
            [
                ChordMod::Primary,
                ChordMod::Ctrl,
                ChordMod::Alt,
                ChordMod::Super
            ]
            .iter()
            .any(|modifier| chord.has(*modifier)),
            refused(format!(
                "{text} needs mod, ctrl, alt or super, as programs take the key alone"
            ))
        );
        let same = |other: &Chord| other.same_keys(&chord, platform);
        if let Some((_, does)) = fixed.iter().find(|(other, _)| same(other)) {
            bail!(refused(format!(
                "{} already {does}",
                chord_label(&chord, KeyPlatform::current())
            )));
        }
        if let Some((_, other)) = bound.iter().find(|(other, _)| same(other)) {
            bail!(KeyError::Clash {
                chord: chord_label(&chord, KeyPlatform::current()),
                ids: [(*other).to_owned(), id.clone()],
            });
        }
        bound.push((chord, id));
    }
    Ok(())
}

/// The list a digit would pick from while exactly `mods` are held.
pub(crate) fn digit_list(mods: Mods) -> Option<List> {
    let digit = KeyEvent {
        key: Key::Text("1".to_owned()),
        mods,
    };
    [(TAB_DIGIT, List::Tabs), (PROJECT_DIGIT, List::Projects)]
        .into_iter()
        .find(|(prefix, _)| {
            Chord::parse(&format!("{}1", prefix.here())).is_ok_and(|chord| chord.matches(&digit))
        })
        .map(|(_, list)| list)
}

/// Whether exactly the modifiers of `chord` are held.
fn holds_modifiers(chord: &Chord, mods: Mods) -> bool {
    let platform = KeyPlatform::current();
    // In the order of `mods_on`.
    let held = if platform == KeyPlatform::Mac {
        [
            (ChordMod::Ctrl, mods.ctrl),
            (ChordMod::Alt, mods.alt),
            (ChordMod::Shift, mods.shift),
            (ChordMod::Primary, mods.cmd),
        ]
    } else {
        [
            (ChordMod::Primary, mods.ctrl),
            (ChordMod::Alt, mods.alt),
            (ChordMod::Shift, mods.shift),
            (ChordMod::Super, mods.logo),
        ]
    };
    let held = held.into_iter().filter(|(_, held)| *held);
    chord
        .mods_on(platform)
        .into_iter()
        .eq(held.map(|(modifier, _)| modifier))
}

/// A shortcut as the popup lists it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ShortcutHint {
    pub(crate) chord: String,
    pub(crate) label: String,
}

/// The shortcuts one more key would press while exactly `mods` are held, of the commands
/// offered here. Familiar commands are left out unless `[keys]` gives them their shortcut.
pub(crate) fn shortcut_hints(state: &State, mods: Mods) -> Vec<ShortcutHint> {
    let config = &state.config;
    if !config.shortcut_popup || (!mods.ctrl && !mods.cmd && !mods.alt && !mods.logo) {
        return Vec::new();
    }
    let hint = |chord: Chord, label: String| {
        holds_modifiers(&chord, mods).then(|| ShortcutHint {
            chord: chord_label(&chord, KeyPlatform::current()),
            label,
        })
    };
    let commands = COMMANDS
        .iter()
        .filter(|spec| !spec.familiar || config.keys.contains_key(spec.command.id()))
        .filter(|spec| {
            // The palette is never enabled, which only keeps it out of its own rows.
            spec.command == Command::Palette
                || (spec.enabled)(&state.workspace, config, state.is_torn_off())
        })
        .filter_map(|spec| hint(spec.command.chord(config)?, spec.label.to_owned()));
    let mut hints: Vec<_> = commands.collect();
    if config.keys.keys().any(|id| is_plugin_command(id)) {
        let offered = plugins::command_actions(&state.fleet.plugins(), state.here());
        hints.extend(offered.into_iter().filter_map(|(id, action)| {
            let chord = Chord::parse(config.keys.get(&id)?).ok()?;
            hint(chord, action.label(&config.working_directory))
        }));
    }
    hints
}

/// Workspace shortcuts. These keys never reach the terminal.
pub fn shortcut(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    let mods = event.mods;
    if !matches!(event.key, Key::Command(_)) && !mods.ctrl && !mods.cmd && !mods.alt && !mods.logo {
        return false;
    }
    let pressed = |binding: &str| pressed(binding, event, tx);
    let digit =
        |prefix: Keys| (1..=9usize).find(|digit| pressed(&format!("{}{digit}", prefix.here())));
    if let Some(spec) = COMMANDS.iter().find(|spec| {
        (spec.command.chord(&state.config)).is_some_and(|chord| chord.matches_tx(event, tx))
    }) {
        run_command(state, spec.command, tx);
    } else if let Some(digit) = digit(PROJECT_DIGIT) {
        let last = state.workspace.projects.len().saturating_sub(1);
        state.workspace.select_project((digit - 1).min(last));
    } else if let Some(digit) = digit(TAB_DIGIT) {
        if let Some(project) = state.workspace.project() {
            let last = project.tabs.len().saturating_sub(1);
            state.workspace.select_tab((digit - 1).min(last));
        }
    } else {
        let bound = (state.config.keys.iter())
            .find(|(id, chord)| is_plugin_command(id) && pressed(chord))
            .map(|(id, _)| id.clone());
        return bound.is_some_and(|id| run_plugin_command(state, &id, tx));
    }
    true
}

/// `shortcut` for the text a focused field's editor would type, from the field's key handler,
/// which runs first. Off macOS an Alt chord, such as the Alt+digit tab chords, isn't a command
/// chord, so it arrives as text. Other keys are left to the field before `on_key`.
pub fn field_shortcut(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    matches!(event.key, Key::Text(_)) && shortcut(state, event, tx)
}

pub fn pressed(binding: &str, event: &KeyEvent, tx: &Tx) -> bool {
    Chord::parse(binding).is_ok_and(|chord| chord.matches_tx(event, tx))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLATFORMS: [KeyPlatform; 2] = [KeyPlatform::Mac, KeyPlatform::Linux];

    /// Every app chord on `platform`, digit chords included.
    fn chords(platform: KeyPlatform) -> Vec<Chord> {
        let digits = [TAB_DIGIT, PROJECT_DIGIT]
            .into_iter()
            .flat_map(|prefix| (1..=9).map(move |digit| format!("{}{digit}", prefix.on(platform))));
        COMMANDS
            .iter()
            .filter_map(|spec| spec.keys)
            .chain([COPY, PASTE])
            .map(|keys| keys.on(platform).to_owned())
            .chain(digits)
            .map(|chord| Chord::parse(&chord).unwrap())
            .collect()
    }

    #[test]
    fn hints_use_the_platforms_glyphs_or_words() {
        let hint = |chord, platform| chord_label(&Chord::parse(chord).unwrap(), platform);
        assert_eq!(hint("mod+t", KeyPlatform::Mac), "⌘T");
        assert_eq!(hint("mod+shift+]", KeyPlatform::Mac), "⇧⌘]");
        assert_eq!(hint("alt+shift+mod+x", KeyPlatform::Mac), "⌥⇧⌘X");
        assert_eq!(hint("mod+up", KeyPlatform::Mac), "⌘↑");
        assert_eq!(hint("mod+pageup", KeyPlatform::Mac), "⌘Page Up");
        assert_eq!(hint("shift+mod+end", KeyPlatform::Mac), "⇧⌘End");
        assert_eq!(hint("ctrl+shift+t", KeyPlatform::Linux), "Ctrl+Shift+T");
        assert_eq!(hint("ctrl+pageup", KeyPlatform::Linux), "Ctrl+Page Up");
        let new_shell = Command::NewShell.find_spec().unwrap().keys.unwrap().here();
        assert_eq!(
            Command::NewShell.hint(&Config::default()).unwrap(),
            hint(new_shell, KeyPlatform::current())
        );
    }

    #[test]
    fn chords_are_unique_on_each_platform() {
        for platform in PLATFORMS {
            let chords = chords(platform);
            for (index, chord) in chords.iter().enumerate() {
                let clash = chords[index + 1..]
                    .iter()
                    .find(|other| chord.same_keys(other, platform));
                assert_eq!(clash, None, "{chord} on {platform:?}");
            }
        }
    }

    #[test]
    fn every_command_is_found_by_its_own_id() {
        for spec in COMMANDS {
            let id = spec.command.id();
            assert!(
                id.chars()
                    .all(|char| char.is_ascii_lowercase() || char == '_')
            );
            let found = Command::from_id(id).map(|found| found.command);
            assert_eq!(found, Some(spec.command), "{id}");
        }
        assert!(Command::from_id("nothing").is_none());
    }

    fn with_keys(keys: &[(&str, &str)]) -> Config {
        let keys = keys.iter();
        Config {
            keys: keys
                .map(|(id, chord)| ((*id).to_owned(), (*chord).to_owned()))
                .collect(),
            ..crate::app::default_config()
        }
    }

    #[test]
    fn a_configured_chord_replaces_a_commands_default() {
        let mut state = crate::test_support::workspace_state();
        let default = Command::ToggleSidebar.chord(&state.config).unwrap();
        state.config = with_keys(&[("toggle_sidebar", "mod+alt+y")]);
        let mut press = |chord: &str| {
            let event = crate::test_support::chord_event(chord);
            shortcut(&mut state, &event, &mut Tx::default())
        };
        assert!(!press(&default.to_string()));
        assert!(press("mod+alt+y"));
        assert!(state.sidebar_hidden);
    }

    #[test]
    fn a_configured_chord_is_taken_from_the_command_that_has_it() {
        let drawer = Command::ToggleDrawer.chord(&Config::default()).unwrap();
        let config = with_keys(&[("toggle_sidebar", &drawer.to_string())]);
        check_keys(&config).unwrap();
        assert_eq!(Command::ToggleSidebar.chord(&config), Some(drawer));
        assert_eq!(Command::ToggleDrawer.chord(&config), None);
    }

    #[test]
    fn hints_list_the_configured_shortcuts_of_exactly_the_modifiers_held() {
        let mut state = State::default();
        state.config.keys = [
            ("toggle_git".to_owned(), "mod+alt+shift+y".to_owned()),
            ("toggle_drawer".to_owned(), String::new()),
            ("zoom_in".to_owned(), "mod+alt+shift+z".to_owned()),
        ]
        .into();
        let labels = |chord| -> Vec<String> {
            shortcut_hints(&state, crate::test_support::chord_event(chord).mods)
                .into_iter()
                .map(|hint| hint.label)
                .collect()
        };
        assert_eq!(labels("mod+alt+shift+y"), ["Toggle git", "Zoom in"]);
        let default = labels(COPY.here());
        assert!(default.contains(&"Command centre".to_owned()));
        assert!(!default.contains(&"Toggle git".to_owned()));
        assert!(!default.contains(&"Toggle drawer".to_owned()));
        assert!(!default.contains(&"Zoom out".to_owned()), "familiar");
        assert!(shortcut_hints(&state, Mods::default()).is_empty());

        state.config.shortcut_popup = false;
        let held = crate::test_support::chord_event(COPY.here()).mods;
        assert!(shortcut_hints(&state, held).is_empty());
    }

    #[test]
    fn a_blank_chord_takes_the_shortcut_away() {
        let config = with_keys(&[("toggle_drawer", "")]);
        check_keys(&config).unwrap();
        assert_eq!(Command::ToggleDrawer.hint(&config), None);
    }

    #[test]
    fn keys_that_cannot_work_are_refused() {
        let copy = COPY.here();
        let digit = format!("{}3", TAB_DIGIT.here());
        for (keys, error) in [
            (
                &[("toggle_drawr", "mod+y")][..],
                "no command “toggle_drawr”",
            ),
            (&[("find", "mod+nope")], "invalid key chord: mod+nope"),
            (&[("stub:list", "y")], "needs mod"),
            (
                &[("find", "mod+alt+y"), ("stub:list", "mod+alt+y")],
                "already runs find",
            ),
            (&[("find", "y")], "needs mod"),
            (&[("find", "shift+y")], "needs mod"),
            (&[("find", copy)], "already copies"),
            (&[("find", &digit)], "already selects a tab"),
            (
                &[("find", "mod+alt+y"), ("new_shell", "alt+mod+y")],
                "already runs find",
            ),
        ] {
            let refused = format!("{:#}", check_keys(&with_keys(keys)).unwrap_err());
            assert!(refused.contains(error), "{keys:?}: {refused}");
        }
    }

    #[test]
    fn plain_ctrl_keys_reach_the_terminal_on_linux() {
        let ctrl = Chord::parse("ctrl+c").unwrap();
        for chord in chords(KeyPlatform::Linux) {
            let typed_with_ctrl = matches!(chord.key(), ChordKey::Char(_))
                && chord.mods_on(KeyPlatform::Linux) == ctrl.mods_on(KeyPlatform::Linux);
            assert!(!typed_with_ctrl, "{chord} takes a control key");
        }
    }

    #[test]
    fn the_docs_list_every_command_id() {
        let page = include_str!("../docs/keyboard-shortcuts.md");
        let missing: Vec<String> = COMMANDS
            .iter()
            .map(|spec| format!("| `{}` | {} |", spec.command.id(), spec.label))
            .filter(|row| !page.lines().any(|line| line == row))
            .collect();
        assert!(
            missing.is_empty(),
            "docs/keyboard-shortcuts.md lacks these rows:\n{}",
            missing.join("\n")
        );
    }

    #[test]
    fn the_docs_list_every_shortcut_on_both_platforms() {
        let page = include_str!("../docs/keyboard-shortcuts.md");
        let label =
            |keys: Keys, platform| chord_label(&Chord::parse(keys.on(platform)).unwrap(), platform);
        let missing: Vec<String> = COMMANDS
            .iter()
            .filter_map(|spec| {
                let keys = spec.keys?;
                let row = format!(
                    "| {} | `{}` | `{}` |",
                    spec.label,
                    label(keys, KeyPlatform::Mac),
                    label(keys, KeyPlatform::Linux)
                );
                (!page.lines().any(|line| line == row)).then_some(row)
            })
            .collect();
        assert!(
            missing.is_empty(),
            "docs/keyboard-shortcuts.md lacks these rows:\n{}",
            missing.join("\n")
        );
    }
}
