//! Per-window state, confirmation prompt types, and terminal slot wiring.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use benches_core::clipboard::ClipboardRequest;
use benches_core::config::{self, Config, OptionAsAlt, Paths, Side};
use benches_core::grid::{Grid, Metrics, Surface};
use benches_core::session::{Retarget, Session};
use benches_platform::Link;
use benches_render::TerminalSource;
use benches_widgets::reorder::{List, Reorder};
use benches_widgets::split::{DIVIDER, Edge, Layout};
use rune::{ColorScheme, KeyPlatform, Live, TextEdit, Waker, WindowPlacement};

use crate::contributions::Here;
use crate::dock::DOCK_WIDTH;
use crate::fleet::{Fleet, MAIN_WINDOW, WindowId};
use crate::keymap::{ShortcutHint, check_keys};
use crate::palette_state::Palette;
use crate::secure_input::SecureInput;
use crate::workspace::{Status, Tab, Workspace};

/// A new window's size in points, unless `--window-size` sets the main window's.
pub const WINDOW_SIZE: (f32, f32) = (960.0, 640.0);
pub const MIN_FONT_SIZE: f64 = 6.0;
pub const MAX_FONT_SIZE: f64 = 72.0;

pub const TERMINAL_MARK: u32 = 1;
pub const DRAWER_MARK: u32 = 2;
pub const OVERLAY_MARK: u32 = 3;
/// A split's first pane, with the rest after it. `TERMINAL_MARK` is then the area they share.
pub const PANE_MARK: u32 = 4;

/// Wider than the traffic lights, which sit over the sidebar.
pub const SIDEBAR_WIDTH: f32 = 200.0;
const SIDEBAR_WIDTHS: (f32, f32) = (140.0, 480.0);
/// The collapsed sidebar: narrower than the traffic lights, which sit above its tabs.
pub const RAIL_WIDTH: f32 = 44.0;

/// Asks for a frame without a new view: terminal output only changes the effect slot's pixels.
#[derive(Clone)]
pub struct Repaint {
    pub live: Live<f32>,
    flip: Arc<AtomicBool>,
}

impl Default for Repaint {
    fn default() -> Self {
        Self {
            live: Live::new(0.0),
            flip: Arc::default(),
        }
    }
}

impl Repaint {
    /// Rune ignores a `Live` set that doesn't change its value, so each call flips it.
    pub fn waker(&self, wake: Waker) -> Waker {
        let repaint = self.clone();
        Arc::new(move || {
            let flipped = !repaint.flip.fetch_xor(true, Ordering::Relaxed);
            repaint.live.set(f32::from(flipped));
            wake();
        })
    }
}

/// What can be dragged.
#[derive(Clone)]
pub enum Item {
    /// By its folder.
    Project(PathBuf),
    /// By its session.
    Tab(u64),
    /// A tab held by the grip on its pane in a split.
    Pane(u64),
}

/// A drag that started in this window.
pub struct Dragging {
    pub item: Item,
    /// Where in the item it was grabbed.
    pub grab: [f32; 2],
}

/// What dropping the dragged item now would do in this window.
#[derive(Clone, Copy, PartialEq)]
pub enum Place {
    Reorder(Reorder),
    /// Splits the pane showing this session, taking this side.
    Split(u64, Edge),
    /// Shows the tab alone in the shown project.
    Strip,
    /// Moves the tab to the project at this place in the sidebar.
    Project(usize),
    /// Opens a project for the tab's folder.
    NewProject,
    /// Takes the project in.
    Window,
    /// Gives the project a window of its own.
    NewWindow,
}

/// A tab on its way from another window, to split `pane` once it is here.
pub struct Arriving {
    pub session: u64,
    pub pane: u64,
    pub edge: Edge,
}

/// The find bar over the focused terminal. The actor searches; this only holds the query.
#[derive(Default)]
pub struct Find {
    pub edit: TextEdit,
    pub open: bool,
    /// The session searching, which stops when keys move to another.
    pub session: u64,
    /// The query the session has, so a poll sends only changes.
    pub sent: String,
}

/// The toast saying a reload applied, which waits for the plugins the reload rescans.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ReloadToast {
    #[default]
    Hidden,
    LoadingPlugins,
    Shown {
        until: f64,
    },
}

pub struct State {
    pub waker: Option<Waker>,
    pub repaint: Repaint,
    pub fleet: Fleet,
    pub window: WindowId,
    pub workspace: Workspace,
    pub started: bool,
    /// Session id, and whether there is a scrollbar and a password prompt, last built for the tab
    /// or its split's panes, the drawer and the overlay.
    pub drawn: Vec<(u64, bool, bool)>,
    /// The selected items last scrolled to, as `view::shown_items` lists them.
    pub revealed: Vec<(String, Option<u64>)>,
    /// Sessions showing an attention dot, as the actors raise it without an event.
    pub alerting: Vec<u64>,
    /// The project name the window title was last set for; `Some(None)` is the title with no project.
    pub titled: Option<Option<String>>,
    /// Waiting confirmations, answered newest first; dismissed when keys move elsewhere.
    pub confirms: Vec<Confirm>,
    pub hovered_project: Option<usize>,
    /// The split pane with the pointer near its top, which shows its grip, by session.
    pub grip_shown: Option<u64>,
    pub dragging: Option<Dragging>,
    /// Where an item dragged over this window, from here or another window, would go.
    pub drop_place: Option<Place>,
    pub arriving: Option<Arriving>,
    /// Where the window is on the desktop, which Wayland and tests don't say.
    pub placement: Option<WindowPlacement>,
    pub preedit: String,
    /// Where the caret is, kept out of the view so that a moving cursor doesn't rebuild it.
    pub caret: Live<[f32; 2]>,
    pub caret_size: Option<[f32; 2]>,
    /// The shown tab's, which the git overlay is sized by before its own terminal has any.
    pub metrics: Option<Metrics>,
    pub palette: Palette,
    pub find: Find,
    pub sidebar_hidden: bool,
    pub sidebar_width: f32,
    /// The width every project's dock was dragged to.
    pub dock_width: f32,
    /// Whether the shown dock has the keys, for the view, which can't ask Rune.
    pub dock_focused: bool,
    pub config: Config,
    /// Whether the window shows the dark theme of `config`.
    pub dark: bool,
    /// The system's appearance as the view last saw it, as only the view is told; `poll` applies it.
    pub system_dark: Cell<bool>,
    /// The native appearance last set for the window, which follows the theme's.
    pub color_scheme: Option<ColorScheme>,
    /// Why config.toml wasn't applied, at launch or on the last reload; shown until a reload
    /// succeeds or it is dismissed.
    pub config_error: Option<String>,
    pub reload_toast: ReloadToast,
    /// The plugins' generation this window last showed.
    pub plugins_shown: u64,
    /// Where to grant Full Disk Access, while the notice asking for it shows.
    pub full_disk_access: Option<Link>,
    pub full_disk_access_asked: bool,
    /// Points added to the configured font size by ⌘= and ⌘-; never written to disk.
    pub font_zoom: f64,
    /// Unset in tests and scenes, which then read and write no files.
    pub paths: Option<Paths>,
    pub secure_input: SecureInput,
    /// Whether ⌘ is held, as the window last reported, which turns `!` rows into tray runs.
    pub command_held: bool,
    pub options_held: OptionsHeld,
    /// Typing hid the pointer over the terminals, until it's used.
    pub pointer_hidden: bool,
    /// The list whose items show their digits, as the modifiers that pick from it are held.
    pub digits_shown: Option<List>,
    /// The shortcuts of the modifiers held, which a popup lists until a key is pressed.
    pub shortcut_hints: Vec<ShortcutHint>,
    /// The session and window point of a right-click, whose menu opens once the session says
    /// the program left the click and whether there is a selection to copy.
    pub pending_menu: Option<(u64, (f32, f32))>,
}

/// The Option keys held.
#[derive(Default)]
pub struct OptionsHeld {
    pub left: bool,
    pub right: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            waker: Default::default(),
            repaint: Default::default(),
            fleet: Default::default(),
            window: Default::default(),
            workspace: Default::default(),
            started: Default::default(),
            drawn: Default::default(),
            revealed: Default::default(),
            alerting: Default::default(),
            titled: Default::default(),
            confirms: Default::default(),
            hovered_project: Default::default(),
            grip_shown: Default::default(),
            dragging: Default::default(),
            drop_place: Default::default(),
            arriving: Default::default(),
            placement: Default::default(),
            preedit: Default::default(),
            caret: Live::new([0.0; 2]),
            caret_size: Default::default(),
            metrics: Default::default(),
            palette: Default::default(),
            find: Default::default(),
            sidebar_hidden: Default::default(),
            sidebar_width: SIDEBAR_WIDTH,
            dock_width: DOCK_WIDTH,
            dock_focused: Default::default(),
            config: default_config(),
            dark: true,
            system_dark: Cell::new(true),
            color_scheme: Default::default(),
            config_error: Default::default(),
            reload_toast: Default::default(),
            plugins_shown: Default::default(),
            full_disk_access: Default::default(),
            full_disk_access_asked: Default::default(),
            font_zoom: Default::default(),
            paths: Default::default(),
            secure_input: Default::default(),
            command_held: Default::default(),
            options_held: Default::default(),
            pointer_hidden: Default::default(),
            digits_shown: Default::default(),
            shortcut_hints: Default::default(),
            pending_menu: Default::default(),
        }
    }
}

pub fn clamp_sidebar(width: f32) -> f32 {
    width.clamp(SIDEBAR_WIDTHS.0, SIDEBAR_WIDTHS.1)
}

/// `Config::default`, except that tests must not start the developer's own shell and rc files,
/// and needn't wait for stale progress to drop.
pub fn default_config() -> Config {
    let config = Config::default();
    if cfg!(any(test, feature = "test-support")) {
        Config {
            shell: PathBuf::from("/bin/sh"),
            progress_timeout: Duration::from_secs(1),
            ..config
        }
    } else {
        config
    }
}

/// The config at launch, read before any window opens, as it decides whether they are
/// transparent. A config.toml that fails falls back to the defaults, with the reason.
pub fn load_config(paths: Option<&Paths>) -> (Config, Option<anyhow::Error>) {
    let Some(paths) = paths else {
        return (default_config(), None);
    };
    let (mut config, error) = Config::load(paths, default_config());
    let error = error.or_else(|| check_keys(&config).err());
    if error.is_some() {
        config.keys.clear();
    }
    (config, error)
}

impl State {
    /// Any window but the main one, which closes once its projects are gone.
    pub fn is_torn_off(&self) -> bool {
        self.window != MAIN_WINDOW
    }

    /// A point of this window in desktop pixels, where known.
    pub fn desktop_point(&self, [x, y]: [f32; 2]) -> Option<(i32, i32)> {
        let placement = self.placement?;
        let (left, top) = placement.content_position;
        let pixels = |points: f32| (f64::from(points) * placement.scale).round() as i32;
        Some((left + pixels(x), top + pixels(y)))
    }

    /// The move along its list that dropping the dragged item now would make.
    pub fn reordering(&self) -> Option<Reorder> {
        match self.drop_place {
            Some(Place::Reorder(reorder)) => Some(reorder),
            _ => None,
        }
    }

    /// Whether the held Option picks the character a key types, rather than acting as Alt.
    pub fn option_types(&self) -> bool {
        KeyPlatform::current() == KeyPlatform::Mac
            && match self.config.option_as_alt {
                OptionAsAlt::Both(alt) => !alt,
                OptionAsAlt::One(Side::Left) => !self.options_held.left,
                OptionAsAlt::One(Side::Right) => !self.options_held.right,
            }
    }

    pub fn font_size(&self) -> f64 {
        (self.config.font.size + self.font_zoom).clamp(MIN_FONT_SIZE, MAX_FONT_SIZE)
    }

    pub fn zoom(&mut self, points: f64) {
        let size = (self.font_size() + points).clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        self.font_zoom = size - self.config.font.size;
    }

    /// Whether a program in the terminal with the keys is reading a password.
    pub fn password_prompt(&self) -> bool {
        (self.session()).is_some_and(|session| session.grid().password_input)
    }

    /// Secure input is on for the user's choice or a password prompt, only while this window has focus.
    pub fn secure_input_wanted(&self) -> bool {
        let password_prompt = self.config.auto_secure_input && self.password_prompt();
        self.workspace.window_focused && (self.secure_input.manual || password_prompt)
    }

    pub fn sync_secure_input(&mut self) -> bool {
        let wanted = self.secure_input_wanted();
        self.secure_input.set(wanted)
    }

    pub fn shown_split(&self) -> Option<&Layout<u64>> {
        self.workspace.project()?.shown_split()
    }

    /// Whether the sidebar shows as the rail, its width and its side padding.
    pub fn sidebar_metrics(&self) -> (bool, f32, f32) {
        let rail = self.sidebar_hidden && self.workspace.projects.len() > 1;
        match (self.sidebar_hidden, rail) {
            (false, _) => (rail, self.sidebar_width, 8.0),
            (true, true) => (rail, RAIL_WIDTH, 6.0),
            (true, false) => (rail, 0.0, 0.0),
        }
    }

    pub fn here(&self) -> Here<'_> {
        Here {
            workspace: &self.workspace,
            torn_off: self.is_torn_off(),
            files: &self.palette.files,
        }
    }

    /// The theme the window shows.
    pub fn theme(&self) -> &config::Theme {
        self.config.themes.pick(self.dark)
    }

    /// The session keys go to.
    pub fn session(&self) -> Option<&Session> {
        self.workspace.focused_session()
    }

    pub fn window_waker(&self) -> Waker {
        let waker = self.waker.clone().unwrap_or_else(|| Arc::new(|| {}));
        self.repaint.waker(waker)
    }

    pub fn spawn_tab(&self, title: &str, command: Option<&str>, cwd: &Path) -> Tab {
        let retarget = Retarget::new(self.window_waker());
        let mut tab = match Session::spawn(command, cwd, &self.config, self.dark, retarget.waker())
        {
            Ok(session) => {
                let mut tab = Tab::new(title, session);
                tab.retarget = Some(retarget);
                tab
            }
            Err(error) => {
                let message = format!("failed to start {title}: {error:#}");
                let mut tab = Tab::new(title, Session::fixture(Grid::message(&message)));
                tab.status = Status::Failed(format!("{error:#}"));
                tab
            }
        };
        tab.command = command.map(str::to_owned);
        tab.cwd = Some(cwd.to_owned());
        tab
    }

    pub fn active_root(&self) -> Option<PathBuf> {
        self.workspace.project().map(|project| project.root.clone())
    }
}

impl TerminalSource for State {
    fn font(&self) -> (&config::FontConfig, f64) {
        (&self.config.font, self.font_size())
    }

    fn resize(&self, mark: u32, size: (f32, f32), metrics: Metrics) {
        // Hidden tabs share the visible area, as closed tray processes share the drawer's, so they are sized too.
        let workspace = &self.workspace;
        let surface = Surface::fit(size, metrics);
        match mark {
            OVERLAY_MARK => workspace
                .overlay_sessions()
                .for_each(|session| session.resize(surface)),
            DRAWER_MARK => workspace
                .tray_sessions()
                .for_each(|session| session.resize(surface)),
            TERMINAL_MARK => {
                for project in &workspace.projects {
                    for session in project.tabs.iter().map(|tab| &tab.session) {
                        let id = session.id();
                        let pane = project
                            .split_of(id)
                            .and_then(|split| split.pane_size(id, size, DIVIDER * metrics.scale));
                        session.resize(pane.map_or(surface, |size| Surface::fit(size, metrics)));
                    }
                }
            }
            // The whole area's mark sizes a split's panes, the hidden splits' too.
            _ => {}
        }
    }

    fn place_pointer(&self, mark: u32, x: f32, y: f32) {
        if let Some(session) = self.drawn_session(mark) {
            session.place_pointer(x, y);
        }
    }

    fn waker(&self) -> Waker {
        self.window_waker()
    }

    /// The drawer's terminal sits on an opaque panel. A translucent overlay's panel draws the
    /// background, as a second one here would stack with it.
    /// A split's panes draw their own backgrounds over the area they share.
    fn background_alpha(&self, mark: u32) -> f32 {
        match mark {
            DRAWER_MARK => 1.0,
            OVERLAY_MARK if self.config.overlay_translucent() => 0.0,
            OVERLAY_MARK => 1.0,
            TERMINAL_MARK if self.shown_split().is_some() => 0.0,
            _ => self.config.background_opacity,
        }
    }

    fn drawn_session(&self, mark: u32) -> Option<&Session> {
        let workspace = &self.workspace;
        match mark {
            OVERLAY_MARK => workspace.overlay_session(),
            DRAWER_MARK => workspace
                .project()
                // Not `drawer_session`, which is gone once closing starts, so the drawer slides out showing its process.
                .and_then(|project| project.tray.get(project.drawer))
                .map(|tab| &tab.session),
            TERMINAL_MARK => workspace
                .active_session()
                .filter(|_| self.shown_split().is_none()),
            _ => {
                let pane = mark.checked_sub(PANE_MARK)? as usize;
                workspace.session_by_id(*self.shown_split()?.panes().get(pane)?)
            }
        }
    }
}

pub enum Confirm {
    /// The session that refused a paste, and the text.
    Paste { session: u64, text: String },
    /// A program's OSC 52 write, held until the user agrees to replace the clipboard.
    ClipboardWrite {
        session: u64,
        text: String,
        primary: bool,
    },
    /// A program's clipboard read; it stays blocked until this is answered, even when refused.
    ClipboardRead {
        session: u64,
        read: ClipboardRequest,
    },
    /// The session whose close waits, and the program it would end, where known.
    Close {
        session: u64,
        program: Option<String>,
    },
    /// A project's close, held whichever tab or project is focused until it is answered, and the
    /// names of its tabs that run a program.
    CloseProject { root: PathBuf, running: Vec<String> },
    /// Quitting the app, which ends every window's programs, and the names of the tabs that run
    /// one in this window.
    Quit { running: Vec<String> },
}

impl Confirm {
    pub fn session(&self) -> Option<u64> {
        match self {
            Self::Paste { session, .. }
            | Self::ClipboardWrite { session, .. }
            | Self::ClipboardRead { session, .. }
            | Self::Close { session, .. } => Some(*session),
            Self::CloseProject { .. } | Self::Quit { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use benches_platform::SECURE_INPUT_SUPPORTED;

    use super::*;
    use crate::workspace::Project;

    fn focused_state() -> State {
        let mut state = State::default();
        let tab = Tab::new("shell", Session::fixture(Grid::default()));
        (state.workspace).add_project(Project::new("/fixture".into(), vec![tab]));
        state.workspace.set_window_focused(true);
        state
    }

    #[test]
    fn a_password_prompt_turns_secure_input_on_until_it_ends() {
        let mut state = focused_state();
        let password = Grid {
            password_input: true,
            ..Grid::default()
        };
        state.session().unwrap().publish_fixture(password);
        assert!(state.secure_input_wanted());
        assert_eq!(state.sync_secure_input(), SECURE_INPUT_SUPPORTED);
        assert_eq!(state.secure_input.enabled, SECURE_INPUT_SUPPORTED);
        state.session().unwrap().publish_fixture(Grid::default());
        assert!(!state.secure_input_wanted());
        assert_eq!(state.sync_secure_input(), SECURE_INPUT_SUPPORTED);
        assert!(!state.secure_input.enabled);
    }

    #[test]
    fn auto_secure_input_can_be_turned_off() {
        let mut state = focused_state();
        state.config.auto_secure_input = false;
        let password = Grid {
            password_input: true,
            ..Grid::default()
        };
        state.session().unwrap().publish_fixture(password);
        assert!(!state.secure_input_wanted());
        assert!(!state.sync_secure_input());
        assert!(!state.secure_input.enabled);
    }
}
