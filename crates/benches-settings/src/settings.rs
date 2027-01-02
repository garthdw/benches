//! The settings window. It shows what the user's files give, and writes each change to
//! config.toml, which every window then takes.

mod about;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use benches_core::grid::Rgb;
use rune::{
    Align, App, AppSpec, Chord, ChordKey, ChordMod, Color, ColorScheme, Cx, El, Key, KeyEvent,
    KeyPlatform, Mods, ScrollSpec, TextEdit, Tx, WakeKey, col, el, row, spacer, text, tok,
};
use rune_kit::{
    Combobox, ComboboxEvent, ComboboxOption, ComboboxState, Kit, NumberField, NumberFieldState,
    PaletteSeed, Select, SelectAppearance, SelectOption, Switch, TextInput,
};

use benches_core::LogErr;
use benches_core::config::{self, Change, Config, Origin, Paths, ThemeNames, Written};
use benches_core::plugins::{self, Plugin};
use benches_model::config::load_config;
use benches_model::contributions::{command_id, plugin_dirs};
use benches_model::fleet::{Fleet, WindowId};
use benches_model::keymap::{COMMANDS, Command, KeyError, check_keys, plugin_command_hint};
use benches_platform::Link;
use benches_plugin::{SettingContribution, SettingKind};
use benches_widgets::ui::{chrome_theme, danger, match_color_scheme, pill};

const SIZE: (f32, f32) = (820.0, 600.0);
const SIDEBAR_WIDTH: f32 = 190.0;
const CONTROL_WIDTH: f32 = 230.0;
const SHORTCUT_WIDTH: f32 = 150.0;
/// How long a number stays as it is before it is saved, so that several steps save once.
const NUMBER_PAUSE: Duration = Duration::from_millis(500);
const SAVE_NUMBER: WakeKey = WakeKey::new(1);
/// The id of the switch between one theme and two.
const SPLIT_THEMES: &str = "split-themes";

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Page {
    #[default]
    General,
    Appearance,
    Terminal,
    Keybinds,
    /// A plugin's, by its index in `Settings::plugins`.
    Plugin(usize),
    About,
}

#[derive(Clone, Debug, PartialEq)]
enum Kind {
    Toggle,
    /// Each value the file takes, with its label.
    Choice(Vec<(String, String)>),
    Text,
    Number(Number),
    /// The name of a font family.
    Font,
    Theme,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Number {
    /// Infinite where nothing bounds it.
    min: f64,
    max: f64,
    /// What the buttons and arrow keys change it by.
    step: f64,
    whole: bool,
}

/// The system appearance that a theme is picked for.
#[derive(Clone, Copy, Debug)]
enum Appearance {
    Any,
    Light,
    Dark,
}

impl Appearance {
    fn id(self) -> &'static str {
        match self {
            Self::Any => "theme",
            Self::Light => "theme-light",
            Self::Dark => "theme-dark",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Setting {
    /// The table it's in, empty for the top level.
    path: Vec<String>,
    key: String,
    title: String,
    description: String,
    kind: Kind,
    /// Whether the file takes a list, which is typed with commas.
    list: bool,
    /// What applies when no file gives a value: as the file would have it, or said in words.
    default: String,
    /// What the plugin's manifest says of it, for a plugin's.
    declared: Option<SettingContribution>,
}

fn choice(values: &[(&str, &str)]) -> Kind {
    let owned = |(value, label): &(&str, &str)| ((*value).to_owned(), (*label).to_owned());
    Kind::Choice(values.iter().map(owned).collect())
}

fn access() -> Kind {
    choice(&[("allow", "Allow"), ("ask", "Ask"), ("deny", "Deny")])
}

fn setting(key: &str, title: &str, description: &str, kind: Kind) -> Setting {
    Setting {
        path: Vec::new(),
        key: key.to_owned(),
        title: title.to_owned(),
        description: description.to_owned(),
        kind,
        list: false,
        default: String::new(),
        declared: None,
    }
}

/// `text` with quotation marks for the backticks that manifests mark code with.
fn quoted(text: Option<&str>) -> String {
    let mut quoted = String::new();
    for (index, part) in text.unwrap_or_default().split('`').enumerate() {
        match index {
            0 => {}
            _ if index % 2 == 1 => quoted.push('“'),
            _ => quoted.push('”'),
        }
        quoted.push_str(part);
    }
    quoted
}

impl Setting {
    /// The setting that `plugin`'s manifest declares.
    fn declared(plugin: &str, declared: &SettingContribution) -> Self {
        let kind = match declared.kind {
            SettingKind::Bool => Kind::Toggle,
            SettingKind::String | SettingKind::List => Kind::Text,
            SettingKind::Integer => Kind::Number(Number {
                min: declared.min.map_or(f64::NEG_INFINITY, |min| min as f64),
                max: declared.max.map_or(f64::INFINITY, |max| max as f64),
                step: 1.0,
                whole: true,
            }),
            SettingKind::Choice => {
                let choices = declared.choices.iter();
                Kind::Choice(choices.map(|one| (one.clone(), one.clone())).collect())
            }
        };
        let default = toml::Value::try_from(&declared.default)
            .log_err("read a setting's default")
            .map_or_else(String::new, |value| config::plain(&value));
        Self {
            path: vec!["plugins".to_owned(), plugin.to_owned()],
            list: declared.kind == SettingKind::List,
            declared: Some(declared.clone()),
            default: if default.is_empty() {
                "None".to_owned()
            } else {
                default
            },
            ..setting(
                &declared.key,
                &declared.title,
                &quoted(declared.description.as_deref()),
                kind,
            )
        }
    }

    /// Names it in the window, where a plugin's may share its key with Benches' own.
    fn id(&self) -> String {
        [&self.path[..], std::slice::from_ref(&self.key)]
            .concat()
            .join(".")
    }

    /// Says what applies when no file gives a value.
    fn unset(self, default: &str) -> Self {
        Self {
            default: default.to_owned(),
            ..self
        }
    }

    fn font(self) -> Self {
        Self {
            path: vec!["font".to_owned()],
            ..self
        }
    }

    fn list(self) -> Self {
        Self { list: true, ..self }
    }

    /// What `text` is in the file.
    fn value(&self, text: &str) -> Result<toml::Value> {
        let value = self.parse(text)?;
        if let Some(declared) = &self.declared {
            let value = serde_json::to_value(&value).context("read the value")?;
            declared.check(&value).map_err(|problem| anyhow!(problem))?;
        }
        Ok(value)
    }

    fn parse(&self, text: &str) -> Result<toml::Value> {
        if self.list {
            let items = text
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty());
            return Ok(items.map(toml::Value::from).collect::<Vec<_>>().into());
        }
        Ok(match self.kind {
            Kind::Toggle => (text == "true").into(),
            // `option-as-alt` takes these beside its names. A plugin's choices are all text.
            Kind::Choice(_) if self.declared.is_none() && matches!(text, "true" | "false") => {
                (text == "true").into()
            }
            Kind::Choice(_) | Kind::Text | Kind::Font | Kind::Theme => text.into(),
            Kind::Number(_) => match text.trim().parse::<i64>() {
                Ok(whole) => whole.into(),
                Err(_) => (text.trim().parse::<f64>().ok())
                    .with_context(|| format!("{text} isn't a number"))?
                    .into(),
            },
        })
    }
}

struct Group {
    page: Page,
    title: String,
    settings: Vec<Setting>,
}

impl Group {
    /// The settings that the manifest of the plugin at `index` declares.
    fn declared(index: usize, name: &str, settings: &[SettingContribution]) -> Self {
        Self {
            page: Page::Plugin(index),
            title: "Settings".to_owned(),
            settings: (settings.iter())
                .map(|declared| Setting::declared(name, declared))
                .collect(),
        }
    }

    fn fields(self) -> impl Iterator<Item = Field> {
        (self.settings.into_iter()).map(move |setting| {
            let mut field = Field {
                page: self.page,
                group: self.title.clone(),
                input: match setting.kind {
                    Kind::Number(number) => Input::Number(number, Box::default()),
                    _ => Input::Text(Box::default()),
                },
                setting,
                written: None,
            };
            field.show(None);
            field
        })
    }
}

/// The settings of Benches itself.
fn own_settings() -> Vec<Group> {
    vec![
        Group {
            page: Page::General,
            title: "New tabs and projects".to_owned(),
            settings: vec![
                setting(
                    "shell",
                    "Shell",
                    "The shell new tabs run, as an absolute path.",
                    Kind::Text,
                )
                .unset("Your login shell"),
                setting(
                    "working-directory",
                    "Working directory",
                    "The folder new projects start in: a path, home or inherit.",
                    Kind::Text,
                )
                .unset("home"),
                setting(
                    "term-program",
                    "Terminal name",
                    "What programs see as TERM_PROGRAM. Many only turn on features for names they know.",
                    Kind::Text,
                ),
            ],
        },
        Group {
            page: Page::General,
            title: "Closing tabs".to_owned(),
            settings: vec![setting(
                "window-close-tab-focus",
                "After closing a tab, show",
                "Closing a split pane shows the rest of the split.",
                choice(&[
                    ("left", "The tab on its left"),
                    ("right", "The tab on its right"),
                ]),
            )],
        },
        Group {
            page: Page::General,
            title: "Commands".to_owned(),
            settings: vec![
                setting(
                    "editor-command",
                    "Editor",
                    "Opens a file clicked in the terminal, with {path} and {line} filled in.",
                    Kind::Text,
                )
                .unset("Show in the file manager"),
                setting(
                    "editor-in-tab",
                    "Open the editor in a tab",
                    "Terminal editors need this. Turn it off for an editor with its own window.",
                    Kind::Toggle,
                ),
                setting(
                    "git-command",
                    "Git overlay",
                    "Runs in the project's folder.",
                    Kind::Text,
                ),
                setting(
                    "jump-command",
                    "Jump command",
                    "Finds a folder for what you type in the command centre, such as zoxide query.",
                    Kind::Text,
                )
                .unset("None"),
            ],
        },
        Group {
            page: Page::Appearance,
            title: "Window".to_owned(),
            settings: vec![
                setting(
                    "theme",
                    "Theme",
                    "Colours the terminals and the window around them.",
                    Kind::Theme,
                )
                .unset("Built in"),
                setting(
                    "background-opacity",
                    "Background opacity",
                    "From 0 to 1. Backgrounds that programs set stay opaque.",
                    Kind::Number(Number {
                        min: 0.0,
                        max: 1.0,
                        step: 0.05,
                        whole: false,
                    }),
                ),
                setting(
                    "background-blur",
                    "Blur the background",
                    "Blurs what shows through a translucent window.",
                    Kind::Toggle,
                ),
                setting(
                    "overlay-opacity",
                    "Overlay opacity",
                    "From 0 to 1, for the git overlay. What shows through is blurred.",
                    Kind::Number(Number {
                        min: 0.0,
                        max: 1.0,
                        step: 0.05,
                        whole: false,
                    }),
                ),
                setting(
                    "shortcut-popup",
                    "Show shortcuts while a modifier is held",
                    "Lists the shortcuts that use it in a corner of the window.",
                    Kind::Toggle,
                ),
            ],
        },
        Group {
            page: Page::Appearance,
            title: "Font".to_owned(),
            settings: vec![
                setting("family", "Family", "", Kind::Font).font(),
                setting(
                    "size",
                    "Size",
                    "In points.",
                    Kind::Number(Number {
                        min: 1.0,
                        max: 1000.0,
                        step: 1.0,
                        whole: false,
                    }),
                )
                .font(),
                setting(
                    "symbols-family",
                    "Icon font",
                    "The first choice for private-use icons.",
                    Kind::Font,
                )
                .unset("None")
                .font(),
                setting(
                    "features",
                    "OpenType features",
                    "Separated by commas, such as -calt, ss01.",
                    Kind::Text,
                )
                .unset("None")
                .font()
                .list(),
                setting(
                    "shaping-break",
                    "Ligatures at the cursor",
                    "Whether the cursor splits a ligature to show its characters.",
                    choice(&[("cursor", "Split"), ("no-cursor", "Keep whole")]),
                )
                .font()
                .list(),
                setting(
                    "adjust-icon-height",
                    "Icon height",
                    "A change to the maximum, such as -10% or -2.",
                    Kind::Text,
                )
                .unset("No change")
                .font(),
            ],
        },
        Group {
            page: Page::Terminal,
            title: "Cursor".to_owned(),
            settings: vec![
                setting(
                    "cursor-style",
                    "Shape",
                    "Until a program asks for another.",
                    choice(&[
                        ("block", "Block"),
                        ("bar", "Bar"),
                        ("underline", "Underline"),
                        ("block_hollow", "Hollow block"),
                    ]),
                ),
                setting(
                    "cursor-style-blink",
                    "Blink",
                    "Until a program says otherwise.",
                    Kind::Toggle,
                ),
                setting(
                    "cursor-click-to-move",
                    "Click to move the cursor",
                    "Moves the shell's cursor to a click at its prompt.",
                    Kind::Toggle,
                ),
            ],
        },
        Group {
            page: Page::Terminal,
            title: "Keyboard and mouse".to_owned(),
            settings: vec![
                setting(
                    "option-as-alt",
                    "Option acts as Alt",
                    "The other Option keys type characters such as å. macOS only.",
                    choice(&[
                        ("true", "Both keys"),
                        ("left", "Left key"),
                        ("right", "Right key"),
                        ("false", "Neither key"),
                    ]),
                ),
                setting(
                    "mouse-hide-while-typing",
                    "Hide the pointer while typing",
                    "Until you move it.",
                    Kind::Toggle,
                ),
            ],
        },
        Group {
            page: Page::Terminal,
            title: "History".to_owned(),
            settings: vec![
                setting(
                    "scrollback-limit-lines",
                    "Scrollback lines",
                    "About how many each terminal keeps. More take more memory.",
                    Kind::Number(Number {
                        min: 0.0,
                        max: f64::from(u32::MAX),
                        step: 1000.0,
                        whole: true,
                    }),
                ),
                setting(
                    "undo-timeout",
                    "Reopen closed tabs for",
                    "A closed tab's process runs on this long, such as 5s or 1m30s. 0s ends it at once.",
                    Kind::Text,
                ),
            ],
        },
        Group {
            page: Page::Terminal,
            title: "Clipboard".to_owned(),
            settings: vec![
                setting(
                    "clipboard-read",
                    "Programs may read the clipboard",
                    "Through the OSC 52 escape sequence.",
                    access(),
                ),
                setting(
                    "clipboard-write",
                    "Programs may set the clipboard",
                    "Through the OSC 52 escape sequence.",
                    access(),
                ),
                setting(
                    "selection-word-chars",
                    "Word boundaries",
                    "The characters a double-click's word stops at.",
                    Kind::Text,
                ),
            ],
        },
        Group {
            page: Page::Terminal,
            title: "Attention".to_owned(),
            settings: vec![
                setting(
                    "notify-on-command-finish",
                    "Mark finished commands",
                    "Marks a tab when a command finishes out of sight.",
                    choice(&[
                        ("never", "Never"),
                        ("unfocused", "When unfocused"),
                        ("always", "Always"),
                    ]),
                ),
                setting(
                    "notify-on-command-finish-after",
                    "After running for",
                    "How long a command must run to mark its tab, such as 5s or 1m30s.",
                    Kind::Text,
                ),
            ],
        },
        Group {
            page: Page::Terminal,
            title: "Security".to_owned(),
            settings: vec![setting(
                "auto-secure-input",
                "Secure keyboard entry for passwords",
                "Stops other apps reading the keyboard while a program asks for a password.",
                Kind::Toggle,
            )],
        },
    ]
}

/// What is typed for a setting.
enum Input {
    Text(Box<TextEdit>),
    /// Starts from the default, so that a step goes from there.
    Number(Number, Box<NumberFieldState>),
}

/// A setting with what the window shows for it.
struct Field {
    page: Page,
    group: String,
    setting: Setting,
    written: Option<(String, Origin)>,
    input: Input,
}

impl Field {
    /// Takes what the files give, keeping what is being typed unless that changed.
    fn read(&mut self, written: &Written) {
        let setting = &self.setting;
        let path: Vec<&str> = setting.path.iter().map(String::as_str).collect();
        let written = written.get(&path, &setting.key);
        if written != self.written {
            self.show(written);
        }
    }

    fn show(&mut self, written: Option<(String, Origin)>) {
        self.written = written;
        let number = self.number();
        match &mut self.input {
            Input::Text(edit) => {
                let written = self.written.as_ref();
                **edit = TextEdit::new(written.map_or("", |(text, _)| text));
            }
            Input::Number(_, state) => state.set_value(number),
        }
    }

    fn number(&self) -> Option<f64> {
        self.value().parse().ok()
    }

    fn written_text(&self) -> Option<&str> {
        self.written.as_ref().map(|(text, _)| text.as_str())
    }

    fn value(&self) -> &str {
        self.written_text().unwrap_or(&self.setting.default)
    }

    fn origin(&self) -> Option<Origin> {
        self.written.as_ref().map(|(_, origin)| *origin)
    }

    fn is_on(&self) -> bool {
        // Ghostty gives some switches a number, such as the blur's radius.
        !matches!(self.value(), "false" | "0")
    }

    /// What is typed, if it differs from what the files give.
    fn typed(&self) -> Option<String> {
        let (typed, differs) = match &self.input {
            Input::Text(edit) => {
                let typed = edit.text.as_str();
                (typed, typed != self.written_text().unwrap_or_default())
            }
            Input::Number(_, state) => (state.text(), state.value() != self.number()),
        };
        differs.then(|| typed.to_owned())
    }
}

struct PluginEntry {
    name: String,
    description: String,
    /// The id `[keys]` would take for each command, with its label.
    commands: Vec<(String, String)>,
}

#[derive(Default)]
pub struct Settings {
    page: Page,
    fields: Vec<Field>,
    plugins: Vec<PluginEntry>,
    about: about::About,
    /// What a setting that no file gives is.
    defaults: Config,
    /// The config whose `keys` the keybinds page changes, and whose theme the window takes.
    config: Config,
    /// The id of the setting whose choices are listed.
    open: Option<String>,
    /// The themes that can be picked.
    themes: Vec<ComboboxOption>,
    /// Those the files name.
    picked: ThemeNames,
    /// The font families that can be picked, once a thread has found them.
    fonts: Arc<OnceLock<Vec<ComboboxOption>>>,
    /// Whether a view has had `fonts`.
    fonts_shown: bool,
    /// The lists of themes and fonts that have been opened, by the id of what they set.
    lists: BTreeMap<String, ComboboxState>,
    filter: TextEdit,
    /// The command whose next key press is its shortcut.
    recording: Option<String>,
    /// The id of the number being adjusted, and when to save it.
    adjusting: Option<(String, f64)>,
    /// Why a change was refused, with the setting's or the command's id.
    refused: Option<(String, String)>,
    /// What the user's files give.
    written: Written,
    /// Without them, nothing is written.
    paths: Option<Paths>,
    fleet: Fleet,
    window: WindowId,
    /// The fleet's when the files were last read.
    config_generation: u64,
    system_dark: Cell<bool>,
    color_scheme: Option<ColorScheme>,
}

impl Settings {
    /// Shows no files' settings yet.
    fn new(defaults: Config) -> Self {
        let mut fields: Vec<Field> = own_settings().into_iter().flat_map(Group::fields).collect();
        for field in &mut fields {
            if let Some(default) = defaults.text(&field.setting.id()) {
                field.setting.default = default;
                field.show(None);
            }
        }
        Self {
            fields,
            config: defaults.clone(),
            defaults,
            ..Self::default()
        }
    }

    fn turn_to(&mut self, page: Page) {
        if page == Page::About {
            self.about.load();
        }
        self.page = page;
        self.recording = None;
        self.open = None;
        self.lists.clear();
    }

    /// Turns to the About page if another window asked for it.
    fn take_about_request(&mut self) -> bool {
        let asked = self.fleet.config.take_about_request();
        if asked {
            self.turn_to(Page::About);
        }
        asked
    }

    /// Shows what the user's files give now.
    fn read(&mut self) {
        self.config_generation = self.fleet.config.config_generation();
        let Some(paths) = self.paths.clone() else {
            return;
        };
        let (config, error) = load_config(Some(&paths), self.defaults.clone());
        if let Some(error) = error {
            eprintln!("benches: config: {error:#}");
        }
        // Why any were left out, the windows' own load of them says.
        let (found, _) = plugins::discover(&plugin_dirs(&paths), &[]);
        self.show_plugins(&found);
        self.themes = (config::theme_names(&paths).iter())
            .map(|name| ComboboxOption::new(name, name))
            .collect();
        if let Page::Plugin(index) = self.page
            && index >= self.plugins.len()
        {
            self.page = Page::General;
        }
        self.show(config, &paths);
    }

    /// Lists `plugins`, keeping what is being typed in a setting that they still have.
    fn show_plugins(&mut self, plugins: &[Plugin]) {
        let is_plugins = |field: &mut Field| matches!(field.page, Page::Plugin(_));
        let mut shown: Vec<Field> = self.fields.extract_if(.., is_plugins).collect();
        for (index, plugin) in plugins.iter().enumerate() {
            let group = Group::declared(index, plugin.name(), &plugin.manifest.settings);
            for mut field in group.fields() {
                if let Some(old) = (shown.iter()).position(|old| old.setting == field.setting) {
                    let old = shown.swap_remove(old);
                    (field.written, field.input) = (old.written, old.input);
                }
                self.fields.push(field);
            }
        }
        self.plugins = plugins
            .iter()
            .map(|plugin| PluginEntry {
                name: plugin.name().to_owned(),
                description: quoted(plugin.manifest.description.as_deref()),
                commands: (plugin.manifest.commands.iter())
                    .map(|command| (command_id(plugin, command), command.label.clone()))
                    .collect(),
            })
            .collect();
    }

    fn show(&mut self, config: Config, paths: &Paths) {
        self.written = Written::read(paths)
            .log_err("read the settings")
            .unwrap_or_default();
        for field in &mut self.fields {
            field.read(&self.written);
        }
        self.picked = match (self.written.get(&[], "theme"), &self.picked) {
            (Some((names, _)), _) => ThemeNames::parse(&names),
            // The switch stays as the user left it.
            (None, ThemeNames::Split { .. }) => ThemeNames::Split {
                light: None,
                dark: None,
            },
            (None, ThemeNames::One(_)) => ThemeNames::One(None),
        };
        self.config = config;
    }

    fn is_enabled(&self, plugin: &PluginEntry) -> bool {
        !self.config.disabled_plugins.contains(&plugin.name)
    }

    /// Writes `changes` and hands every window the config they give, or says beside `id`, a
    /// setting's or a command's, why not.
    fn save(&mut self, id: &str, changes: Result<Vec<Change>>) {
        let saved = changes.and_then(|changes| self.write(&changes));
        self.refused = saved
            .err()
            .map(|error| (id.to_owned(), self.reason(id, &error)));
    }

    /// Why a change to `id` was refused, as the window says it beside its row.
    fn reason(&self, id: &str, error: &anyhow::Error) -> String {
        match error.downcast_ref() {
            Some(KeyError::Clash { chord, ids }) if ids.iter().any(|clashing| clashing == id) => {
                let other = ids.iter().find(|clashing| *clashing != id);
                let label = other.map_or(id, |other| self.command_label(other));
                format!("{chord} already runs “{label}”")
            }
            Some(KeyError::Refused {
                id: refused,
                reason,
            }) if refused == id => reason.clone(),
            _ => format!("{error:#}"),
        }
    }

    fn write(&mut self, changes: &[Change]) -> Result<()> {
        let Some(paths) = self.paths.clone() else {
            return Ok(());
        };
        let config = config::save(&paths, changes, self.defaults.clone(), check_keys)?;
        self.fleet.config.share_config(self.window, &config);
        self.config_generation = self.fleet.config.config_generation();
        if config.disabled_plugins != self.config.disabled_plugins
            || config.plugin_settings != self.config.plugin_settings
        {
            (self.fleet.plugins).load_plugins(&plugin_dirs(&paths), &config);
        }
        self.show(config, &paths);
        Ok(())
    }

    /// Sets field `index` to `text`, where an empty one takes the setting out of the file.
    fn set(&mut self, index: usize, text: &str) {
        let Some(setting) = self.fields.get(index).map(|field| &field.setting) else {
            return;
        };
        let value = if text.is_empty() {
            Ok(None)
        } else {
            setting.value(text).map(Some)
        };
        let changes = value.map(|value| {
            vec![Change {
                path: setting.path.clone(),
                key: setting.key.clone(),
                value,
            }]
        });
        self.save(&setting.id(), changes);
    }

    /// Picks theme `name` for `appearance`, or none, keeping the other appearance's.
    fn pick_theme(&mut self, appearance: Appearance, name: Option<String>) {
        let names = match (appearance, self.picked.clone()) {
            (Appearance::Light, ThemeNames::Split { dark, .. }) => {
                ThemeNames::Split { light: name, dark }
            }
            (Appearance::Dark, ThemeNames::Split { light, .. }) => {
                ThemeNames::Split { light, dark: name }
            }
            _ => ThemeNames::One(name),
        };
        self.save_themes(appearance.id(), names);
    }

    fn toggle_split_themes(&mut self) {
        let names = self.picked.clone().toggled(self.system_dark.get());
        self.save_themes(SPLIT_THEMES, names);
    }

    fn save_themes(&mut self, id: &str, names: ThemeNames) {
        let text = names.text();
        if text.is_none() && self.picked.text().is_none() {
            self.picked = names;
            return;
        }
        let change = Change::new(&[], "theme", text.map(toml::Value::from));
        self.save(id, Ok(vec![change]));
    }

    /// Takes what is typed in field `index`, once Enter or leaving it ends the typing.
    fn commit(&mut self, index: usize) {
        let Some(field) = self.fields.get(index) else {
            return;
        };
        match field.typed() {
            Some(typed) => self.set(index, &typed),
            None => {
                let shown = field.setting.id();
                self.refused.take_if(|(id, _)| *id == shown);
            }
        }
    }

    /// Saves the number in field `index` once it has stayed as it is for `NUMBER_PAUSE`.
    fn adjust(&mut self, index: usize, tx: &mut Tx) {
        let Some(id) = self.fields.get(index).map(|field| field.setting.id()) else {
            return;
        };
        if (self.adjusting.as_ref()).is_some_and(|(adjusting, _)| *adjusting != id) {
            self.save_adjusted();
        }
        let due = tx.clock() + NUMBER_PAUSE.as_secs_f64();
        self.adjusting = Some((id, due));
        tx.wake_at_key(SAVE_NUMBER, due);
    }

    fn save_adjusted(&mut self) {
        let Some((id, _)) = self.adjusting.take() else {
            return;
        };
        if let Some(index) = (self.fields.iter()).position(|field| field.setting.id() == id) {
            self.commit(index);
        }
    }

    fn toggle_plugin(&mut self, index: usize) {
        let Some(plugin) = self.plugins.get(index) else {
            return;
        };
        let name = plugin.name.clone();
        let changes = (self.written).plugin_changes(&name, !self.is_enabled(plugin));
        self.save(&name, Ok(changes));
    }

    /// Binds `id` to `chord`, where a blank one takes the shortcut away.
    fn bind(&mut self, id: &str, chord: &str) {
        let change = Change::new(&["keys"], id, Some(chord.into()));
        self.save(id, Ok(vec![change]));
    }

    fn command_label<'a>(&'a self, id: &'a str) -> &'a str {
        if let Some(spec) = Command::from_id(id) {
            return spec.label;
        }
        (self.plugins.iter())
            .flat_map(|plugin| &plugin.commands)
            .find(|(command, _)| command == id)
            .map_or(id, |(_, label)| label)
    }
}

/// The settings window's app, reading and writing the user's files in `paths`, over `defaults`.
pub fn settings_app(
    paths: Option<Paths>,
    defaults: Config,
    fleet: Fleet,
    window: WindowId,
) -> App<Settings> {
    App::new(AppSpec::<Settings> {
        scenes: SCENES,
        setup: Some(|state, waker| {
            state.fleet.windows.register(state.window, waker.clone());
            let fonts = state.fonts.clone();
            std::thread::spawn(move || {
                fonts.get_or_init(font_options);
                waker();
            });
        }),
        poll: Some(poll),
        on_key: Some(on_key),
        ..AppSpec::new("Benches Settings", SIZE, Settings::default, view)
    })
    .init(move || open(paths, defaults, fleet, window))
    .on_key_capture(record_shortcut)
    .on_quit(|state, _| state.save_adjusted())
    .on_close(|state, _| {
        state.save_adjusted();
        state.fleet.unregister(state.window);
    })
}

fn font_options() -> Vec<ComboboxOption> {
    (benches_font::installed_families().into_iter())
        .map(|family| {
            let note = if family.monospace {
                ""
            } else {
                "Not monospaced"
            };
            ComboboxOption::new(family.name.clone(), family.name).detail(note)
        })
        .collect()
}

fn open(paths: Option<Paths>, defaults: Config, fleet: Fleet, window: WindowId) -> Settings {
    let mut settings = Settings {
        paths,
        fleet,
        window,
        ..Settings::new(defaults)
    };
    settings.read();
    settings.take_about_request();
    settings
}

/// Reads the files again once another window reloads them, turns to About if another asks, lists
/// the fonts once found, saves a number once its pause ends, and keeps the window's native
/// appearance with the theme's.
fn poll(state: &mut Settings, _: f64, tx: &mut Tx) -> bool {
    let stale = state.config_generation != state.fleet.config.config_generation();
    if stale {
        state.read();
    }
    let turned = state.take_about_request();
    let theme = state.config.themes.pick(state.system_dark.get());
    match_color_scheme(&mut state.color_scheme, theme.background, tx);
    let found_fonts = !state.fonts_shown && state.fonts.get().is_some();
    state.fonts_shown |= found_fonts;
    let adjusted = (state.adjusting.as_ref()).is_some_and(|(_, due)| tx.clock() >= *due);
    if adjusted {
        state.save_adjusted();
    }
    stale || turned || found_fonts || adjusted
}

fn on_key(state: &mut Settings, event: &KeyEvent, tx: &mut Tx) -> bool {
    let close = Command::CloseTab.chord(&state.config);
    let closes = close.is_some_and(|chord| chord.matches_tx(event, tx));
    if closes {
        tx.close_window();
    }
    closes
}

/// Opens config.toml in its default app, or shows it in the file manager if none takes it.
fn open_file(state: &mut Settings) {
    let Some(paths) = state.paths.clone() else {
        return;
    };
    std::thread::spawn(move || {
        let path = paths.config();
        if !path.exists() {
            config::init(&paths).log_err("write config.toml");
        }
        benches_platform::open(&Link::Document(path.clone()))
            .or_else(|_| benches_platform::open(&Link::File(path)))
            .log_err("open config.toml");
    });
}

/// Gives the command being recorded the pressed chord. Escape cancels, and Backspace takes the
/// shortcut away.
fn record_shortcut(state: &mut Settings, event: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(id) = state.recording.clone() else {
        return false;
    };
    let alone = event.mods == Mods::default();
    match event.key {
        Key::Escape if alone => state.refused = None,
        Key::Backspace if alone => state.bind(&id, ""),
        _ => match pressed_chord(event, tx) {
            Some(chord) => state.bind(&id, &chord.to_string()),
            None => return true,
        },
    }
    state.recording = None;
    true
}

/// The chord `event` presses, named by the key's character without modifiers, as `[keys]` does.
fn pressed_chord(event: &KeyEvent, tx: &Tx) -> Option<Chord> {
    let key = match &event.key {
        Key::Command(character) => ChordKey::Char(tx.key_base().unwrap_or(*character)),
        Key::Text(typed) => ChordKey::Char(tx.key_base().or_else(|| typed.chars().next())?),
        Key::Enter => ChordKey::Enter,
        Key::Tab => ChordKey::Tab,
        Key::Escape => ChordKey::Escape,
        Key::Backspace => ChordKey::Backspace,
        Key::Delete => ChordKey::Delete,
        Key::Home => ChordKey::Home,
        Key::End => ChordKey::End,
        Key::PageUp => ChordKey::PageUp,
        Key::PageDown => ChordKey::PageDown,
        Key::Left => ChordKey::Left,
        Key::Right => ChordKey::Right,
        Key::Up => ChordKey::Up,
        Key::Down => ChordKey::Down,
        Key::Function(number) => ChordKey::Function(*number),
        _ => return None,
    };
    let mods = event.mods;
    let mac = KeyPlatform::current() == KeyPlatform::Mac;
    let held = [
        (mods.ctrl, ChordMod::Ctrl),
        (mods.alt, ChordMod::Alt),
        (mods.shift, ChordMod::Shift),
        (mac && mods.cmd, ChordMod::Primary),
        (!mac && mods.logo, ChordMod::Super),
    ];
    Some(
        held.into_iter()
            .filter(|(held, _)| *held)
            .fold(Chord::new(key), |chord, (_, modifier)| chord.with(modifier)),
    )
}

/// The colours of a window, from the terminal's theme as the main window's are.
struct Look {
    theme: tok::Theme,
    kit: Kit,
}

fn view(state: &Settings, cx: &mut Cx<Settings>) -> El {
    state.system_dark.set(cx.system_dark());
    let background = state.config.themes.pick(cx.system_dark()).background;
    let theme = chrome_theme(background);
    let mut kit = Kit::from_palette(PaletteSeed {
        bg: theme.bg,
        fg: theme.text,
        accent: cx.accent(),
    });
    // The palette paints them in the text colour, which is dark on a light theme.
    kit.c.knob = Color::WHITE;
    kit.c.knob_on = Color::WHITE;
    let look = Look { theme, kit };
    let mut layer = Vec::new();
    let page = match state.page {
        Page::Keybinds => keybinds_page(state, &look),
        Page::Plugin(index) => plugin_page(state, index, &look, &mut layer),
        Page::About => about::page(state, &look),
        page => groups(state, page, &look, &mut layer),
    };
    let body = row()
        .key("settings")
        .w_full()
        .h_full()
        .fill(look.theme.bg)
        .child(sidebar(state, &look))
        .child(
            col()
                .key(format!("page-{:?}", state.page))
                .h_full()
                .grow(1.0)
                .min_w(0.0)
                .scroll(ScrollSpec::default())
                .px(24.0)
                .pt(20.0)
                .pb(24.0)
                .gap(20.0)
                .children(page),
        );
    rune_kit::root(body, layer).calibrate_baseline(true)
}

fn sidebar(state: &Settings, look: &Look) -> El {
    let theme = &look.theme;
    let item = |page: Page, label: &str| {
        pill(
            theme,
            format!("nav-{label}"),
            label,
            state.page == page,
            None,
        )
        .w_full()
        .on_press(move |state: &mut Settings| state.turn_to(page))
    };
    let pages = [
        (Page::General, "General"),
        (Page::Appearance, "Appearance"),
        (Page::Terminal, "Terminal"),
        (Page::Keybinds, "Keybinds"),
    ];
    let plugins = (state.plugins.iter().enumerate())
        .map(|(index, plugin)| item(Page::Plugin(index), &plugin.name));
    col()
        .key("sidebar")
        .w(SIDEBAR_WIDTH)
        .h_full()
        .px(10.0)
        // Clears the traffic lights.
        .pt(32.0)
        .pb(12.0)
        .gap(2.0)
        .fill(theme.card)
        .window_drag()
        .children(pages.map(|(page, label)| item(page, label)))
        .child(
            el().px(10.0)
                .pt(16.0)
                .pb(4.0)
                .child(caption(look, "Plugins")),
        )
        .children(plugins)
        .child(spacer())
        .child(item(Page::About, "About"))
        .child(
            pill(
                theme,
                "open-file".to_owned(),
                "Open config file",
                false,
                None,
            )
            .w_full()
            .on_press(open_file),
        )
}

fn caption(look: &Look, label: &str) -> El {
    text(label.to_owned())
        .font(look.kit.ty.small_medium)
        .color(look.theme.text_secondary)
}

/// A titled card with a line between its rows.
fn card(look: &Look, title: &str, rows: Vec<El>) -> El {
    let mut lined = Vec::new();
    for (index, row) in rows.into_iter().enumerate() {
        if index > 0 {
            let line = el().key(format!("line-{index}")).w_full().h(1.0);
            lined.push(line.fill(look.theme.card_border));
        }
        lined.push(row);
    }
    col()
        .key(format!("card-{title}"))
        .w_full()
        .gap(6.0)
        .child(el().px(4.0).child(caption(look, title)))
        .child(
            col()
                .w_full()
                .radius(8.0)
                .fill(look.theme.card)
                .border(1.0, look.theme.card_border)
                .children(lined),
        )
}

/// A setting's name and what it does, with its control at the end.
fn setting_row(
    look: &Look,
    id: &str,
    title: El,
    description: Option<(&str, Color)>,
    control: El,
) -> El {
    row()
        .key(format!("row-{id}"))
        .w_full()
        .px(14.0)
        .py(10.0)
        .gap(20.0)
        .items_center()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(title)
                .children(description.map(|(line, color)| {
                    text(line.to_owned())
                        .font(look.kit.ty.caption())
                        .color(color)
                        .wrap()
                        .w_full()
                })),
        )
        .child(control)
}

fn title(look: &Look, label: &str) -> El {
    text(label.to_owned())
        .font(look.kit.ty.ui)
        .color(look.theme.text)
}

/// Goes back to what applies without config.toml's line.
fn reset_button(look: &Look, key: String, help: &str) -> El {
    pill(&look.theme, key, "↺", false, None)
        .label(help)
        .help(help)
        .px(6.0)
}

fn groups(state: &Settings, page: Page, look: &Look, layer: &mut Vec<El>) -> Vec<El> {
    let mut groups: Vec<(&str, Vec<El>)> = Vec::new();
    for (index, field) in state.fields.iter().enumerate() {
        if field.page != page {
            continue;
        }
        let rows = field_rows(state, index, field, look, layer);
        match groups.last_mut().filter(|(title, _)| *title == field.group) {
            Some((_, group)) => group.extend(rows),
            None => groups.push((&field.group, rows)),
        }
    }
    groups
        .into_iter()
        .map(|(title, rows)| card(look, title, rows))
        .collect()
}

/// The switch between one theme and two, then a list to pick each from.
fn theme_rows(state: &Settings, field: &Field, look: &Look, layer: &mut Vec<El>) -> Vec<El> {
    let split = "Separate light and dark themes";
    let switch = setting_row(
        look,
        SPLIT_THEMES,
        title(look, split),
        refusal(state, SPLIT_THEMES).or(Some((
            "Switches between two themes with the system's appearance.",
            look.theme.text_secondary,
        ))),
        Switch::new(matches!(state.picked, ThemeNames::Split { .. }))
            .key(SPLIT_THEMES)
            .label(split)
            .hide_label()
            .on_toggle(Settings::toggle_split_themes)
            .build(&look.kit),
    );
    let setting = &field.setting;
    let pickers = match &state.picked {
        ThemeNames::One(name) => vec![(
            Appearance::Any,
            name,
            setting.title.as_str(),
            setting.description.as_str(),
        )],
        ThemeNames::Split { light, dark } => vec![
            (
                Appearance::Light,
                light,
                "Light theme",
                "Applies while the system is light.",
            ),
            (
                Appearance::Dark,
                dark,
                "Dark theme",
                "Applies while the system is dark.",
            ),
        ],
    };
    let mut rows = vec![switch];
    for (appearance, name, label, description) in pickers {
        let picker = theme_picker(state, appearance, label, name.as_deref(), look)
            .placeholder(setting.default.clone())
            .build(&look.kit, layer);
        rows.push(written_row(
            state,
            look,
            (appearance.id(), label, description),
            field.origin().filter(|_| name.is_some()),
            picker,
            move |state| state.pick_theme(appearance, None),
        ));
    }
    rows
}

fn theme_picker(
    state: &Settings,
    appearance: Appearance,
    label: &str,
    name: Option<&str>,
    look: &Look,
) -> Combobox<Settings> {
    let picker = picker(state, appearance.id(), label, name, &state.themes)
        .search_placeholder("Find a theme")
        .on_choose(move |state: &mut Settings, name: &str, _: &mut Tx| {
            state.pick_theme(appearance, Some(name.to_owned()));
        });
    if state.themes.is_empty() {
        picker
            .empty_message("No themes installed")
            .footer(no_themes(state, look))
    } else {
        picker.empty_message("No theme has this name")
    }
}

/// A list to search for one of `options`, which sets `id`, now `current`.
fn picker(
    state: &Settings,
    id: &str,
    label: &str,
    current: Option<&str>,
    options: &[ComboboxOption],
) -> Combobox<Settings> {
    let closed = ComboboxState::default();
    let list = state.lists.get(id).unwrap_or(&closed);
    // Each view copies the options, and there are hundreds.
    let options = if list.is_open() { options } else { &[] };
    let opened = id.to_owned();
    Combobox::new(id, list, options, move |state: &mut Settings| {
        state.lists.entry(opened.clone()).or_default()
    })
    .label(label.to_owned())
    .current(current)
    .current_label(current)
    .width(CONTROL_WIDTH)
}

/// `control`, a built `NumberField`, with its digits beside its buttons. Rune has no setter for it.
fn digits_at_end(mut control: El) -> El {
    let value = control.children.first_mut();
    if let Some(digits) = value.and_then(|value| value.children.last_mut()) {
        digits.set_align(Align::End);
    }
    control
}

fn field_rows(
    state: &Settings,
    index: usize,
    field: &Field,
    look: &Look,
    layer: &mut Vec<El>,
) -> Vec<El> {
    let setting = &field.setting;
    let id = setting.id();
    let commit = move |state: &mut Settings, _: &mut Tx| state.commit(index);
    let control = match &setting.kind {
        Kind::Toggle => {
            let on = field.is_on();
            Switch::new(on)
                .key(id.clone())
                .label(setting.title.clone())
                .hide_label()
                .on_toggle(move |state: &mut Settings| {
                    state.set(index, if on { "false" } else { "true" })
                })
                .build(&look.kit)
        }
        Kind::Choice(choices) => {
            let options = (choices.iter()).map(|(value, label)| SelectOption::new(value, label));
            let open = state.open.as_ref() == Some(&id);
            let opened = (!open).then(|| id.clone());
            Select::options(id.clone(), options)
                .appearance(SelectAppearance::Field)
                .width(CONTROL_WIDTH)
                .label(setting.title.clone())
                .current(Some(field.value()))
                .open(open)
                .on_toggle(move |state: &mut Settings| state.open = opened.clone())
                .on_close(|state: &mut Settings| state.open = None)
                .on_choose(move |state: &mut Settings, value: &str, _: &mut Tx| {
                    state.open = None;
                    state.set(index, value);
                })
                .build(&look.kit, layer)
        }
        Kind::Theme => return theme_rows(state, field, look, layer),
        Kind::Font => {
            let fonts = state.fonts.get();
            picker(
                state,
                &id,
                &setting.title,
                field.written_text(),
                fonts.map_or(&[], Vec::as_slice),
            )
            .placeholder(setting.default.clone())
            .search_placeholder("Find a font")
            .empty_message(if fonts.is_some() {
                "No font has this name"
            } else {
                "Finding fonts…"
            })
            .on_choose(move |state: &mut Settings, name: &str, _: &mut Tx| state.set(index, name))
            .build(&look.kit, layer)
        }
        Kind::Text | Kind::Number(_) => match &field.input {
            Input::Text(edit) => TextInput::new(edit)
                .label(setting.title.clone())
                .placeholder(setting.default.clone())
                .width(Some(CONTROL_WIDTH))
                .on_edit_opt(move |state: &mut Settings| {
                    match &mut state.fields.get_mut(index)?.input {
                        Input::Text(edit) => Some(edit.as_mut()),
                        Input::Number(..) => None,
                    }
                })
                .on_submit(commit)
                .on_blur(commit)
                .build(&look.kit),
            Input::Number(number, value) => {
                let mut control = NumberField::new(value)
                    .label(setting.title.clone())
                    .range(number.min..=number.max)
                    .step(number.step)
                    // The reset button is what takes it out of the file.
                    .allow_empty(false)
                    .stepper(true)
                    .width(Some(CONTROL_WIDTH));
                if number.whole {
                    control = control.integer();
                }
                let control = control
                    .on_edit_opt(move |state: &mut Settings| {
                        match &mut state.fields.get_mut(index)?.input {
                            Input::Number(_, value) => Some(value.as_mut()),
                            Input::Text(_) => None,
                        }
                    })
                    .on_commit_tx(move |state: &mut Settings, _, tx: &mut Tx| {
                        state.adjust(index, tx)
                    })
                    .build(&look.kit);
                digits_at_end(control).key(id.clone())
            }
        },
    };
    vec![written_row(
        state,
        look,
        (&id, &setting.title, &setting.description),
        field.origin(),
        control,
        move |state| state.set(index, ""),
    )]
}

/// The row of a setting that the files can give, by its id, title and description. It says if
/// Ghostty's gives it, and has a button that runs `reset` if config.toml does.
fn written_row(
    state: &Settings,
    look: &Look,
    (id, label, description): (&str, &str, &str),
    origin: Option<Origin>,
    control: El,
    reset: impl Fn(&mut Settings) + 'static,
) -> El {
    let reset = (origin == Some(Origin::Config)).then(|| {
        reset_button(look, format!("reset-{id}"), "Remove from config.toml").on_press(reset)
    });
    let from_ghostty = (origin == Some(Origin::Ghostty)).then(|| {
        el().px(6.0)
            .py(1.0)
            .radius(4.0)
            .fill(look.theme.control_track)
            .child(caption(look, "From Ghostty"))
    });
    setting_row(
        look,
        id,
        row()
            .gap(8.0)
            .items_center()
            .child(title(look, label))
            .children(from_ghostty),
        refusal(state, id)
            .or((!description.is_empty()).then_some((description, look.theme.text_secondary))),
        row().gap(6.0).items_center().children(reset).child(control),
    )
}

/// Says where to put themes, for someone who has none.
fn no_themes(state: &Settings, look: &Look) -> El {
    let folder = state.paths.as_ref().map_or_else(
        || "~/.config/benches/themes".to_owned(),
        |paths| benches_plugin::abbreviate_home(&paths.dir.join("themes")),
    );
    let help = format!("Install Ghostty for its themes, or put Ghostty theme files in {folder}.");
    text(help)
        .key("no-themes")
        .font(look.kit.ty.caption())
        .color(look.theme.text_secondary)
        .wrap()
        .w_full()
        .px(12.0)
        .py(8.0)
}

/// Why the last change to `id` was refused.
fn refusal<'a>(state: &'a Settings, id: &str) -> Option<(&'a str, Color)> {
    (state.refused.as_ref())
        .filter(|(refused, _)| refused == id)
        .map(|(_, reason)| (reason.as_str(), danger()))
}

fn keybinds_page(state: &Settings, look: &Look) -> Vec<El> {
    let filter = state.filter.text.to_lowercase();
    let shown = |label: &str| label.to_lowercase().contains(filter.trim());
    let own = COMMANDS
        .iter()
        .filter(|spec| shown(spec.label))
        .map(|spec| shortcut_row(state, look, spec.command.id(), spec.label))
        .collect();
    let plugins = state.plugins.iter().map(|plugin| {
        let rows = (plugin.commands.iter())
            .filter(|(_, label)| shown(label))
            .map(|(id, label)| shortcut_row(state, look, id, label))
            .collect();
        (plugin.name.as_str(), rows)
    });
    let mut find = TextInput::new(&state.filter)
        .placeholder("Find a command")
        .label("Find a command")
        .leading_icon(look.kit.glyph.search)
        .width(None)
        .on_edit(|state: &mut Settings| &mut state.filter);
    if !filter.is_empty() {
        find = find.clear_button();
    }
    std::iter::once(find.build(&look.kit))
        .chain(
            std::iter::once(("Benches", own))
                .chain(plugins)
                .filter(|(_, rows): &(&str, Vec<El>)| !rows.is_empty())
                .map(|(title, rows)| card(look, title, rows)),
        )
        .collect()
}

fn shortcut_row(state: &Settings, look: &Look, id: &str, label: &str) -> El {
    let theme = &look.theme;
    let recording = state.recording.as_deref() == Some(id);
    let shortcut = match Command::from_id(id) {
        Some(spec) => spec.command.hint(&state.config),
        None => plugin_command_hint(&state.config, id),
    };
    let (shown, color, border) = if recording {
        (
            "Press a shortcut…",
            look.kit.c.text_accent,
            look.kit.c.border_focus,
        )
    } else {
        match &shortcut {
            Some(shortcut) => (shortcut.as_str(), theme.text, theme.card_border),
            None => ("None", theme.text_secondary, theme.card_border),
        }
    };
    let record = {
        let id = id.to_owned();
        benches_widgets::ui::reactive(theme, row())
            .key(format!("shortcut-{id}"))
            .role("button")
            .label(format!("Shortcut for {label}"))
            .w(SHORTCUT_WIDTH)
            .py(4.0)
            .radius(6.0)
            .border(1.0, border)
            .justify_center()
            .child(text(shown.to_owned()).font(look.kit.ty.ui).color(color))
            .on_press(move |state: &mut Settings| {
                state.refused = None;
                state.recording = match &state.recording {
                    Some(recording) if *recording == id => None,
                    _ => Some(id.clone()),
                };
            })
    };
    let reset = state.config.keys.contains_key(id).then(|| {
        let id = id.to_owned();
        reset_button(look, format!("reset-{id}"), "Back to the default shortcut").on_press(
            move |state: &mut Settings| {
                state.save(&id, Ok(vec![Change::new(&["keys"], &id, None)]));
            },
        )
    });
    let hint = if recording {
        Some((
            "Esc cancels, and ⌫ takes the shortcut away.",
            theme.text_secondary,
        ))
    } else {
        refusal(state, id)
    };
    setting_row(
        look,
        id,
        title(look, label),
        hint,
        row().gap(6.0).items_center().children(reset).child(record),
    )
}

fn plugin_page(state: &Settings, index: usize, look: &Look, layer: &mut Vec<El>) -> Vec<El> {
    let Some(plugin) = state.plugins.get(index) else {
        return Vec::new();
    };
    let enabled = Switch::new(state.is_enabled(plugin))
        .key("enabled")
        .label("Enabled")
        .hide_label()
        .on_toggle(move |state: &mut Settings| state.toggle_plugin(index))
        .build(&look.kit);
    let about = refusal(state, &plugin.name)
        .unwrap_or((plugin.description.as_str(), look.theme.text_secondary));
    let mut page = vec![card(
        look,
        &plugin.name,
        vec![setting_row(
            look,
            "enabled",
            title(look, "Enabled"),
            Some(about),
            enabled,
        )],
    )];
    page.extend(groups(state, Page::Plugin(index), look, layer));
    if !plugin.commands.is_empty() {
        let rows = (plugin.commands.iter())
            .map(|(id, label)| shortcut_row(state, look, id, label))
            .collect();
        page.push(card(look, "Shortcuts", rows));
    }
    page
}

/// Made up, to show the page of a plugin with settings.
const EXAMPLE: &str = r#"
[[setting]]
key = "base"
title = "Base branch"
description = "What new worktrees branch from. Empty is the default branch."
type = "string"
default = ""

[[setting]]
key = "sort"
title = "Sort worktrees by"
type = "choice"
choices = ["recent", "name"]
default = "recent"

[[setting]]
key = "hooks"
title = "Run hooks"
description = "Runs the project's hooks when a worktree is created."
type = "bool"
default = true
"#;

fn example() -> Settings {
    let mut config = Config {
        keys: BTreeMap::from([
            ("toggle_drawer".to_owned(), "mod+shift+d".to_owned()),
            ("worktrunk:open".to_owned(), "mod+shift+o".to_owned()),
        ]),
        ..Config::default()
    };
    config.themes.light.background = Rgb {
        r: 250,
        g: 250,
        b: 250,
    };
    let plugin = |name: &str, description: &str, commands: &[(&str, &str)]| PluginEntry {
        name: name.to_owned(),
        description: description.to_owned(),
        commands: (commands.iter())
            .map(|(id, label)| (format!("{name}:{id}"), (*label).to_owned()))
            .collect(),
    };
    let mut settings = Settings::new(config);
    settings.plugins = vec![
        plugin("places", "Folders from “to” bookmarks and zoxide", &[]),
        plugin(
            "worktrunk",
            "Git worktrees through Worktrunk's “wt”",
            &[("open", "Open worktree…"), ("create", "Create worktree…")],
        ),
    ];
    let manifest = format!("name = \"worktrunk\"\nexec = \"wt\"\n{EXAMPLE}");
    let manifest =
        toml::from_str::<benches_plugin::Manifest>(&manifest).log_err("read the example");
    if let Some(manifest) = manifest {
        let group = Group::declared(1, &manifest.name, &manifest.settings);
        settings.fields.extend(group.fields());
    }
    settings.picked = ThemeNames::parse("dusk");
    settings.themes = ["Aura", "Dawnfox", "dawn", "dusk", "Zenburn"]
        .map(|name| ComboboxOption::new(name, name))
        .into();
    let fonts = [
        ("Iosevka", ""),
        ("Menlo", ""),
        ("Monaspace Neon", ""),
        ("Avenir", "Not monospaced"),
        ("Hack Nerd Font", "Not monospaced"),
    ];
    let fonts = fonts.map(|(name, note)| ComboboxOption::new(name, name).detail(note));
    settings.fonts = Arc::new(OnceLock::from(Vec::from(fonts)));
    for (id, value, origin) in [
        ("editor-command", "zed {path}:{line}", Origin::Config),
        ("editor-in-tab", "false", Origin::Config),
        ("working-directory", "~/dev", Origin::Ghostty),
        ("theme", "dusk", Origin::Ghostty),
        ("font.family", "Iosevka", Origin::Ghostty),
        ("font.size", "14", Origin::Config),
        ("plugins.worktrunk.base", "origin/main", Origin::Config),
    ] {
        if let Some(field) = (settings.fields.iter_mut()).find(|field| field.setting.id() == id) {
            field.show(Some((value.to_owned(), origin)));
        }
    }
    settings
}

fn open_list(state: &mut Settings, id: &str, current: Option<&str>) {
    let list = state.lists.entry(id.to_owned()).or_default();
    list.step(ComboboxEvent::Toggle { current });
}

type Scene = (&'static str, fn(&mut Settings));

const SCENES: &[Scene] = &[
    ("general", |state| *state = example()),
    ("appearance", |state| {
        *state = example();
        state.page = Page::Appearance;
    }),
    ("terminal", |state| {
        *state = example();
        state.page = Page::Terminal;
    }),
    ("choices", |state| {
        *state = example();
        state.page = Page::Terminal;
        state.open = Some("clipboard-read".to_owned());
    }),
    ("split-themes", |state| {
        *state = example();
        state.page = Page::Appearance;
        state.picked = ThemeNames::parse("light:dawn,dark:dusk");
    }),
    ("themes", |state| {
        *state = example();
        state.page = Page::Appearance;
        open_list(state, "theme", Some("dusk"));
    }),
    ("no-themes", |state| {
        *state = example();
        state.page = Page::Appearance;
        state.themes.clear();
        open_list(state, "theme", None);
    }),
    ("fonts", |state| {
        *state = example();
        state.page = Page::Appearance;
        open_list(state, "font.family", Some("Iosevka"));
    }),
    ("keybinds", |state| {
        *state = example();
        state.page = Page::Keybinds;
    }),
    ("filtered", |state| {
        *state = example();
        state.page = Page::Keybinds;
        state.filter = TextEdit::new("work");
    }),
    ("recording", |state| {
        *state = example();
        state.page = Page::Keybinds;
        state.recording = Some("open_project".to_owned());
    }),
    ("refused", |state| {
        *state = example();
        state.page = Page::Keybinds;
        let copy = benches_model::keymap::chord_hint(benches_model::keymap::COPY.here());
        state.refused = Some(("open_project".to_owned(), format!("{copy} already copies")));
    }),
    ("plugin", |state| {
        *state = example();
        state.page = Page::Plugin(1);
    }),
    ("about", |state| {
        *state = example();
        state.about = about::example();
        state.page = Page::About;
    }),
];

#[cfg(test)]
mod tests {
    use super::*;
    use benches_model::test_support::{self, chord_event, settle, test_config};
    use rune::{Env, Runtime};
    use serde_json::Value;

    fn open_on(text: &str) -> (tempfile::TempDir, Runtime<Settings>) {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        std::fs::create_dir_all(paths.plugins().join("stub")).unwrap();
        let manifest = "name = \"stub\"\nexec = \"run\"\n[[command]]\nid = \"list\"\nlabel = \"List\"\ninvoke = \"list\"\n\
            [[setting]]\nkey = \"limit\"\ntitle = \"Limit\"\ntype = \"integer\"\ndefault = 5\nmax = 9\n\
            [[setting]]\nkey = \"skip\"\ntitle = \"Skip\"\ntype = \"list\"\ndefault = []\n";
        std::fs::write(paths.plugins().join("stub/plugin.toml"), manifest).unwrap();
        std::fs::write(paths.config(), text).unwrap();
        let state = open(Some(paths), test_config(), Fleet::default(), 7);
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut runtime = Runtime::new(state, view, (820.0, 1400.0), env);
        runtime.poll = Some(poll);
        runtime.window_focus(true);
        runtime.frame(0.0);
        (root, runtime)
    }

    fn file(runtime: &Runtime<Settings>) -> String {
        std::fs::read_to_string(runtime.state.paths.as_ref().unwrap().config()).unwrap()
    }

    fn install_themes(runtime: &Runtime<Settings>) {
        let themes = runtime.state.paths.as_ref().unwrap().dir.join("themes");
        std::fs::create_dir(&themes).unwrap();
        for (name, background) in [("dawn", "f0f0f0"), ("dusk", "101010")] {
            std::fs::write(themes.join(name), format!("background = {background}\n")).unwrap();
        }
    }

    fn click(runtime: &mut Runtime<Settings>, key: &str) {
        test_support::click(runtime, key);
        // A reset button slides in.
        settle(runtime);
    }

    fn index(runtime: &Runtime<Settings>, key: &str) -> usize {
        let mut fields = runtime.state.fields.iter();
        fields.position(|field| field.setting.id() == key).unwrap()
    }

    fn type_in(runtime: &mut Runtime<Settings>, key: &str, text: &str) {
        let index = index(runtime, key);
        runtime.state.fields[index].input = Input::Text(Box::new(TextEdit::new(text)));
        runtime.state.commit(index);
    }

    fn turn_to(runtime: &mut Runtime<Settings>, page: Page) {
        runtime.update(move |state, _| state.page = page);
        runtime.frame(1.0);
    }

    fn type_number(runtime: &mut Runtime<Settings>, id: &str, text: &str) {
        click(runtime, id);
        let select_all = KeyEvent {
            key: Key::Text("a".into()),
            mods: test_support::command(),
        };
        for key in [select_all, Key::Text(text.into()).into(), Key::Enter.into()] {
            runtime.key(key);
        }
        settle(runtime);
    }

    fn typed(runtime: &Runtime<Settings>, id: &str) -> String {
        match &runtime.state.fields[index(runtime, id)].input {
            Input::Text(edit) => edit.text.to_string(),
            Input::Number(_, state) => state.text().to_owned(),
        }
    }

    fn record(runtime: &mut Runtime<Settings>, id: &str, event: KeyEvent) {
        runtime.state.recording = Some(id.to_owned());
        runtime.update(move |state, tx| {
            record_shortcut(state, &event, tx);
        });
    }

    #[test]
    fn a_switch_writes_its_setting_and_its_reset_takes_it_away() {
        let (_root, mut runtime) = open_on("# mine\n");
        click(&mut runtime, "editor-in-tab");
        assert_eq!(file(&runtime), "editor-in-tab = false\n# mine\n");
        assert!(!runtime.state.config.editor_in_tab);
        click(&mut runtime, "reset-editor-in-tab");
        assert_eq!(file(&runtime), "# editor-in-tab = false\n# mine\n");
        assert!(runtime.state.config.editor_in_tab);
    }

    #[test]
    fn the_window_has_every_setting_of_the_file() {
        let schema: Value = serde_json::from_str(&config::schema()).unwrap();
        let keys = |table: &Value| -> Vec<String> {
            let properties = table["properties"].as_object().unwrap();
            properties.keys().cloned().collect()
        };
        let font = keys(&schema["$defs"]["FontFile"]);
        // `tabs` is only in the file; `keys` and `plugins` have pages of their own.
        let missing: Vec<String> = (keys(&schema).into_iter())
            .filter(|key| !["font", "keys", "plugins", "tabs"].contains(&key.as_str()))
            .map(|key| (Vec::new(), key))
            .chain(font.into_iter().map(|key| (vec!["font".to_owned()], key)))
            .filter(|(path, key)| {
                let mut settings = own_settings().into_iter().flat_map(|group| group.settings);
                !settings.any(|setting| setting.path == *path && setting.key == *key)
            })
            .map(|(_, key)| key)
            .collect();
        assert!(missing.is_empty(), "own_settings() lacks {missing:?}");
    }

    #[test]
    fn every_setting_shows_what_applies_without_it() {
        let settings = Settings::new(Config::default());
        let default = |id: &str| {
            let mut fields = settings.fields.iter();
            let field = fields.find(|field| field.setting.id() == id).unwrap();
            field.setting.default.clone()
        };
        for field in &settings.fields {
            assert!(!field.setting.default.is_empty(), "{}", field.setting.key);
            if let Kind::Choice(choices) = &field.setting.kind {
                let mut values = choices.iter().map(|(value, _)| value);
                assert!(values.any(|value| *value == field.setting.default));
            }
        }
        assert_eq!(default("font.size"), "18");
        assert_eq!(default("undo-timeout"), "5s");
        assert_eq!(default("shell"), "Your login shell");
    }

    #[test]
    fn every_setting_takes_its_choices_and_reads_them_back() {
        let (_root, mut runtime) = open_on("");
        for index in 0..runtime.state.fields.len() {
            let setting = runtime.state.fields[index].setting.clone();
            let values: Vec<&str> = match &setting.kind {
                Kind::Theme => continue,
                Kind::Toggle => vec!["true", "false"],
                Kind::Choice(choices) => choices.iter().map(|(value, _)| value.as_str()).collect(),
                Kind::Number(number) if number.whole => vec!["1"],
                Kind::Number(_) => vec!["1", "1.0"],
                Kind::Font => vec!["Some Font"],
                Kind::Text => match setting.key.as_str() {
                    "shell" => vec!["/bin/sh"],
                    "working-directory" => vec!["home", "/"],
                    "features" => vec!["-calt, ss01"],
                    "adjust-icon-height" => vec!["-10%"],
                    "notify-on-command-finish-after" | "undo-timeout" => vec!["1m30s"],
                    _ => vec!["some \"text\""],
                },
            };
            for value in values {
                runtime.state.set(index, value);
                assert_eq!(runtime.state.refused, None, "{}", setting.key);
                let field = &runtime.state.fields[index];
                assert_eq!(field.origin(), Some(Origin::Config), "{}", setting.key);
                assert_eq!(field.value(), value, "{}", setting.key);
                // Marking finished commands always is the same as when unfocused.
                if matches!(setting.kind, Kind::Toggle | Kind::Choice(_)) && value != "always" {
                    let text = runtime.state.config.text(&setting.id());
                    let text = text.filter(|_| setting.declared.is_none());
                    assert_eq!(text.as_deref().unwrap_or(value), value, "{}", setting.key);
                }
            }
            runtime.state.set(index, "");
            assert_eq!(runtime.state.fields[index].written, None, "{}", setting.key);
        }
    }

    #[test]
    fn a_bad_value_says_why_and_stays_typed_until_it_is_fixed() {
        let (_root, mut runtime) = open_on("");
        type_in(&mut runtime, "undo-timeout", "soon");
        let (id, _) = runtime.state.refused.clone().unwrap();
        assert_eq!(id, "undo-timeout");
        assert_eq!(file(&runtime), "");
        assert_eq!(typed(&runtime, "undo-timeout"), "soon");
        type_in(&mut runtime, "undo-timeout", "");
        assert_eq!(runtime.state.refused, None);
        type_in(&mut runtime, "undo-timeout", "9s");
        assert_eq!(file(&runtime), "undo-timeout = \"9s\"\n");
    }

    #[test]
    fn a_number_steps_from_its_default_and_stays_in_its_range() {
        let (_root, mut runtime) = open_on("");
        turn_to(&mut runtime, Page::Appearance);
        click(&mut runtime, "font.size");
        runtime.key(Key::Up.into());
        runtime.frame(0.4);
        runtime.key(Key::Up.into());
        runtime.frame(0.4);
        assert_eq!(file(&runtime), "", "saved before the pause");
        runtime.frame(0.6);
        assert_eq!(file(&runtime), "[font]\nsize = 20\n");
        type_number(&mut runtime, "font.size", "5000");
        assert_eq!(runtime.state.config.font.size, 1000.0);
        type_number(&mut runtime, "font.size", "big");
        assert_eq!(typed(&runtime, "font.size"), "1000");
        click(&mut runtime, "reset-font.size");
        assert_eq!(typed(&runtime, "font.size"), "18");

        type_number(&mut runtime, "background-opacity", "1");
        assert!(!file(&runtime).contains("\nbackground-opacity"));
        runtime.key(Key::Down.into());
        settle(&mut runtime);
        assert_eq!(runtime.state.config.background_opacity, 0.95);
        assert_eq!(runtime.state.refused, None);
    }

    #[test]
    fn a_number_still_in_its_pause_is_saved_when_another_changes_or_the_window_closes() {
        let (_root, mut runtime) = open_on("");
        turn_to(&mut runtime, Page::Appearance);
        click(&mut runtime, "font.size");
        runtime.key(Key::Up.into());
        runtime.frame(0.1);
        assert_eq!(file(&runtime), "");
        let opacity = index(&runtime, "background-opacity");
        runtime.update(move |state, tx| state.adjust(opacity, tx));
        assert_eq!(file(&runtime), "[font]\nsize = 19\n");
        click(&mut runtime, "font.size");
        runtime.key(Key::Up.into());
        runtime.frame(0.1);
        assert_eq!(file(&runtime), "[font]\nsize = 19\n");
        runtime.update(|state, _| state.save_adjusted());
        assert_eq!(file(&runtime), "[font]\nsize = 20\n");
    }

    #[test]
    fn a_font_is_picked_from_those_found_and_its_reset_takes_it_away() {
        let (_root, mut runtime) = open_on("");
        turn_to(&mut runtime, Page::Appearance);
        click(&mut runtime, "font.family-trigger");
        let found = ["Menlo", "Monaco"].map(|name| ComboboxOption::new(name, name));
        runtime.state.fonts.set(found.into()).unwrap();
        // The thread's wake is what draws them.
        runtime.frame(1.0);
        runtime.key(Key::Text("mona".into()).into());
        runtime.frame(1.0);
        runtime.key(Key::Enter.into());
        settle(&mut runtime);
        assert_eq!(file(&runtime), "[font]\nfamily = \"Monaco\"\n");
        assert_eq!(runtime.state.config.font.family, "Monaco");
        click(&mut runtime, "reset-font.family");
        assert_eq!(runtime.state.config.font.family, "Monaspace Neon");
    }

    #[test]
    fn the_digits_of_a_number_are_beside_its_buttons() {
        let (_root, mut runtime) = open_on("");
        turn_to(&mut runtime, Page::Plugin(0));
        // The first field, whose left half has no digits under right alignment.
        let (x, y) = runtime.find("plugins.stub.limit").unwrap();
        assert_eq!(runtime.text_offset_at("input", x, y), Some(0));
    }

    #[test]
    fn a_change_reaches_the_other_windows_and_theirs_reach_this_one() {
        let (_root, mut runtime) = open_on("");
        let fleet = runtime.state.fleet.clone();
        let other = 1;
        fleet.windows.register(other, Arc::new(|| {}));
        type_in(&mut runtime, "jump-command", "j");
        let taken = fleet.config.take_config(other).unwrap();
        assert_eq!(taken.jump_command.as_deref(), Some("j"));

        let paths = runtime.state.paths.clone().unwrap();
        std::fs::write(paths.config(), "jump-command = \"z\"\n").unwrap();
        let (reloaded, _) = load_config(Some(&paths), test_config());
        fleet.config.share_config(other, &reloaded);
        runtime.frame(1.0);
        let field = &runtime.state.fields[index(&runtime, "jump-command")];
        assert_eq!(field.value(), "z");
        assert_eq!(typed(&runtime, "jump-command"), "z");
    }

    #[test]
    fn a_recorded_shortcut_is_written_unless_it_clashes() {
        let (_root, mut runtime) = open_on("[keys]\n");
        runtime.state.page = Page::Keybinds;
        record(&mut runtime, "stub:list", chord_event("mod+alt+y"));
        let chord = match KeyPlatform::current() {
            KeyPlatform::Mac => "mod+alt+y",
            KeyPlatform::Windows | KeyPlatform::Linux => "ctrl+alt+y",
        };
        let bound = format!("[keys]\n\"stub:list\" = \"{chord}\"\n");
        assert_eq!(file(&runtime).replace("alt+mod", "mod+alt"), bound);
        let written = file(&runtime);

        record(&mut runtime, "find", chord_event("mod+alt+y"));
        let (id, reason) = runtime.state.refused.clone().unwrap();
        assert_eq!(id, "find");
        assert!(reason.ends_with("already runs “List”"), "{reason}");
        assert_eq!(file(&runtime), written);
        assert_eq!(runtime.state.recording, None);

        let key = |key| KeyEvent {
            key,
            mods: Mods::default(),
        };
        record(&mut runtime, "find", key(Key::Escape));
        assert_eq!(file(&runtime), written);
        record(&mut runtime, "find", key(Key::Backspace));
        assert_eq!(Command::Find.chord(&runtime.state.config), None);
        runtime.frame(1.0);
        click(&mut runtime, "reset-find");
        assert!(Command::Find.chord(&runtime.state.config).is_some());
    }

    #[test]
    fn a_plugin_turns_on_and_off_in_its_own_table_and_leaves_the_disabled_list() {
        let (_root, mut runtime) = open_on("[plugins]\ndisabled = [\"stub\", \"other\"]\n");
        assert!(!runtime.state.is_enabled(&runtime.state.plugins[0]));
        runtime.state.toggle_plugin(0);
        assert_eq!(file(&runtime), "[plugins]\ndisabled = [\"other\"]\n");
        assert!(runtime.state.is_enabled(&runtime.state.plugins[0]));
        runtime.state.toggle_plugin(0);
        assert_eq!(
            file(&runtime),
            "[plugins]\ndisabled = [\"other\"]\n\n[plugins.stub]\nenabled = false\n"
        );
        assert!(!runtime.state.is_enabled(&runtime.state.plugins[0]));
    }

    #[test]
    fn a_plugins_settings_are_written_to_its_table_and_reload_it() {
        let (_root, mut runtime) = open_on("# mine\n");
        turn_to(&mut runtime, Page::Plugin(0));
        assert!(!runtime.state.fleet.plugins.plugins_loading());
        type_number(&mut runtime, "plugins.stub.limit", "12");
        assert!(file(&runtime).ends_with("limit = 9\n"));
        type_number(&mut runtime, "plugins.stub.limit", "7");
        assert_eq!(runtime.state.refused, None);
        assert_eq!(file(&runtime), "# mine\n\n[plugins.stub]\nlimit = 7\n");
        assert!(runtime.state.fleet.plugins.plugins_loading());
        type_in(&mut runtime, "plugins.stub.skip", "a, b");
        assert_eq!(
            file(&runtime),
            "# mine\n\n[plugins.stub]\nskip = [\"a\", \"b\"]\nlimit = 7\n"
        );
    }

    #[test]
    fn a_reload_keeps_what_is_typed_in_a_plugins_setting() {
        let (_root, mut runtime) = open_on("");
        let field = index(&runtime, "plugins.stub.skip");
        runtime.state.fields[field].input = Input::Text(Box::new(TextEdit::new("a")));
        runtime.state.read();
        assert_eq!(runtime.state.fields[field].typed().as_deref(), Some("a"));
    }

    #[test]
    fn one_theme_is_picked_until_the_user_splits_it() {
        let (_root, mut runtime) = open_on("");
        install_themes(&runtime);
        runtime.update(|state, _| {
            state.read();
            state.page = Page::Appearance;
        });
        runtime.frame(1.0);
        let pick = |runtime: &mut Runtime<Settings>, id: &str, name: &str| {
            click(runtime, &format!("{id}-trigger"));
            runtime.key(Key::Text(name.into()).into());
            runtime.frame(1.0);
            runtime.key(Key::Enter.into());
            runtime.frame(1.0);
            assert_eq!(runtime.state.refused, None);
            file(runtime)
        };
        assert!(runtime.find("theme-light-trigger").is_none());
        assert_eq!(pick(&mut runtime, "theme", "daw"), "theme = \"dawn\"\n");

        click(&mut runtime, SPLIT_THEMES);
        assert_eq!(file(&runtime), "theme = \"light:dawn,dark:dawn\"\n");
        assert!(runtime.find("theme-trigger").is_none());
        assert_eq!(
            pick(&mut runtime, "theme-dark", "dus"),
            "theme = \"light:dawn,dark:dusk\"\n"
        );

        // The system is dark.
        click(&mut runtime, SPLIT_THEMES);
        assert_eq!(file(&runtime), "theme = \"dusk\"\n");
        assert!(runtime.find("theme-trigger").is_some());
    }

    #[test]
    fn resetting_one_of_two_themes_keeps_the_other() {
        let (_root, mut runtime) = open_on("theme = \"light:dawn,dark:dusk\"\n");
        install_themes(&runtime);
        runtime.state.pick_theme(Appearance::Dark, None);
        assert_eq!(runtime.state.refused, None);
        assert_eq!(file(&runtime), "theme = \"light:dawn\"\n");
        runtime.state.pick_theme(Appearance::Light, None);
        assert_eq!(runtime.state.refused, None);
        assert_eq!(
            runtime.state.picked,
            ThemeNames::Split {
                light: None,
                dark: None
            }
        );
    }

    #[test]
    fn the_themes_start_split_as_the_files_have_them() {
        let (_root, mut runtime) = open_on("");
        assert_eq!(runtime.state.picked, ThemeNames::One(None));
        let ghostty = runtime.state.paths.as_ref().unwrap().ghostty_dir.clone();
        std::fs::create_dir_all(&ghostty).unwrap();
        std::fs::write(ghostty.join("config"), "theme = light:dawn,dark:dusk\n").unwrap();
        runtime.state.read();
        assert_eq!(
            runtime.state.picked,
            ThemeNames::parse("light:dawn,dark:dusk")
        );

        let (_root, mut runtime) = open_on("");
        runtime.state.toggle_split_themes();
        assert_eq!(
            runtime.state.picked,
            ThemeNames::Split {
                light: None,
                dark: None
            }
        );
        assert_eq!(file(&runtime), "");
    }

    #[test]
    fn a_theme_list_with_no_themes_says_where_to_put_them() {
        let (_root, mut runtime) = open_on("");
        let mut help_shown = |themes: &[&str]| {
            let themes = themes.iter().map(|name| ComboboxOption::new(*name, *name));
            let themes = themes.collect();
            runtime.update(|state, _| {
                state.page = Page::Appearance;
                state.themes = themes;
                state.lists.clear();
            });
            runtime.frame(1.0);
            click(&mut runtime, "theme-trigger");
            runtime.find("no-themes").is_some()
        };
        assert!(help_shown(&[]));
        assert!(!help_shown(&["dusk"]));
    }

    #[test]
    fn a_click_on_a_licenses_row_shows_its_text_and_another_hides_it() {
        let (_root, mut runtime) = open_on("");
        turn_to(&mut runtime, Page::About);
        assert!(runtime.find("text-license-MIT License").is_none());
        click(&mut runtime, "license-MIT License");
        assert!(runtime.find("text-license-MIT License").is_some());
        click(&mut runtime, "license-MIT License");
        assert!(runtime.find("text-license-MIT License").is_none());
    }

    #[test]
    fn another_window_can_ask_for_about_before_and_after_this_one_opens() {
        let fleet = Fleet::default();
        fleet.config.ask_for_about();
        let mut settings = open(None, test_config(), fleet.clone(), 7);
        assert_eq!(settings.page, Page::About);
        settings.turn_to(Page::General);
        assert!(!settings.take_about_request());
        fleet.config.ask_for_about();
        assert!(settings.take_about_request());
        assert_eq!(settings.page, Page::About);
    }

    #[test]
    fn a_config_that_doesnt_load_is_left_alone() {
        let (_root, mut runtime) = open_on("shel = 1\n");
        type_in(&mut runtime, "jump-command", "j");
        assert!(runtime.state.refused.is_some());
        assert_eq!(file(&runtime), "shel = 1\n");
    }
}
