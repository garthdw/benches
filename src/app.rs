use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use benches_core::terminal_input::key::Mods as VtMods;
use rune::{
    App, AppSpec, Chrome, ClipboardContent, ColorScheme, FileDialogOptions, Ime, Key, KeyEvent,
    KeyPlatform, KeyboardDispatch, Live, MenuItem, Modifier, Mods, PointerDispatch, PopupItem,
    PopupMenu, PrewarmEffects, Tx, WakeKey, Waker, WindowPlacement,
};

use crate::drag::{Arriving, Dragging, Place};
use crate::find::{Find, open_find, poll_find};
use crate::input::caret_rect;
use crate::keymap::{
    COPY, Command, Matched, PASTE, ShortcutHint, digit_list, is_plugin_command, pressed, shortcut,
    shortcut_hints,
};
use crate::palette::{
    Palette, open_palette, poll_busy, poll_folders, poll_history, poll_loading, poll_page,
    poll_page_query, poll_prefix, poll_selection, run_plugin_command,
};
use crate::panel::{self, DOCK_WIDTH, clamp_dock, poll_panels};
use crate::plugins::poll_plugins;
use crate::render::{TerminalCompositor, TerminalSource};
use crate::reorder::List;
use crate::secure_input::SecureInput;
use crate::split::{DIVIDER, Layout};
use crate::view::{
    DRAWER_MARK, OVERLAY_MARK, PANE_MARK, SIDEBAR_WIDTH, TERMINAL_MARK, clamp_sidebar, shown_items,
    view, window_title,
};
use crate::windows::{
    Fleet, MAIN_WINDOW, ReloadToast, WindowId, adopt_config, adopt_projects,
    move_tab_to_new_window, move_to_main_window, move_to_new_window, on_close, on_close_request,
    on_quit, on_quit_request, open_about, open_settings, poll_appearance, poll_reload_toast,
    quit_waits, reload_config,
};
use crate::workspace::{Project, SavedWorkspace, Slot, Status, Tab, Workspace};
use anyhow::Context;
use benches_core::LogErr;
use benches_core::clipboard::ClipboardRequest;
use benches_core::config::{self, OptionAsAlt, Side};
use benches_core::grid::{ECHO_WAIT, Grid, Metrics, Surface};
use benches_core::link::{Opener, opener};
use benches_core::process::{quote, run_until_exit};
use benches_core::protocol::{Event, Scroll, Visibility};
use benches_core::session::{Attention, Retarget, Session};
use benches_core::terminal_input::open_link;
use benches_platform::Link;
use benches_platform::notify::{self, Notification};

/// Asks for a frame without a new view: terminal output only changes the effect slot's pixels.
#[derive(Clone)]
pub(crate) struct Repaint {
    pub(crate) live: Live<f32>,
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
    fn waker(&self, wake: Waker) -> Waker {
        let repaint = self.clone();
        Arc::new(move || {
            let flipped = !repaint.flip.fetch_xor(true, Ordering::Relaxed);
            repaint.live.set(f32::from(flipped));
            wake();
        })
    }
}

pub(crate) struct State {
    pub(crate) waker: Option<Waker>,
    pub(crate) repaint: Repaint,
    pub(crate) fleet: Fleet,
    pub(crate) window: WindowId,
    pub(crate) workspace: Workspace,
    pub(crate) started: bool,
    /// Session id and scrollbar presence last built for the tab or its split's panes, the drawer
    /// and the overlay.
    pub(crate) drawn: Vec<(u64, bool)>,
    /// The selected items last scrolled to, as `view::shown_items` lists them.
    pub(crate) revealed: Vec<(String, Option<u64>)>,
    /// Sessions showing an attention dot, as the actors raise it without an event.
    pub(crate) alerting: Vec<u64>,
    /// The project name the window title was last set for; `Some(None)` is the title with no project.
    pub(crate) titled: Option<Option<String>>,
    /// Waiting confirmations, answered newest first; dismissed when keys move elsewhere.
    pub(crate) confirms: Vec<Confirm>,
    pub(crate) hovered_project: Option<usize>,
    /// The split pane with the pointer near its top, which shows its grip, by session.
    pub(crate) grip_shown: Option<u64>,
    pub(crate) dragging: Option<Dragging>,
    /// Where an item dragged over this window, from here or another window, would go.
    pub(crate) drop_place: Option<Place>,
    pub(crate) arriving: Option<Arriving>,
    /// Where the window is on the desktop, which Wayland and tests don't say.
    pub(crate) placement: Option<WindowPlacement>,
    pub(crate) preedit: String,
    /// Where the caret is, kept out of the view so that a moving cursor doesn't rebuild it.
    pub(crate) caret: Live<[f32; 2]>,
    pub(crate) caret_size: Option<[f32; 2]>,
    /// The shown tab's, which the git overlay is sized by before its own terminal has any.
    pub(crate) metrics: Option<Metrics>,
    pub(crate) palette: Palette,
    pub(crate) find: Find,
    pub(crate) sidebar_hidden: bool,
    pub(crate) sidebar_width: f32,
    /// The width every project's dock was dragged to.
    pub(crate) dock_width: f32,
    /// Whether the shown dock has the keys, for the view, which can't ask Rune.
    pub(crate) dock_focused: bool,
    pub(crate) config: config::Config,
    /// Whether the window shows the dark theme of `config`.
    pub(crate) dark: bool,
    /// The system's appearance as the view last saw it, as only the view is told; `poll` applies it.
    pub(crate) system_dark: Cell<bool>,
    /// The native appearance last set for the window, which follows the theme's.
    pub(crate) color_scheme: Option<ColorScheme>,
    /// Why config.toml wasn't applied, at launch or on the last reload; shown until a reload
    /// succeeds or it is dismissed.
    pub(crate) config_error: Option<String>,
    pub(crate) reload_toast: ReloadToast,
    /// The plugins' generation this window last showed.
    pub(crate) plugins_shown: u64,
    /// Where to grant Full Disk Access, while the notice asking for it shows.
    pub(crate) full_disk_access: Option<Link>,
    pub(crate) full_disk_access_asked: bool,
    /// Points added to the configured font size by ⌘= and ⌘-; never written to disk.
    pub(crate) font_zoom: f64,
    /// Unset in tests and scenes, which then read and write no files.
    pub(crate) paths: Option<config::Paths>,
    pub(crate) secure_input: SecureInput,
    /// Whether ⌘ is held, as the window last reported, which turns `!` rows into tray runs.
    pub(crate) command_held: bool,
    pub(crate) options_held: OptionsHeld,
    /// Typing hid the pointer over the terminals, until it's used.
    pub(crate) pointer_hidden: bool,
    /// The list whose items show their digits, as the modifiers that pick from it are held.
    pub(crate) digits_shown: Option<List>,
    /// The shortcuts of the modifiers held, which a popup lists until a key is pressed.
    pub(crate) shortcut_hints: Vec<ShortcutHint>,
    /// The session and window point of a right-click, whose menu opens once the session says
    /// the program left the click and whether there is a selection to copy.
    pub(crate) pending_menu: Option<(u64, (f32, f32))>,
}

/// The Option keys held.
#[derive(Default)]
pub(crate) struct OptionsHeld {
    left: bool,
    right: bool,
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

/// `Config::default`, except that tests must not start the developer's own shell and rc files,
/// and needn't wait for stale progress to drop.
pub(crate) fn default_config() -> config::Config {
    let config = config::Config::default();
    if cfg!(test) {
        config::Config {
            shell: PathBuf::from("/bin/sh"),
            progress_timeout: Duration::from_secs(1),
            ..config
        }
    } else {
        config
    }
}

impl State {
    /// Any window but the main one, which closes once its projects are gone.
    pub(crate) fn is_torn_off(&self) -> bool {
        self.window != MAIN_WINDOW
    }

    /// A point of this window in desktop pixels, where known.
    pub(crate) fn desktop_point(&self, [x, y]: [f32; 2]) -> Option<(i32, i32)> {
        let placement = self.placement?;
        let (left, top) = placement.content_position;
        let pixels = |points: f32| (f64::from(points) * placement.scale).round() as i32;
        Some((left + pixels(x), top + pixels(y)))
    }

    /// Whether the held Option picks the character a key types, rather than acting as Alt.
    fn option_types(&self) -> bool {
        KeyPlatform::current() == KeyPlatform::Mac
            && match self.config.option_as_alt {
                OptionAsAlt::Both(alt) => !alt,
                OptionAsAlt::One(Side::Left) => !self.options_held.left,
                OptionAsAlt::One(Side::Right) => !self.options_held.right,
            }
    }

    pub(crate) fn font_size(&self) -> f64 {
        (self.config.font.size + self.font_zoom).clamp(MIN_FONT_SIZE, MAX_FONT_SIZE)
    }

    pub(crate) fn zoom(&mut self, points: f64) {
        let size = (self.font_size() + points).clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        self.font_zoom = size - self.config.font.size;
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

const CLOSED_TABS: WakeKey = WakeKey::new(6);
const MIN_FONT_SIZE: f64 = 6.0;
const MAX_FONT_SIZE: f64 = 72.0;

impl State {
    pub(crate) fn shown_split(&self) -> Option<&Layout<u64>> {
        self.workspace.project()?.shown_split()
    }

    /// The theme the window shows.
    pub(crate) fn theme(&self) -> &config::Theme {
        self.config.themes.pick(self.dark)
    }

    /// The session keys go to.
    pub(crate) fn session(&self) -> Option<&Session> {
        self.workspace.focused_session()
    }

    pub(crate) fn window_waker(&self) -> Waker {
        let waker = self.waker.clone().unwrap_or_else(|| Arc::new(|| {}));
        self.repaint.waker(waker)
    }

    pub(crate) fn spawn_tab(&self, title: &str, command: Option<&str>, cwd: &Path) -> Tab {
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

    pub(crate) fn active_root(&self) -> Option<PathBuf> {
        self.workspace.project().map(|project| project.root.clone())
    }
}

/// Opens a tab in the active project, running in `cwd`, else the project's folder.
pub(crate) fn open_tab(state: &mut State, title: &str, command: Option<&str>, cwd: Option<&Path>) {
    if let Some(root) = state.active_root() {
        let tab = state.spawn_tab(title, command, cwd.unwrap_or(&root));
        state.workspace.add_tab(tab);
    }
}

/// Previews a file clicked in `session` in Quick Look, where the platform has it, else opens it.
fn open_clicked(
    state: &mut State,
    tx: &mut Tx,
    session: u64,
    path: PathBuf,
    line: Option<u32>,
    preview: bool,
) {
    if !(preview && tx.quick_look_path(&path).is_ok()) {
        open_file(state, session, path, line);
    }
}

/// Opens a text file clicked in `session` with `editor-command`, and an image or PDF in its default
/// app. Anything else is only shown in the file manager, because opening it could launch a program
/// the output named.
fn open_file(state: &mut State, session: u64, path: PathBuf, line: Option<u32>) {
    let command = match opener(&path) {
        Opener::Editor => state.config.editor_command(&path, line),
        Opener::DefaultApp(document) => return open_link(Link::Document(document)),
        Opener::FileManager => None,
    };
    let (Some(command), Some(root)) = (command, state.active_root()) else {
        return open_link(Link::File(path));
    };
    if !state.config.editor_in_tab {
        let shell = state.config.shell.clone();
        std::thread::spawn(move || run_until_exit(&shell, &command, &root).log_err("open file"));
        return;
    }
    let title = path.file_name().unwrap_or_default().to_string_lossy();
    let mut tab = state.spawn_tab(&title, Some(&command), &root);
    tab.opened_from = Some(session);
    state.workspace.hide_overlay();
    state.workspace.add_tab(tab);
}

/// Closes the tab of an editor that `open_file` started, going back to where the file was clicked
/// if the editor was still in view.
fn close_editor(state: &mut State, index: usize, opened_from: u64) {
    let shown = (state.workspace.project()).is_some_and(|project| project.active_tab == index);
    state.workspace.take_tab(index);
    if shown {
        state.workspace.reveal(opened_from);
    }
}

/// Moves the active project to `root`, taking the focused shell along if it waits at its prompt.
/// Other tabs keep their folder. A project already at `root` is selected instead.
pub(crate) fn move_project(state: &mut State, root: &Path) {
    if state.workspace.project_index(root).is_none()
        && let Some((_, tab)) = state.workspace.focused_tab()
    {
        move_waiting_shell(state, tab, root);
    }
    state.workspace.change_root(root.to_owned());
}

/// `move_project`, except that a project already at `root` takes in the active one's tabs.
pub(crate) fn merge_project(state: &mut State, root: &Path) {
    if let Some((_, tab)) = state.workspace.focused_tab() {
        move_waiting_shell(state, tab, root);
    }
    state.workspace.merge_into_root(root.to_owned());
}

/// Moves the selected tab to the project for `root`, its shell too if it waits at its prompt.
pub(crate) fn move_active_tab(state: &mut State, root: &Path) {
    if let Some(tab) = state.workspace.project().and_then(Project::active_tab) {
        move_waiting_shell(state, tab, root);
    }
    state.workspace.move_active_tab_to_root(root.to_owned());
}

/// Has the shell in `tab` `cd` to `root` if it waits at its prompt.
fn move_waiting_shell(state: &State, tab: &Tab, root: &Path) {
    if tab.status == Status::Running
        && !tab.runs_program()
        && let Some(root) = root.to_str()
    {
        // Ctrl+U clears what was typed, and the leading space keeps the line out of the history
        // of shells that skip such lines.
        let line = format!("\x15 cd {}\r", quote(&state.config.shell, root));
        tab.session.key(crate::input::raw_text(line));
    }
}

/// Runs in `cwd`, else the focused shell's folder, so a command typed for a subfolder works there,
/// else the project's folder.
pub(crate) fn open_tray(state: &mut State, command: &str, cwd: Option<&Path>) {
    let Some(root) = state.active_root() else {
        return;
    };
    let cwd = cwd
        .map(Path::to_owned)
        .or_else(|| state.session().and_then(Session::cwd))
        .unwrap_or(root);
    let tab = state.spawn_tab(
        &benches_core::history::flattened(command),
        Some(command),
        &cwd,
    );
    state.workspace.add_tray(tab);
}

/// Stops a running tray process first and respawns it from `poll` once it exits.
fn restart_tray(state: &mut State, index: usize) {
    let Some(tab) = state.workspace.tray_mut(index) else {
        return;
    };
    if tab.status == Status::Running {
        tab.restart = true;
        tab.stop();
    } else {
        respawn(state, state.workspace.active, Slot::Tray(index));
    }
}

/// Starts the tab or tray process at `slot` afresh, with the command and folder it had.
fn respawn(state: &mut State, project: usize, slot: Slot) {
    let Some(project_ref) = state.workspace.projects.get(project) else {
        return;
    };
    let Some(old) = project_ref.tab(slot) else {
        return;
    };
    let cwd = old.cwd.clone().unwrap_or_else(|| project_ref.root.clone());
    let tab = state.spawn_tab(&old.title, old.command.as_deref(), &cwd);
    state.workspace.replace(project, slot, tab);
}

/// Starts a restored project's tabs once it is first shown; its tray waits for Restart.
fn launch_active(state: &mut State) {
    let active = state.workspace.active;
    let Some(project) = state.workspace.projects.get_mut(active) else {
        return;
    };
    if project.launched {
        return;
    }
    project.launched = true;
    // Tabs another window handed over may already run beside the restored ones.
    let waiting: Vec<usize> = (project.tabs.iter().enumerate())
        .filter(|(_, tab)| tab.awaits_launch())
        .map(|(index, _)| index)
        .collect();
    for index in waiting {
        respawn(state, active, Slot::Tab(index));
    }
}

fn load_layout(state: &mut State) {
    let Some(paths) = &state.paths else {
        return;
    };
    let path = paths.state();
    let saved = config::read_optional(&path).and_then(|json| {
        json.map(|json| serde_json::from_str::<SavedWorkspace>(&json))
            .transpose()
            .with_context(|| format!("parse {}", path.display()))
    });
    if let Some(Some(saved)) = saved.log_err("restore layout") {
        state.sidebar_hidden = saved.sidebar_hidden;
        state.sidebar_width = saved.sidebar_width.map_or(SIDEBAR_WIDTH, clamp_sidebar);
        state.dock_width = saved.dock_width.map_or(DOCK_WIDTH, clamp_dock);
        state.full_disk_access_asked = saved.full_disk_access_asked;
        state.workspace = Workspace::restore(saved);
    }
}

/// Either answer is final, so the notice shows only once.
pub(crate) fn answer_full_disk_access(state: &mut State, open_settings: bool) {
    let Some(settings) = state.full_disk_access.take() else {
        return;
    };
    state.full_disk_access_asked = true;
    if open_settings {
        std::thread::spawn(move || {
            benches_platform::open(&settings).log_err("open Full Disk Access settings");
        });
    }
    save_layout(state).log_err("save layout");
}

pub(crate) fn save_layout(state: &State) -> anyhow::Result<()> {
    let Some(paths) = &state.paths else {
        return Ok(());
    };
    let mut layout = state.workspace.snapshot(state.sidebar_hidden);
    layout.full_disk_access_asked = state.full_disk_access_asked;
    layout.sidebar_width = Some(state.sidebar_width).filter(|width| *width != SIDEBAR_WIDTH);
    layout.dock_width = Some(state.dock_width).filter(|width| *width != DOCK_WIDTH);
    let Some(layout) = state.fleet.deposit(state.window, layout) else {
        return Ok(());
    };
    let json = serde_json::to_string_pretty(&layout)?;
    config::replace_file(&paths.state(), &json)
}

pub(crate) fn tray_action(state: &mut State, index: usize, picked: Option<&str>) {
    match picked {
        Some("restart") => restart_tray(state, index),
        Some("stop") => {
            if let Some(tab) = state.workspace.tray_mut(index) {
                tab.stop();
            }
        }
        Some("remove") => {
            let open = state
                .workspace
                .project()
                .is_some_and(|project| project.drawer_shows(index));
            if !open {
                state.workspace.toggle_drawer(index);
            }
            state.workspace.focus_drawer(true);
            request_close(state);
        }
        _ => {}
    }
}

pub(crate) enum Confirm {
    /// The session that refused a paste, and the text.
    Paste { session: u64, text: String },
    /// A program's OSC 52 write, held until the user agrees to replace the clipboard.
    ClipboardWrite { session: u64, text: String },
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
    pub(crate) fn session(&self) -> Option<u64> {
        match self {
            Self::Paste { session, .. }
            | Self::ClipboardWrite { session, .. }
            | Self::ClipboardRead { session, .. }
            | Self::Close { session, .. } => Some(*session),
            Self::CloseProject { .. } | Self::Quit { .. } => None,
        }
    }
}

/// A repeated request replaces the pending one of its kind and becomes the newest.
pub(crate) fn push_confirm(confirms: &mut Vec<Confirm>, confirm: Confirm) {
    confirms.retain(|pending| {
        pending.session() != confirm.session()
            || std::mem::discriminant(pending) != std::mem::discriminant(&confirm)
    });
    confirms.push(confirm);
}

/// Closes the focused tab or drawer process, first asking if a program is running in it.
fn request_close(state: &mut State) {
    let Some((_, tab)) = state.workspace.focused_tab() else {
        return;
    };
    if tab.runs_program() {
        let session = tab.session.id();
        let program = tab.session.program_name();
        push_confirm(&mut state.confirms, Confirm::Close { session, program });
    } else {
        close_focused(state);
    }
}

/// Closes the tab running `session`, leaving the shown tab as it is unless a program is running
/// in the closing one, which then shows to ask first.
pub(crate) fn request_close_tab(state: &mut State, session: u64) {
    let Some(tab) = (state.workspace.projects.iter())
        .flat_map(|project| &project.tabs)
        .find(|tab| tab.session.id() == session)
    else {
        return;
    };
    if tab.runs_program() {
        state.workspace.reveal(session);
        request_close(state);
    } else {
        (state.workspace).close_tab(session, state.config.close_tab_focus);
    }
}

fn close_focused(state: &mut State) {
    match state.workspace.focused_tab() {
        Some((Slot::Tab(_), tab)) => {
            let session = tab.session.id();
            (state.workspace).close_tab(session, state.config.close_tab_focus);
        }
        Some((Slot::Tray(index), _)) => state.workspace.remove_tray(index),
        Some((Slot::Overlay, tab)) => {
            let session = tab.session.id();
            state.workspace.drop_overlay(session);
        }
        None => {}
    }
}

/// Closes project `index`, first asking if a program is running in any of its processes.
pub(crate) fn request_close_project(state: &mut State, index: usize) {
    let Some(project) = state.workspace.projects.get(index) else {
        return;
    };
    let running = project.running_names();
    if running.is_empty() {
        state.workspace.close_project(index);
    } else {
        let root = project.root.clone();
        push_confirm(&mut state.confirms, Confirm::CloseProject { root, running });
    }
}

/// A second read while one waits is refused, so the program is never left with two to answer.
fn asks_to_read(confirms: &[Confirm], session: u64) -> bool {
    confirms
        .iter()
        .any(|confirm| matches!(confirm, Confirm::ClipboardRead { session: asking, .. } if *asking == session))
}

/// Hands the program its clipboard once the UI has read it.
fn read_clipboard_for(tx: &mut Tx, session: u64, read: ClipboardRequest) {
    tx.read_clipboard(
        move |state: &mut State, content: &ClipboardContent, _: &mut Tx| {
            answer_clipboard_read(state, session, read, Some(content.text().to_owned()));
        },
    );
}

/// Drops the confirms `keep` turns down, refusing their clipboard reads. Answers whether any went.
pub(crate) fn dismiss_confirms(
    state: &mut State,
    keep: impl Fn(&Workspace, &Confirm) -> bool,
) -> bool {
    let (kept, dismissed): (Vec<_>, Vec<_>) = std::mem::take(&mut state.confirms)
        .into_iter()
        .partition(|confirm| keep(&state.workspace, confirm));
    state.confirms = kept;
    let any = !dismissed.is_empty();
    for confirm in dismissed {
        if let Confirm::ClipboardRead { session, read } = confirm {
            answer_clipboard_read(state, session, read, None);
        }
    }
    any
}

fn answer_clipboard_read(
    state: &State,
    session: u64,
    read: ClipboardRequest,
    text: Option<String>,
) {
    if let Some(session) = state.workspace.session_by_id(session) {
        session.clipboard_reply(read, text);
    }
}

pub(crate) fn resolve_confirm(state: &mut State, index: usize, confirmed: bool, tx: &mut Tx) {
    if index >= state.confirms.len() {
        return;
    }
    let confirm = state.confirms.remove(index);
    let active = confirm.session() == state.session().map(Session::id);
    match confirm {
        Confirm::ClipboardRead { session, read } => {
            if confirmed && active {
                read_clipboard_for(tx, session, read);
            } else {
                answer_clipboard_read(state, session, read, None);
            }
        }
        _ if !confirmed => {}
        Confirm::Quit { .. } => tx.quit(),
        Confirm::CloseProject { root, .. } => {
            if let Some(index) = state.workspace.project_index(&root) {
                state.workspace.close_project(index);
            }
        }
        _ if !active => {}
        Confirm::ClipboardWrite { text, .. } => tx.copy(text),
        Confirm::Paste { text, .. } => {
            if let Some(session) = state.session() {
                session.paste(text, true);
            }
        }
        Confirm::Close { .. } => close_focused(state),
    }
}

/// Starts the git command in the project's folder the first time, and after it has ended.
fn toggle_git(state: &mut State) {
    let (Some(project), Some(command)) = (state.workspace.project(), state.config.git_command())
    else {
        return;
    };
    if project.overlay_open {
        state.workspace.hide_overlay();
        return;
    }
    let running = project
        .overlay
        .as_ref()
        .is_some_and(|tab| tab.status == Status::Running);
    let tab = (!running).then(|| state.spawn_tab("git", Some(command), &project.root));
    state.workspace.show_overlay(tab);
}

fn toggle_last_drawer(state: &mut State) {
    if let Some(project) = state.workspace.project() {
        let index = project.drawer.min(project.tray.len().saturating_sub(1));
        state.workspace.toggle_drawer(index);
    }
}

pub(crate) fn open_project(state: &mut State, root: PathBuf) {
    if let Some(index) = state.workspace.project_index(&root) {
        state.workspace.select_project(index);
        return;
    }
    let tabs = state
        .config
        .tabs
        .iter()
        .map(|spec| state.spawn_tab(&spec.title, spec.command.as_deref(), &root))
        .collect();
    state.workspace.add_project(Project::new(root, tabs));
}

fn pick_folder(tx: &mut Tx, directory: Option<PathBuf>, replace_active: bool) {
    let options = FileDialogOptions {
        title: if replace_active {
            "Change project folder"
        } else {
            "Open project"
        }
        .into(),
        directory,
        ..FileDialogOptions::default()
    };
    tx.open_folder(options, move |state: &mut State, result, _| match result {
        Ok(Some(root)) if replace_active => state.workspace.change_root(root),
        Ok(Some(root)) => open_project(state, root),
        Ok(None) => {}
        Err(error) => eprintln!("benches: open folder: {error}"),
    });
}

fn scroll(state: &State, scroll: Scroll) {
    if let Some(session) = state.session() {
        session.scroll(scroll);
    }
}

pub(crate) fn run_command(state: &mut State, command: Command, tx: &mut Tx) {
    match command {
        Command::NewShell => open_tab(state, "shell", None, None),
        Command::ToggleGit => toggle_git(state),
        Command::OpenProject => {
            pick_folder(tx, Some(state.config.working_directory.clone()), false)
        }
        Command::ChangeFolder => pick_folder(tx, None, true),
        Command::MoveTabToNewWindow => {
            if let Some(session) = state.workspace.active_session().map(Session::id) {
                move_tab_to_new_window(state, session, None);
            }
        }
        Command::MoveToNewWindow => move_to_new_window(state, state.workspace.active, None),
        Command::MoveToMainWindow => move_to_main_window(state, state.workspace.active),
        Command::MergeIntoMain => tx.close_window(),
        Command::Palette => open_palette(state, tx),
        Command::Find => open_find(state, tx),
        Command::ToggleSidebar => state.sidebar_hidden = !state.sidebar_hidden,
        Command::ToggleDrawer => toggle_last_drawer(state),
        Command::FocusPanel => panel::cycle_focus(state, tx),
        Command::CloseTab => request_close(state),
        Command::ReopenTab => state.workspace.reopen_tab(),
        Command::ToggleSecureInput => {
            state.secure_input.manual = !state.secure_input.manual;
            state.sync_secure_input();
        }
        Command::ZoomIn => state.zoom(1.0),
        Command::ZoomOut => state.zoom(-1.0),
        Command::ZoomReset => state.font_zoom = 0.0,
        Command::PrevTab => state.workspace.cycle_tab(-1),
        Command::NextTab => state.workspace.cycle_tab(1),
        Command::PrevPrompt => scroll(state, Scroll::Prompts(-1)),
        Command::NextPrompt => scroll(state, Scroll::Prompts(1)),
        Command::ScrollPageUp => scroll(state, Scroll::Pages(-1)),
        Command::ScrollPageDown => scroll(state, Scroll::Pages(1)),
        Command::ScrollToTop => scroll(state, Scroll::Top),
        Command::ScrollToBottom => scroll(state, Scroll::Bottom),
        Command::Clear => {
            if let Some(session) = state.session() {
                session.clear();
            }
        }
        Command::SelectAll => {
            if let Some(session) = state.session() {
                session.select_all();
            }
        }
        Command::SelectLastOutput => {
            if let Some(session) = state.session() {
                session.select_last_output();
            }
        }
        Command::Settings => open_settings(state),
        Command::ReloadConfig => reload_config(state, tx),
    }
}

pub(crate) fn poll(state: &mut State, now: f64, tx: &mut Tx) -> bool {
    if !state.started {
        state.started = true;
        load_layout(state);
        if !state.full_disk_access_asked {
            state.full_disk_access = benches_platform::full_disk_access_settings();
        }
        if state.workspace.projects.is_empty() {
            let root = state.config.working_directory.clone();
            let tab = state.spawn_tab("shell", None, &root);
            state.workspace.add_project(Project::new(root, vec![tab]));
        }
    }
    let mut changed = adopt_projects(state) | adopt_config(state, tx);
    changed |= poll_appearance(state, tx);
    let project_name = state.workspace.project().map(|project| &project.name);
    if state.titled.as_ref().map(Option::as_ref) != Some(project_name) {
        tx.set_title(window_title(&state.workspace));
        state.titled = Some(project_name.cloned());
    }
    if state.is_torn_off() && state.workspace.projects.is_empty() {
        tx.close_window();
    }
    launch_active(state);
    let undo_timeout = state.config.undo_timeout.as_secs_f64();
    if let Some(due) = state.workspace.expire_closed_tabs(now, undo_timeout) {
        tx.wake_at_key(CLOSED_TABS, due);
    }
    state.workspace.set_keys_elsewhere(tx.focused().is_some());
    let active = state.session().map(Session::id);
    changed |= poll_selection(state);
    changed |= poll_folders(state, now, tx);
    changed |= poll_prefix(state, now, tx);
    changed |= poll_page_query(state, now, tx);
    changed |= poll_find(state, active);
    changed |= poll_page(state, tx);
    changed |= poll_panels(state, tx);
    changed |= poll_busy(state, tx);
    changed |= poll_loading(state, now, tx);
    changed |= poll_history(state);
    changed |= poll_plugins(state);
    changed |= poll_reload_toast(state, now, tx);
    changed |= dismiss_confirms(state, |workspace, confirm| match confirm {
        Confirm::CloseProject { root, .. } => workspace.project_index(root).is_some(),
        Confirm::Quit { .. } => true,
        _ => confirm.session() == active,
    });
    let mut restarts = Vec::new();
    let mut exits = Vec::new();
    let mut notices = Vec::new();
    let mut opened = Vec::new();
    for tab in state.workspace.tabs_mut() {
        while let Some(event) = tab.session.next_event() {
            match event {
                Event::Copied(text) => tx.copy(text),
                Event::Selected(text) => tx.offer_primary_selection(move |_: &State| text.clone()),
                Event::PastePrimary => {
                    let session = tab.session.id();
                    tx.read_primary_selection(move |state: &mut State, text, _| {
                        if let Some(session) = state.workspace.session_by_id(session) {
                            session.paste(text.unwrap_or_default(), false);
                        }
                    });
                }
                Event::ContextMenu { selected } => {
                    let session = tab.session.id();
                    if let Some((_, at)) = state.pending_menu.take_if(|(id, _)| *id == session) {
                        open_terminal_menu(tx, session, at, selected);
                    }
                }
                Event::PasteRejected(text) if Some(tab.session.id()) == active => {
                    let session = tab.session.id();
                    push_confirm(&mut state.confirms, Confirm::Paste { session, text });
                    changed = true;
                }
                Event::PasteRejected(_) => {}
                Event::ClipboardWrite { text, ask: false } => tx.copy(text),
                Event::ClipboardWrite { text, ask: true } if Some(tab.session.id()) == active => {
                    let session = tab.session.id();
                    push_confirm(
                        &mut state.confirms,
                        Confirm::ClipboardWrite { session, text },
                    );
                    changed = true;
                }
                Event::ClipboardWrite { .. } => {}
                Event::ClipboardRead { read, ask: false } => {
                    read_clipboard_for(tx, tab.session.id(), read);
                }
                Event::ClipboardRead { read, ask: true }
                    if Some(tab.session.id()) == active
                        && !asks_to_read(&state.confirms, tab.session.id()) =>
                {
                    let session = tab.session.id();
                    state
                        .confirms
                        .push(Confirm::ClipboardRead { session, read });
                    changed = true;
                }
                Event::ClipboardRead { read, .. } => tab.session.clipboard_reply(read, None),
                Event::Title(title) => {
                    tab.program_title = Some(title).filter(|title| !title.is_empty());
                    changed = true;
                }
                Event::Exited(status) => {
                    tab.exited(status);
                    if tab.status == Status::Exited {
                        exits.push(tab.session.id());
                    }
                    if tab.restart {
                        restarts.push(tab.session.id());
                    }
                    changed = true;
                }
                Event::CommandFinished { failed } => {
                    changed |= std::mem::replace(&mut tab.command_failed, failed) != failed;
                }
                Event::Hover => changed = true,
                Event::OpenFile {
                    path,
                    line,
                    preview,
                } => opened.push((tab.session.id(), path, line, preview)),
                Event::Progress(progress) => {
                    tab.progress = progress;
                    changed = true;
                }
                Event::ProgramState(state) => {
                    tab.program_state = state;
                    tab.state_changed = Some(Instant::now());
                    changed = true;
                }
                Event::Notify { title, body } => notices.push((tab.session.id(), title, body)),
            }
        }
    }
    for (session, title, body) in notices {
        if let Some((project, slot)) = state.workspace.locate(session)
            && let Some(project) = state.workspace.projects.get(project)
            && let Some(tab) = project.tab(slot)
        {
            // Only a bell has neither; other notifications have a banner that says more.
            if title.is_empty() && body.is_empty() && !state.workspace.window_focused {
                state.fleet.flash(state.window);
            }
            let notification = Notification::new(&project.name, tab.label(), title, body);
            notify::post(session, &notification);
        }
    }
    for session in exits {
        match state.workspace.locate(session) {
            Some((_, Slot::Overlay)) => state.workspace.drop_overlay(session),
            Some((project, Slot::Tab(index))) if project == state.workspace.active => {
                let tab = (state.workspace.project()).and_then(|project| project.tabs.get(index));
                if let Some(opened_from) = tab.and_then(|tab| tab.opened_from) {
                    close_editor(state, index, opened_from);
                }
            }
            _ => {}
        }
    }
    for (session, path, line, preview) in opened {
        open_clicked(state, tx, session, path, line, preview);
        changed = true;
    }
    for session in restarts {
        if let Some((project, slot @ Slot::Tray(_))) = state.workspace.locate(session) {
            respawn(state, project, slot);
        }
    }
    // Kept while the cursor is scrolled out of view, as dropping the caret cancels a composition.
    let grid = state.session().map_or_else(Arc::default, Session::grid);
    if let Some([x, y, width, height]) = caret_rect(&grid) {
        state.caret.set([x, y]);
        let size = [width, height];
        changed |= state.caret_size.replace(size) != Some(size);
    }
    if let Some(metrics) = (state.workspace.active_session())
        .map(|session| session.grid().metrics)
        .filter(|metrics| metrics.cell_width > 0)
    {
        changed |= state.metrics.replace(metrics) != Some(metrics);
    }
    let drawn = |session: Option<&Session>| {
        session.map_or((0, false), |session| {
            (session.id(), session.grid().scrollbar.is_some())
        })
    };
    let panes = state.shown_split().map_or_else(Vec::new, Layout::panes);
    let drawn: Vec<_> = [
        state.workspace.active_session(),
        state.workspace.drawer_session(),
        state.workspace.overlay_session(),
    ]
    .into_iter()
    .chain((panes.into_iter()).map(|pane| state.workspace.session_by_id(pane)))
    .map(drawn)
    .collect();
    changed |= drawn != state.drawn;
    state.drawn = drawn;
    let alerting = || {
        state
            .workspace
            .sessions()
            .filter(|session| session.attention() == Attention::Alert)
            .map(Session::id)
    };
    if !alerting().eq(state.alerting.iter().copied()) {
        state.alerting = alerting().collect();
        changed = true;
    }
    let shown = shown_items(state);
    if shown != state.revealed {
        for item in shown.iter().filter(|item| !state.revealed.contains(item)) {
            tx.scroll_into_view(item.0.clone());
        }
        state.revealed = shown;
        changed = true;
    }
    changed | state.sync_secure_input()
}

pub(crate) fn on_window_focus(state: &mut State, focused: bool, _: &mut Tx) {
    state.workspace.set_window_focused(focused);
    // Modifiers released in another app never reach this window.
    if !focused {
        modifiers_changed(state, Mods::default());
    }
    state.sync_secure_input();
}

/// Whether the view needs rebuilding.
pub(crate) fn modifiers_changed(state: &mut State, mods: Mods) -> bool {
    let shown = state
        .workspace
        .sessions()
        .filter(|session| session.visibility() == Visibility::Shown);
    for session in shown {
        session.modifiers(crate::input::vt_mods(mods));
    }
    let digits = digit_list(mods);
    let command_changed = std::mem::replace(&mut state.command_held, mods.cmd) != mods.cmd;
    let digits_changed = std::mem::replace(&mut state.digits_shown, digits) != digits;
    let plugin_labels = if state.config.keys.keys().any(|id| is_plugin_command(id)) {
        crate::plugins::command_actions(&state.fleet.plugins(), state.here())
            .into_iter()
            .map(|(id, action)| (id, action.label(&state.config.working_directory)))
            .collect()
    } else {
        Vec::new()
    };
    let hints = shortcut_hints(state, mods, plugin_labels);
    let hints_changed = state.shortcut_hints != hints;
    state.shortcut_hints = hints;
    command_changed || digits_changed || hints_changed
}

/// Pastes the clipboard's text into the session once the clipboard answers.
fn paste_clipboard(tx: &mut Tx, session: &Session) {
    session.expect_paste();
    let session = session.id();
    tx.read_clipboard(
        move |state: &mut State, content: &ClipboardContent, _: &mut Tx| {
            if let Some(session) = state.workspace.session_by_id(session) {
                session.paste(content.text().to_owned(), false);
            }
        },
    );
}

/// Ghostty's terminal context menu, which opens on the word or link the right-click selected.
fn open_terminal_menu(tx: &mut Tx, session: u64, at: (f32, f32), selected: bool) {
    let menu = PopupMenu::new()
        .item(PopupItem::new("copy", "Copy").enabled(selected))
        .item(PopupItem::new("paste", "Paste"))
        .separator()
        .item(PopupItem::new("select-all", "Select All"));
    tx.popup_menu(menu, at, move |state: &mut State, picked, tx| {
        let Some(found) = state.workspace.session_by_id(session) else {
            return;
        };
        match picked {
            Some("copy") => found.copy(),
            Some("paste") => paste_clipboard(tx, found),
            Some("select-all") => found.select_all(),
            _ => {}
        }
    });
}

fn run_shortcut(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    match shortcut(state, event, tx) {
        Some(Matched::Handled) => true,
        Some(Matched::Plugin(id)) => run_plugin_command(state, &id, tx),
        None => false,
    }
}

/// `run_shortcut` for the text a focused field's editor would type, from the field's key handler,
/// which runs first. Off macOS an Alt chord, such as the Alt+digit tab chords, isn't a command
/// chord, so it arrives as text. Other keys are left to the field before `on_key`.
pub(crate) fn field_shortcut(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    matches!(event.key, Key::Text(_)) && run_shortcut(state, event, tx)
}

pub(crate) fn on_key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if let Key::Modifier { modifier, pressed } = event.key {
        match modifier {
            Modifier::AltLeft => state.options_held.left = pressed,
            Modifier::AltRight => state.options_held.right = pressed,
            _ => {}
        }
        tx.live_only();
        return false;
    }
    let hints_dismissed = !std::mem::take(&mut state.shortcut_hints).is_empty();
    if !state.confirms.is_empty() && matches!(event.key, Key::Enter | Key::Escape) {
        resolve_confirm(state, state.confirms.len() - 1, event.key == Key::Enter, tx);
        return true;
    }
    if run_shortcut(state, event, tx) {
        return true;
    }
    if event.key == Key::Enter
        && event.mods == Mods::default()
        && tx.focused().is_none()
        && let Some((slot, tab)) = state.workspace.focused_tab()
        && tab.status != Status::Running
    {
        respawn(state, state.workspace.active, slot);
        return true;
    }
    // A focused field, such as the command centre's, keeps the keys its editor didn't take.
    if tx.focused().is_some() {
        return false;
    }
    if pressed(COPY.here(), event, tx) {
        if let Some(session) = state.session() {
            session.copy();
        }
        return true;
    }
    if pressed(PASTE.here(), event, tx) {
        if let Some(session) = state.session() {
            paste_clipboard(tx, session);
        }
        return true;
    }
    // A key a menu item or the window would act on, such as ⌘M, goes to it, not the program.
    if tx.key_fallback().is_some() {
        return false;
    }
    match (
        state.session(),
        crate::input::map_key(event, tx.physical_key(), tx.key_base()),
    ) {
        (Some(session), Some(mut key)) => {
            key.mods |= crate::input::lock_mods(tx.key_modifier_state());
            let types = key.text.is_some();
            if types && state.option_types() {
                key.consumed |= key.mods & VtMods::ALT;
            }
            session.key(key);
            tx.hold_frame(ECHO_WAIT);
            if types && state.config.hide_pointer_while_typing && !state.pointer_hidden {
                state.pointer_hidden = true;
            } else if !hints_dismissed {
                tx.live_only();
            }
            true
        }
        _ => false,
    }
}

pub(crate) fn on_ime(state: &mut State, ime: &Ime, tx: &mut Tx) -> bool {
    match ime {
        Ime::Preedit(preedit, ..) => {
            state.preedit.clone_from(preedit);
            true
        }
        Ime::Commit(committed) => {
            state.preedit.clear();
            // Rune commits an open composition when the window goes inactive; in a terminal
            // that would type unfinished text into the program, so drop it.
            if !state.workspace.window_focused {
                return true;
            }
            if let Some(session) = state.session() {
                // Dictation can commit line breaks, which typed would run a half-spoken command.
                if committed.contains(['\n', '\r']) {
                    session.paste(committed.clone(), false);
                } else {
                    session.key(crate::input::map_text(
                        committed,
                        Mods::default(),
                        None,
                        None,
                    ));
                }
                tx.hold_frame(ECHO_WAIT);
            }
            true
        }
        _ => false,
    }
}

/// In the app menu. A chord reaches `on_key` first, so its command runs once.
fn menu_items(config: &config::Config) -> [MenuItem<State>; 3] {
    let about = MenuItem::about("About Benches", |state: &mut State, _| open_about(state));
    let [settings, reload] = [
        (Command::Settings, "Settings…"),
        (Command::ReloadConfig, "Reload Config"),
    ]
    .map(|(command, title)| {
        let run = move |state: &mut State, tx: &mut Tx| run_command(state, command, tx);
        let item = MenuItem::with_action(title, run)
            .id(command.id())
            .keys_first();
        let shortcut = command
            .chord(config)
            .and_then(|chord| chord.to_string().parse().log_err("menu shortcut"));
        match shortcut {
            Some(shortcut) => item.key_equivalent(shortcut),
            None => item,
        }
    });
    [about, settings, reload]
}

/// A new window's size in points, unless `--window-size` sets the main window's.
pub(crate) const WINDOW_SIZE: (f32, f32) = (960.0, 640.0);

/// One window's app, with its state made by `init`. Only a transparent window can draw the
/// translucent background `config` may ask for; `windows::apply_config` switches it when the
/// config changes.
pub(crate) fn window_app(
    fleet: &Fleet,
    window: WindowId,
    size: (f32, f32),
    config: &config::Config,
    compositor: TerminalCompositor,
    configure: impl FnOnce(&mut State) + 'static,
) -> App<State> {
    let spec = AppSpec::<State> {
        scenes: crate::scenes::SCENES,
        setup: Some(|state, waker| {
            state.fleet.register(state.window, waker.clone());
            state.waker = Some(waker);
        }),
        poll: Some(poll),
        on_key: Some(on_key),
        ..AppSpec::new("Benches", size, State::default, view)
    };
    let init_fleet = fleet.clone();
    let [about_item, settings_item, reload_item] = menu_items(config);
    let app = App::new(spec)
        .init(move || {
            let mut state = State {
                fleet: init_fleet,
                window,
                ..State::default()
            };
            configure(&mut state);
            state
        })
        .transparent(config.background_opacity < 1.0)
        // Otherwise the git overlay's first frame waits for its blur and fade to compile.
        .prewarm_effects(if config.overlay_translucent() {
            PrewarmEffects::BACKDROP_BLUR | PrewarmEffects::ISOLATION
        } else {
            PrewarmEffects::NONE
        })
        // The native appearance follows the theme's, which `poll` sets; until then, the default theme's.
        .color_scheme(ColorScheme::Dark)
        // Otherwise macOS moves the window when a tab is dragged.
        .chrome(Chrome {
            drag_regions: true,
            ..Chrome::DEFAULT
        })
        .compositor(compositor)
        // Long enough that a quick minimise and restore keeps the device and its glyph atlases.
        .release_gpu_when_minimized(Duration::from_secs(30))
        // Keys and clicks reach the PTY on receipt rather than at the next vblank.
        .keyboard_dispatch(KeyboardDispatch::Immediate)
        .pointer_dispatch(PointerDispatch::Immediate)
        // A panic would end every shell. Debug builds still crash, so that tests and snapshots fail.
        .recover_panics(!cfg!(debug_assertions))
        .on_ime(on_ime)
        // For which side's Option is held, which a key press doesn't say.
        .modifier_keys()
        .on_modifiers(|state, mods, tx| {
            if modifiers_changed(state, mods) {
                // A window reports modifiers without input causing the change, which Rune would
                // apply at once, skipping the enter delays of the digits and the shortcut popup.
                tx.animated();
            } else {
                tx.live_only();
            }
        })
        .menu_item(about_item)
        .menu_item(settings_item)
        .menu_item(reload_item)
        .on_placement(|state, placement, _| {
            state.placement = Some(placement);
            false
        })
        .on_quit_request_with_reason(on_quit_request)
        .on_quit(on_quit)
        .on_close_request(on_close_request)
        .on_close(on_close)
        .on_focus(on_window_focus)
        .on_window({
            let fleet = fleet.clone();
            move |handle| {
                let handle = handle.clone();
                fleet.on_flash(window, move || handle.flash(true));
            }
        });
    let handle = app.handle();
    fleet.on_config(window, {
        let handle = handle.clone();
        move |config| match handle.set_menu(menu_items(config)) {
            // Only macOS shows the menu.
            Ok(()) | Err(rune::MenuError::Unsupported) => {}
            Err(error) => eprintln!("benches: update the menu: {error}"),
        }
    });
    fleet.on_ask_to_quit(window, {
        let handle = handle.clone();
        move || {
            handle.update(|state, tx| {
                if !quit_waits(state) {
                    tx.quit();
                }
            });
        }
    });
    fleet.on_reveal(window, move |session| {
        let opener = handle.clone();
        handle.update(move |state, _| {
            // A project just handed over from another window may still wait in the inbox.
            adopt_projects(state);
            if state.workspace.locate(session).is_some() {
                state.workspace.reveal(session);
                opener.open();
            }
        });
    });
    app
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::{PROJECT_DIGIT, TAB_DIGIT};
    use crate::scenes::*;
    use crate::test_support::*;
    use crate::view::{DRAWER_HEIGHT, RAIL_WIDTH, SIDEBAR_WIDTH};
    use crate::workspace;
    use benches_core::clipboard::ClipboardLocation;
    use benches_core::clipboard::Terminator;
    use benches_core::protocol::{Progress, ProgressKind};
    use benches_core::terminal_input::{Hover, LinkPreview};
    use benches_core::test_support::TEST_SURFACE;
    use rune::{
        Cursor, Env, KeyFallback, KeyModifierState, PhysicalInput, PhysicalKeyCode, PointerButton,
        Runtime, WheelEvent,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    static WINDOW_KEYS: AtomicUsize = AtomicUsize::new(0);
    static KEYS_AFTER_TERMINAL_CLICK: AtomicUsize = AtomicUsize::new(0);

    fn output(bytes: &[u8], generation: u64) -> Grid {
        Grid {
            generation,
            ..fixture_grid(bytes)
        }
    }

    #[test]
    fn the_window_follows_the_system_appearance() {
        let mut state = workspace_state();
        state.config.themes.light.background = benches_core::grid::Rgb {
            r: 0xf0,
            g: 0xf0,
            b: 0xf0,
        };
        let mut runtime = runtime_with(state);
        runtime.frame(1.0 / 60.0);
        assert!(runtime.state.dark);
        assert_eq!(runtime.state.color_scheme, Some(ColorScheme::Dark));
        runtime.set_system_dark(false);
        runtime.frame(2.0 / 60.0);
        runtime.frame(3.0 / 60.0);
        assert!(!runtime.state.dark);
        assert_eq!(runtime.state.color_scheme, Some(ColorScheme::Light));
    }

    #[test]
    fn the_tab_and_overlay_show_through_but_not_the_drawer() {
        let mut state = State::default();
        state.config.background_opacity = 0.7;
        assert_eq!(state.background_alpha(TERMINAL_MARK), 0.7);
        assert_eq!(state.background_alpha(DRAWER_MARK), 1.0);
        assert_eq!(state.background_alpha(OVERLAY_MARK), 0.0);
        state.config.overlay_opacity = 1.0;
        assert_eq!(state.background_alpha(OVERLAY_MARK), 1.0);
    }

    #[test]
    fn output_alone_repaints_without_rebuilding_the_view() {
        let mut state = State::default();
        show_scene(&mut state, b"$ ");
        let mut runtime = runtime_with(state);
        runtime.frame(1.0 / 60.0);
        let commits = runtime.stats.commits;
        let session = runtime.state.workspace.active_session().unwrap();
        session.publish_fixture(output(b"$ ls", 2));
        runtime.frame(2.0 / 60.0);
        assert_eq!(runtime.stats.commits, commits);
        assert!(!runtime.live_pending());
        runtime.state.repaint.waker(Arc::new(|| {}))();
        assert!(runtime.live_pending());
        let session = runtime.state.workspace.active_session().unwrap();
        let history: String = (1..=40).map(|line| format!("{line}\r\n")).collect();
        session.publish_fixture(output(history.as_bytes(), 3));
        runtime.frame(3.0 / 60.0);
        assert!(runtime.stats.commits > commits);
        assert!(runtime.find("terminal-scrollbar").is_some());
    }

    #[test]
    fn typing_and_a_moving_cursor_keep_the_view() {
        let metrics = Metrics {
            cell_width: 10,
            cell_height: 20,
            scale: 2.0,
            ..Metrics::default()
        };
        let prompt = Grid {
            metrics,
            ..output(b"$ ", 1)
        };
        let mut state = State::default();
        show_tab(&mut state, Tab::new("shell", Session::fixture(prompt)));
        let mut runtime = runtime_with(state);
        runtime.check_live_only(false);
        runtime.frame(1.0 / 60.0);
        let (commits, caret) = (runtime.stats.commits, runtime.find("caret").unwrap());
        press(&mut runtime, Key::Text("l".into()), Mods::default());
        assert_eq!(runtime.stats.commits, commits);
        let session = runtime.state.workspace.active_session().unwrap();
        session.publish_fixture(Grid {
            metrics,
            ..output(b"$ l", 2)
        });
        runtime.frame(3.0 / 60.0);
        assert_eq!(runtime.stats.commits, commits);
        assert_eq!(runtime.find("caret").unwrap(), (caret.0 + 5.0, caret.1));
    }

    #[test]
    fn the_input_method_area_follows_a_hidden_cursor() {
        let metrics = Metrics {
            cell_width: 10,
            cell_height: 20,
            scale: 2.0,
            ..Metrics::default()
        };
        let prompt = Grid {
            metrics,
            ..output(b"$ ", 1)
        };
        let mut state = State::default();
        show_tab(&mut state, Tab::new("shell", Session::fixture(prompt)));
        let mut runtime = runtime_with(state);
        runtime.frame(1.0 / 60.0);
        let [x, y, width, height] = runtime.ime_area().unwrap();
        let session = runtime.state.workspace.active_session().unwrap();
        session.publish_fixture(Grid {
            metrics,
            ..output(b"\x1b[?25l$ ls\r\n$ ", 2)
        });
        runtime.frame(3.0 / 60.0);
        assert_eq!(runtime.ime_area(), Some([x, y + height, width, height]));
    }

    #[test]
    fn only_command_and_digit_modifiers_change_the_view() {
        let mut state = State::default();
        let shift = Mods {
            shift: true,
            ..Mods::default()
        };
        assert!(!modifiers_changed(&mut state, shift));
        assert!(modifiers_changed(&mut state, command()));
        assert!(!modifiers_changed(&mut state, command()));
        assert!(modifiers_changed(&mut state, Mods::default()));
    }

    #[test]
    fn the_pointer_over_a_still_terminal_asks_for_no_frames() {
        let mut state = State::default();
        show_scene(&mut state, b"$ ");
        let mut runtime = runtime_with(state);
        let (x, y) = runtime.find("terminal").unwrap();
        let moved = |runtime: &mut Runtime<State>, x| {
            runtime.frame(1.0 / 60.0);
            runtime.pointer_move(x, y);
            runtime.has_pending_input()
        };
        moved(&mut runtime, x);
        assert!(!moved(&mut runtime, x + 5.0));
        runtime.update(|state, _| {
            if let Some(session) = state.workspace.active_session() {
                session.set_hover(Hover::Report);
            }
        });
        assert!(moved(&mut runtime, x + 10.0));
    }

    #[test]
    fn the_scrollbar_strip_shows_an_arrow_only_with_history() {
        let mut state = State::default();
        show_scene(&mut state, b"$ ");
        assert_eq!(runtime_with(state).find("terminal-scrollbar"), None);
        let mut state = State::default();
        show_tab(&mut state, scrollback_tab(false));
        let mut runtime = runtime_with(state);
        let (x, y) = runtime.find("terminal-scrollbar").unwrap();
        runtime.pointer_move(x, y);
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.cursor(), Cursor::Default);
        let (x, y) = runtime.find("terminal").unwrap();
        runtime.pointer_move(x, y);
        runtime.frame(2.0 / 60.0);
        assert_eq!(runtime.cursor(), Cursor::Text);
    }

    #[test]
    fn the_terminal_shows_a_hand_while_command_hovers_a_link() {
        let mut state = State::default();
        show_scene(&mut state, b"https://a.test");
        let mut runtime = runtime_with(state);
        let (x, y) = runtime.find("terminal").unwrap();
        runtime.pointer_move(x, y);
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.cursor(), Cursor::Text);
        runtime.update(|state, _| {
            if let Some(session) = state.workspace.active_session() {
                session.set_hover(Hover::Link);
            }
        });
        runtime.frame(2.0 / 60.0);
        assert_eq!(runtime.cursor(), Cursor::Pointer);
    }

    #[test]
    fn typing_hides_the_pointer_until_it_moves() {
        let mut state = State::default();
        state.config.hide_pointer_while_typing = true;
        show_scene(&mut state, b"$ ");
        let mut runtime = runtime_with(state);
        let (x, y) = runtime.find("terminal").unwrap();
        let moved = |runtime: &mut Runtime<State>, x| {
            runtime.pointer_move(x, y);
            runtime.frame(1.0 / 60.0);
            runtime.cursor()
        };
        assert_eq!(moved(&mut runtime, x), Cursor::Text);
        press(&mut runtime, Key::Up, Mods::default());
        assert_eq!(runtime.cursor(), Cursor::Text);
        press(&mut runtime, Key::Text("a".to_owned()), Mods::default());
        assert_eq!(runtime.cursor(), Cursor::Hidden);
        assert_eq!(moved(&mut runtime, x + 5.0), Cursor::Text);

        press(&mut runtime, Key::Text("a".to_owned()), Mods::default());
        runtime.wheel_event(WheelEvent::new(0.0, 10.0).at(x, y));
        runtime.frame(2.0 / 60.0);
        assert_eq!(runtime.cursor(), Cursor::Text);

        runtime.state.config.hide_pointer_while_typing = false;
        press(&mut runtime, Key::Text("a".to_owned()), Mods::default());
        assert_eq!(runtime.cursor(), Cursor::Text);
    }

    #[test]
    fn an_option_key_that_isnt_alt_types_its_character() {
        let mut runtime = app_runtime();
        press_command(&mut runtime, Command::Palette);
        runtime.state.palette.error = Some("failed".to_owned());
        let mut hold = |key, pressed| {
            let event = PhysicalInput::Key {
                key,
                mods: Mods {
                    alt: pressed,
                    ..Mods::default()
                },
                pressed,
                repeat: false,
                text: None,
                consumed_mods: Mods::default(),
            };
            runtime.physical_key_input_with_modifier(event, None, None, None);
            runtime.frame(1.0 / 60.0);
            assert!(runtime.state.palette.error.is_some());
            [
                OptionAsAlt::Both(true),
                OptionAsAlt::Both(false),
                OptionAsAlt::One(Side::Left),
                OptionAsAlt::One(Side::Right),
            ]
            .map(|setting| {
                runtime.state.config.option_as_alt = setting;
                runtime.state.option_types()
            })
        };
        let mac = KeyPlatform::current() == KeyPlatform::Mac;
        assert_eq!(
            hold(PhysicalKeyCode::AltRight, true),
            [false, mac, mac, false]
        );
        assert_eq!(
            hold(PhysicalKeyCode::AltLeft, true),
            [false, mac, false, false]
        );
        assert_eq!(
            hold(PhysicalKeyCode::AltRight, false),
            [false, mac, false, mac]
        );
    }

    #[test]
    fn a_hovered_links_destination_shows_in_the_corner_away_from_the_pointer() {
        let mut state = State::default();
        show_scene(&mut state, b"$ ");
        let mut runtime = runtime_with(state);
        let (_, middle) = runtime.find("terminal").unwrap();
        let preview_at = |runtime: &mut Runtime<State>, near_bottom: Option<bool>, now| {
            runtime.update(|state, _| {
                let session = state.workspace.active_session().unwrap();
                session.set_link_preview(near_bottom.map(|near_bottom| LinkPreview {
                    label: "https://a.test".to_owned(),
                    near_bottom,
                }));
            });
            runtime.frame(now);
            runtime.find("terminal-link").map(|(_, y)| y)
        };
        assert_eq!(preview_at(&mut runtime, None, 1.0 / 60.0), None);
        assert!(preview_at(&mut runtime, Some(false), 2.0 / 60.0).unwrap() > middle);
        assert!(preview_at(&mut runtime, Some(true), 3.0 / 60.0).unwrap() < middle);
    }

    #[test]
    fn a_clicked_file_opens_in_an_editor_tab_that_returns_when_it_exits() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("a 'b'.rs");
        std::fs::write(&file, "").unwrap();
        let marker = root.path().join("done");
        let mut state = State::default();
        state.config.editor_command = Some(format!(
            "until [ -e {} ]; do sleep 0.05; done; test 7 = {{line}} && test -f {{path}}",
            marker.display()
        ));
        let tabs = ["first", "second"].map(|title| fixture_tab(title, b"$ "));
        let origin = tabs[0].session.id();
        (state.workspace).add_project(Project::new(root.path().into(), tabs.into()));
        state.workspace.select_tab(0);
        state.started = true;
        open_file(&mut state, origin, file, Some(7));
        let project = state.workspace.project().unwrap();
        assert_eq!((project.tabs.len(), project.active_tab), (3, 2));
        assert_eq!(project.tabs[2].title, "a 'b'.rs");
        std::fs::write(&marker, "").unwrap();
        wait_until(
            Duration::from_secs(15),
            || "the editor's tab never closed".to_owned(),
            || {
                poll(&mut state, 0.0, &mut Tx::default());
                let project = state.workspace.project()?;
                (project.tabs.len() == 2).then_some(())
            },
        );
        assert_eq!(
            state.workspace.active_session().map(Session::id),
            Some(origin)
        );
    }

    #[test]
    fn a_previewed_file_goes_to_quick_look_instead_of_an_editor() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("notes.rs");
        std::fs::write(&file, "").unwrap();
        let mut state = State::default();
        state.config.editor_command = Some("true".to_owned());
        let tab = fixture_tab("first", b"$ ");
        let origin = tab.session.id();
        (state.workspace).add_project(Project::new(root.path().into(), vec![tab]));
        let mut runtime = runtime_with(state);
        runtime.update(|state, tx| open_clicked(state, tx, origin, file.clone(), None, true));
        assert_eq!(runtime.take_quick_look_requests(), [file]);
        assert_eq!(runtime.state.workspace.project().unwrap().tabs.len(), 1);
    }

    #[test]
    fn a_mouse_tracking_terminal_shows_an_arrow() {
        let mut state = State::default();
        show_scene(&mut state, b"$ ");
        let mut runtime = runtime_with(state);
        let (x, y) = runtime.find("terminal").unwrap();
        runtime.pointer_move(x, y);
        runtime.update(|state, _| {
            if let Some(session) = state.workspace.active_session() {
                session.set_hover(Hover::Report);
            }
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.cursor(), Cursor::Default);
    }

    #[test]
    fn pressing_a_scrollbar_moves_keys_to_its_terminal() {
        let mut state = State::default();
        show_tab(&mut state, scrollback_tab(false));
        state.workspace.add_tray(scrollback_tab(false));
        state.workspace.toggle_drawer(0);
        let mut runtime = runtime_with(state);
        runtime.frame(1.0);
        let drawer_focused =
            |runtime: &Runtime<State>| runtime.state.workspace.projects[0].drawer_focused;
        assert!(drawer_focused(&runtime));
        for (strip, focused) in [
            ("terminal-scrollbar", false),
            ("drawer-terminal-scrollbar", true),
        ] {
            let (x, y) = runtime.find(strip).unwrap();
            runtime.pointer_down(x, y);
            runtime.pointer_up(x, y);
            runtime.frame(2.0);
            assert_eq!(drawer_focused(&runtime), focused, "{strip}");
        }
    }

    #[test]
    fn clicking_the_terminal_leaves_keys_with_the_window() {
        let mut runtime = runtime_with(State::default());
        runtime.on_key = Some(|_, _, _| {
            KEYS_AFTER_TERMINAL_CLICK.fetch_add(1, Ordering::SeqCst);
            true
        });
        let (x, y) = runtime.find("terminal").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 60.0);
        runtime.key(KeyEvent {
            key: Key::Tab,
            mods: Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(KEYS_AFTER_TERMINAL_CLICK.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cancel_dismisses_the_paste_bar() {
        let mut runtime = pending_clipboard(pending_paste);
        let (x, y) = runtime.find("paste-confirm-no").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 60.0);
        runtime.frame(2.0 / 60.0);
        assert!(runtime.find("paste-confirm").is_none());
    }

    #[test]
    fn escape_dismisses_the_paste_bar() {
        let mut runtime = pending_clipboard(pending_paste);
        runtime.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        runtime.frame(2.0 / 60.0);
        assert!(runtime.find("paste-confirm").is_none());
    }

    #[test]
    fn a_composition_finished_by_leaving_the_window_stays_out_of_the_terminal() {
        let mut state = State::default();
        state
            .workspace
            .add_project(Project::new("/tmp".into(), vec![]));
        open_tab(&mut state, "shell", Some("cat"), None);
        let mut tx = Tx::default();
        state.workspace.set_window_focused(true);
        on_ime(
            &mut state,
            &Ime::Preedit("leaked".to_owned(), None, Vec::new()),
            &mut tx,
        );
        state.workspace.set_window_focused(false);
        on_ime(&mut state, &Ime::Commit("leaked".to_owned()), &mut tx);
        assert_eq!(state.preedit, "");
        state.workspace.set_window_focused(true);
        on_ime(&mut state, &Ime::Commit("ok".to_owned()), &mut tx);
        let session = state.session().unwrap();
        let enter = KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        };
        session.key(crate::input::map_key(&enter, None, None).unwrap());
        wait_until(
            Duration::from_secs(15),
            || format!("{:#?}", session.grid().lines()),
            || {
                let lines = session.grid().lines();
                lines
                    .iter()
                    .any(|line| line.trim_end() == "ok")
                    .then_some(())
            },
        );
    }

    #[test]
    fn dictated_line_breaks_are_pasted_not_typed() {
        let mut state = State::default();
        state
            .workspace
            .add_project(Project::new("/tmp".into(), vec![]));
        open_tab(&mut state, "shell", Some("cat"), None);
        state.workspace.set_window_focused(true);
        let text = "first\nsecond";
        on_ime(
            &mut state,
            &Ime::Commit(text.to_owned()),
            &mut Tx::default(),
        );
        let session = state.session().unwrap();
        let refused = wait_until(
            Duration::from_secs(15),
            || format!("{:#?}", session.grid().lines()),
            || match session.next_event() {
                Some(benches_core::protocol::Event::PasteRejected(text)) => Some(text),
                _ => None,
            },
        );
        assert_eq!(refused, text);
    }

    /// A tab running `program`, once it has printed `last`, with a clipboard to copy into.
    fn printed(program: &str, last: &str) -> (Runtime<State>, rune::clipboard::MemoryClipboard) {
        let mut state = State::default();
        state
            .workspace
            .add_project(Project::new("/tmp".into(), vec![]));
        open_tab(&mut state, "shell", Some(program), None);
        let mut runtime = runtime_with(state);
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        let session = runtime.state.session().unwrap();
        wait_until(
            Duration::from_secs(15),
            || format!("{:#?}", session.grid().lines()),
            || {
                let lines = session.grid().lines();
                lines.iter().any(|line| line.contains(last)).then_some(())
            },
        );
        (runtime, clipboard)
    }

    fn wait_for_copy(
        runtime: &mut Runtime<State>,
        clipboard: &rune::clipboard::MemoryClipboard,
        want: &str,
    ) {
        wait_until(
            Duration::from_secs(5),
            || format!("copied {:?}", clipboard.text().as_deref()),
            || {
                runtime.frame(1.0 / 60.0);
                (clipboard.text()?.as_str() == want).then_some(())
            },
        );
    }

    const FIRST_SECOND: &str = r#"sh -c 'printf "first\nsecond\n"; cat'"#;

    #[test]
    fn select_all_then_copy_takes_everything_the_program_printed() {
        let (mut runtime, clipboard) = printed(FIRST_SECOND, "second");
        press_command(&mut runtime, Command::SelectAll);
        runtime.key(chord_event(COPY.here()));
        wait_for_copy(&mut runtime, &clipboard, "first\nsecond");
    }

    #[test]
    fn the_terminal_menu_selects_all_for_copy() {
        let (mut runtime, clipboard) = printed(FIRST_SECOND, "second");
        runtime.state.session().unwrap().resize(TEST_SURFACE);
        assert_eq!(right_click_menu(&mut runtime, 10, 4), Some(false));
        runtime.resolve_popup(Some("select-all")).unwrap();
        runtime.frame(1.0 / 60.0);
        runtime.key(chord_event(COPY.here()));
        wait_for_copy(&mut runtime, &clipboard, "first\nsecond");
    }

    #[test]
    fn the_terminal_menu_copies_the_word_the_right_click_selected() {
        let (mut runtime, clipboard) = printed(FIRST_SECOND, "second");
        runtime.state.session().unwrap().resize(TEST_SURFACE);
        assert_eq!(right_click_menu(&mut runtime, 1, 0), Some(true));
        runtime.resolve_popup(Some("copy")).unwrap();
        wait_for_copy(&mut runtime, &clipboard, "first");
    }

    /// Right-clicks a cell of a terminal laid out as `TEST_SURFACE`, once the actor has it.
    fn right_click_cell(runtime: &mut Runtime<State>, column: u16, row: u16) {
        let ([left, top, ..], _) = runtime.presented("terminal").unwrap();
        let x = left + f32::from(column) * 10.0 + 5.0;
        let y = top + f32::from(row) * 20.0 + 10.0;
        frame_until(runtime, "the terminal's layout", |runtime| {
            runtime.state.session().unwrap().grid().cols == TEST_SURFACE.cols
        });
        runtime.secondary_down(x, y);
        runtime.secondary_up(x, y);
    }

    /// Right-clicks a cell of a terminal laid out as `TEST_SURFACE` and waits for the menu.
    /// Returns whether its Copy is enabled.
    fn right_click_menu(runtime: &mut Runtime<State>, column: u16, row: u16) -> Option<bool> {
        right_click_cell(runtime, column, row);
        frame_until(runtime, "the terminal menu", |runtime| {
            runtime.popup_menu().is_some()
        });
        runtime
            .popup_menu()?
            .entries()
            .iter()
            .find_map(|entry| match entry {
                rune::PopupEntry::Item(item) if item.id() == "copy" => Some(item.is_enabled()),
                _ => None,
            })
    }

    const TRACKS_THE_MOUSE: &str = r#"sh -c 'printf "\033[?1000hready\n"; cat'"#;

    /// Lays the terminal out as the compositor would on its first frame, which headless runs skip.
    fn wait_for_report_hover(runtime: &mut Runtime<State>) {
        runtime.state.session().unwrap().resize(TEST_SURFACE);
        frame_until(runtime, "the hover to report", |runtime| {
            runtime.state.session().unwrap().hover() == Hover::Report
        });
    }

    #[test]
    fn a_program_tracking_the_mouse_before_the_first_layout_shows_the_report_cursor() {
        let (mut runtime, _clipboard) = printed(TRACKS_THE_MOUSE, "ready");
        wait_for_report_hover(&mut runtime);
    }

    #[test]
    fn a_program_picks_the_pointers_shape() {
        for (output, want) in [
            (r"\033]22;pointer\007", Cursor::Pointer),
            (r"\033]22;pointer\007\033]22;\007", Cursor::Text),
            // A program tracking the mouse gets an arrow, unless it asks for something else.
            (r"\033[?1000h\033]22;ew-resize\007", Cursor::ResizeEw),
            (r"\033[?1000h\033]22;text\007", Cursor::Text),
            (r"\033[?1000h\033]22;text\007\033]22;\007", Cursor::Default),
        ] {
            let program = format!(r#"sh -c 'printf "{output}ready\n"; cat'"#);
            let (mut runtime, _clipboard) = printed(&program, "ready");
            runtime.state.session().unwrap().resize(TEST_SURFACE);
            let (x, y) = runtime.find("terminal").unwrap();
            runtime.pointer_move(x, y);
            frame_until(
                &mut runtime,
                &format!("{want:?} after {output}"),
                |runtime| runtime.cursor() == want,
            );
        }
    }

    #[test]
    fn a_mouse_tracking_program_takes_the_right_click_instead_of_the_menu() {
        let (mut runtime, _clipboard) = printed(TRACKS_THE_MOUSE, "ready");
        wait_for_report_hover(&mut runtime);
        right_click_cell(&mut runtime, 1, 2);
        // `cat` echoes the report, so once it shows the actor has answered the click.
        frame_until(&mut runtime, "the echoed report", |runtime| {
            let lines = runtime.state.session().unwrap().grid().lines();
            lines.iter().any(|line| line.contains("^[[M"))
        });
        runtime.frame(1.0 / 60.0);
        assert!(runtime.popup_menu().is_none());
    }

    #[test]
    fn lock_keys_reach_a_program_using_the_kitty_keyboard_protocol() {
        let mut state = State::default();
        state
            .workspace
            .add_project(Project::new("/tmp".into(), vec![]));
        let program = r#"sh -c 'printf "\033[>1uready\n"; cat'"#;
        open_tab(&mut state, "shell", Some(program), None);
        let mut runtime = runtime_with(state);
        let wait_for = |runtime: &Runtime<State>, want: &str| {
            let session = runtime.state.session().unwrap();
            wait_until(
                Duration::from_secs(15),
                || format!("no {want}: {:#?}", session.grid().lines()),
                || {
                    let lines = session.grid().lines();
                    lines.iter().any(|line| line.contains(want)).then_some(())
                },
            );
        };
        wait_for(&runtime, "ready");
        runtime.set_key_modifier_state(
            KeyModifierState::default()
                .with_caps_lock(true)
                .with_num_lock(true),
        );
        press(&mut runtime, Key::Up, Mods::default());
        wait_for(&runtime, "^[[1;193A");
    }

    #[test]
    fn a_window_shortcut_passes_the_terminal_by() {
        static TAKEN: AtomicUsize = AtomicUsize::new(0);
        fn counting_on_key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
            let taken = on_key(state, event, tx);
            TAKEN.fetch_add(usize::from(taken), Ordering::SeqCst);
            taken
        }
        let mut state = State::default();
        state
            .workspace
            .add_project(Project::new("/tmp".into(), vec![]));
        open_tab(&mut state, "shell", Some("cat"), None);
        let mut runtime = runtime_with(state);
        runtime.on_key = Some(counting_on_key);
        let minimize = || PhysicalInput::Key {
            key: rune::PhysicalKeyCode::KeyM,
            mods: command(),
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: Mods::default(),
        };
        let key = KeyEvent {
            key: Key::Command('m'),
            mods: command(),
        };
        runtime.physical_key_input(minimize(), key.clone(), Some('m'));
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            TAKEN.load(Ordering::SeqCst),
            1,
            "the terminal takes a bare ⌘M"
        );
        runtime.physical_key_input_with_fallback(minimize(), key, Some('m'), KeyFallback::Minimize);
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            TAKEN.load(Ordering::SeqCst),
            1,
            "the terminal took Minimize's ⌘M"
        );
    }

    #[test]
    fn the_terminal_shows_unfocused_while_a_field_has_the_keys() {
        let focused = |runtime: &Runtime<State>| runtime.state.session().unwrap().focused();
        for command in [Command::Palette, Command::Find] {
            let mut runtime = workspace_runtime();
            runtime.state.workspace.set_window_focused(true);
            runtime.frame(1.0 / 60.0);
            assert!(focused(&runtime), "{command:?}");
            press_command(&mut runtime, command);
            settle(&mut runtime);
            assert!(!focused(&runtime), "{command:?}");
            press(&mut runtime, Key::Escape, Mods::default());
            settle(&mut runtime);
            assert!(focused(&runtime), "{command:?}");
        }
    }

    /// A tab running `cat`, so the tty echoes what reaches it, with a clipboard to paste from.
    fn echoing() -> (Runtime<State>, rune::clipboard::MemoryClipboard) {
        let (mut runtime, clipboard) = printed("sh -c 'echo ready; exec cat'", "ready");
        runtime.state.workspace.set_window_focused(true);
        (runtime, clipboard)
    }

    fn type_text(runtime: &mut Runtime<State>, text: &str) {
        // Delivers the input queued before it, which `update` would otherwise overtake.
        runtime.frame(1.0 / 60.0);
        runtime.update(|state, tx| {
            on_ime(state, &Ime::Commit(text.to_owned()), tx);
        });
    }

    fn wait_for_echo(runtime: &mut Runtime<State>, want: &str) {
        let screen = std::cell::RefCell::new(Vec::new());
        wait_until(
            Duration::from_secs(5),
            || format!("{want:?} was never echoed: {:#?}", screen.borrow()),
            || {
                runtime.frame(1.0 / 60.0);
                *screen.borrow_mut() = runtime.state.session()?.grid().lines();
                screen
                    .borrow()
                    .iter()
                    .any(|line| line.trim_end() == want)
                    .then_some(())
            },
        );
    }

    #[test]
    fn a_middle_click_pastes_the_primary_selection_before_keys_typed_after_it() {
        let (mut runtime, clipboard) = echoing();
        clipboard.set_primary_text("picked");
        let (x, y) = runtime.find("terminal").unwrap();
        runtime.button_down(x, y, PointerButton::Middle);
        runtime.button_up(x, y, PointerButton::Middle);
        type_text(&mut runtime, "x");
        wait_for_echo(&mut runtime, "pickedx");
    }

    #[test]
    fn keys_typed_after_a_paste_follow_its_text() {
        let (mut runtime, clipboard) = echoing();
        clipboard.set_text("first");
        runtime.key(chord_event(PASTE.here()));
        type_text(&mut runtime, "x");
        runtime.key(chord_event(PASTE.here()));
        type_text(&mut runtime, "y");
        wait_for_echo(&mut runtime, "firstxfirsty");
    }

    #[test]
    fn pasting_an_empty_clipboard_lets_keys_through() {
        let (mut runtime, _clipboard) = echoing();
        runtime.key(chord_event(PASTE.here()));
        type_text(&mut runtime, "x");
        wait_for_echo(&mut runtime, "x");
    }

    /// A tab whose program asks for SGR mouse reports, which the tty echoes as `^[[<b;col;rowM`.
    fn mouse_reporting_runtime() -> Runtime<State> {
        let mut state = State::default();
        state
            .workspace
            .add_project(Project::new("/tmp".into(), vec![]));
        let program = r#"sh -c 'printf "\033[?1000h\033[?1006hready\n"; cat'"#;
        open_tab(&mut state, "shell", Some(program), None);
        let runtime = runtime_with(state);
        let session = runtime.state.session().unwrap();
        // Headless runs have no compositor to size the session.
        session.resize(TEST_SURFACE);
        wait_until(
            Duration::from_secs(15),
            || format!("{:#?}", session.grid().lines()),
            || {
                let lines = session.grid().lines();
                lines
                    .iter()
                    .any(|line| line.contains("ready"))
                    .then_some(())
            },
        );
        runtime
    }

    /// The window point at the centre of a cell of the `TEST_SURFACE`-sized terminal.
    fn cell_point(runtime: &Runtime<State>, column: u16, row: u16) -> (f32, f32) {
        let ([left, top, ..], _) = runtime.presented("terminal").unwrap();
        let metrics = TEST_SURFACE.metrics;
        let (width, height) = (
            f32::from(metrics.cell_width),
            f32::from(metrics.cell_height),
        );
        (
            left + (f32::from(column) + 0.5) * width,
            top + (f32::from(row) + 0.5) * height,
        )
    }

    /// Each SGR mouse report the program has received so far, such as `0;3;1M`.
    fn mouse_reports(runtime: &Runtime<State>) -> Vec<String> {
        let text = runtime.state.session().unwrap().grid().lines().concat();
        text.split("^[[<")
            .skip(1)
            .filter_map(|report| {
                let end = report.find(['M', 'm'])?;
                Some(report[..=end].to_owned())
            })
            .collect()
    }

    /// Waits until the program has received `last`, then returns every report so far.
    fn reports_through(runtime: &mut Runtime<State>, last: &str) -> Vec<String> {
        wait_until(
            Duration::from_secs(5),
            || format!("{last} was never reported"),
            || {
                runtime.frame(1.0 / 60.0);
                let reports = mouse_reports(runtime);
                reports
                    .iter()
                    .any(|report| report == last)
                    .then_some(reports)
            },
        )
    }

    #[test]
    fn a_press_reports_the_modifiers_held_when_it_arrived() {
        let mut runtime = mouse_reporting_runtime();
        let (x, y) = cell_point(&runtime, 2, 0);
        let alt = Mods {
            alt: true,
            ..Mods::default()
        };
        runtime.physical_input(PhysicalInput::Modifiers(alt));
        runtime.pointer_down(x, y);
        runtime.physical_input(PhysicalInput::Modifiers(Mods::default()));
        runtime.pointer_up(x, y);
        assert_eq!(
            reports_through(&mut runtime, "0;3;1m"),
            ["8;3;1M", "0;3;1m"]
        );
    }

    #[test]
    fn a_shift_wheel_scrolls_as_on_macos() {
        let mut runtime = mouse_reporting_runtime();
        let (x, y) = cell_point(&runtime, 2, 0);
        let shift = Mods {
            shift: true,
            ..Mods::default()
        };
        let line = f32::from(TEST_SURFACE.metrics.cell_height);
        // Off macOS, Rune turns a Shift+wheel horizontal.
        let shifted = WheelEvent::new(line, 0.0)
            .unrouted_dy(Some(line))
            .at(x, y)
            .mods(shift);
        runtime.wheel_event(shifted);
        // Button 4 (wheel up, 64) with Shift (4).
        assert_eq!(
            reports_through(&mut runtime, "68;3;1m"),
            ["68;3;1M", "68;3;1m"]
        );
    }

    #[test]
    fn a_sideways_wheel_reaches_a_tracking_program() {
        let mut runtime = mouse_reporting_runtime();
        let (x, y) = cell_point(&runtime, 2, 0);
        let column = f32::from(TEST_SURFACE.metrics.cell_width);
        runtime.wheel_event(WheelEvent::new(-column, 0.0).at(x, y));
        // Button 7 (wheel right, 67).
        assert_eq!(
            reports_through(&mut runtime, "67;3;1m"),
            ["67;3;1M", "67;3;1m"]
        );
    }

    #[test]
    fn the_click_that_focuses_the_window_stays_out_of_the_program() {
        let mut runtime = mouse_reporting_runtime();
        let (x, y) = cell_point(&runtime, 0, 0);
        runtime.window_focus(false);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.window_focus(true);
        let (x, y) = cell_point(&runtime, 2, 0);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        assert_eq!(
            reports_through(&mut runtime, "0;3;1m"),
            ["0;3;1M", "0;3;1m"]
        );
    }

    #[test]
    fn the_caret_follows_the_cursor_in_points() {
        let mut grid = Grid::from_vt(b"ab", 10, 2).unwrap();
        grid.metrics = Metrics {
            cell_width: 16,
            cell_height: 32,
            padding: 12.0,
            scale: 2.0,
        };
        assert_eq!(caret_rect(&grid), Some([22.0, 6.0, 8.0, 16.0]));
    }

    #[test]
    fn the_caret_is_the_drawn_cell_in_points_at_fractional_scales() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let mut grid = Grid::from_vt(b"ab", 10, 2).unwrap();
            grid.metrics = Metrics {
                cell_width: 9,
                cell_height: 19,
                padding: 12.0 * scale,
                scale,
            };
            let metrics = grid.metrics;
            let (x, y) = grid.caret.unwrap();
            let drawn = metrics.cell_rect(metrics.origin([0.0; 4]), x, y);
            assert_eq!(caret_rect(&grid), Some(metrics.to_points(drawn)), "{scale}");
        }
    }

    #[test]
    fn clicking_a_project_and_a_tab_selects_them() {
        let mut runtime = runtime_with(workspace_state());
        click(&mut runtime, "project-1");
        click(&mut runtime, "tab-1");
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.active, 1);
        assert_eq!(workspace.projects[1].active_tab, 1);
    }

    #[test]
    fn control_digits_pick_projects_and_command_digits_pick_tabs() {
        let mut runtime = workspace_runtime();
        press_chord(&mut runtime, &format!("{}2", PROJECT_DIGIT.here()));
        press_chord(&mut runtime, &format!("{}2", TAB_DIGIT.here()));
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.active, 1);
        assert_eq!(workspace.projects[1].active_tab, 1);
    }

    #[test]
    fn a_command_digit_past_the_last_tab_selects_the_last_tab() {
        let mut runtime = workspace_runtime();
        press_chord(&mut runtime, &format!("{}9", TAB_DIGIT.here()));
        assert_eq!(runtime.state.workspace.projects[0].active_tab, 2);
    }

    #[test]
    fn a_control_digit_past_the_last_project_selects_the_last_project() {
        let mut runtime = workspace_runtime();
        press_chord(&mut runtime, &format!("{}9", PROJECT_DIGIT.here()));
        assert_eq!(runtime.state.workspace.active, 1);
    }

    /// Built from the app, so input goes through its own hooks and rules for what animates.
    fn app_runtime() -> Runtime<State> {
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut runtime = window_app(
            &Fleet::default(),
            MAIN_WINDOW,
            WINDOW_SIZE,
            &default_config(),
            TerminalCompositor::default(),
            |state| {
                show_workspace_scene(state);
                state.started = true;
            },
        )
        .headless_runtime(WINDOW_SIZE, env);
        runtime.window_focus(true);
        runtime.frame(0.0);
        runtime
    }

    #[test]
    fn holding_a_digit_chords_modifiers_numbers_its_list() {
        let mut runtime = app_runtime();
        let mut shown_after = |mods, seconds: f64| {
            // As a window reports them: no input causes the change, so nothing animates unasked.
            let modifiers = PhysicalInput::Modifiers(mods);
            runtime.physical_key_input_with_modifier(modifiers, None, None, None);
            for _ in 0..(seconds * 60.0) as usize {
                runtime.frame(1.0 / 60.0);
            }
            ["tab-0-digit", "tab-2-digit", "project-1-digit"]
                .map(|key| (runtime.presented(key)).is_some_and(|(_, opacity)| opacity > 0.0))
        };
        let tabs = chord_event(&format!("{}1", TAB_DIGIT.here())).mods;
        let projects = chord_event(&format!("{}1", PROJECT_DIGIT.here())).mods;
        let neither = Mods {
            alt: true,
            shift: true,
            ..projects
        };
        let none = Mods::default();
        assert_eq!(shown_after(tabs, 0.1), [false; 3], "a quick chord");
        assert_eq!(shown_after(tabs, 1.0), [true, true, false]);
        assert_eq!(shown_after(none, 1.0), [false; 3]);
        assert_eq!(shown_after(projects, 1.0), [false, false, true]);
        assert_eq!(shown_after(neither, 1.0), [false; 3]);
    }

    #[test]
    fn holding_a_shortcuts_modifiers_lists_it_until_a_key_is_pressed() {
        let mut runtime = app_runtime();
        let mods = command_event(&runtime.state.config, Command::ToggleSidebar).mods;
        let hold = |runtime: &mut Runtime<State>, mods, seconds: f64| {
            let modifiers = PhysicalInput::Modifiers(mods);
            runtime.physical_key_input_with_modifier(modifiers, None, None, None);
            for _ in 0..(seconds * 60.0) as usize {
                runtime.frame(1.0 / 60.0);
            }
            (runtime.presented("shortcut-popup")).is_some_and(|(_, opacity)| opacity > 0.0)
        };
        assert!(!hold(&mut runtime, mods, 0.3), "a quick chord");
        assert!(hold(&mut runtime, mods, 1.0));
        press_command(&mut runtime, Command::ToggleSidebar);
        assert!(!hold(&mut runtime, mods, 1.0), "the key was pressed");
        assert!(!hold(&mut runtime, Mods::default(), 1.0));
        assert!(hold(&mut runtime, mods, 1.0), "held afresh");
    }

    #[test]
    fn only_the_first_nine_tabs_have_digits() {
        let mut state = workspace_state();
        for _ in 0..7 {
            let tab = crate::scenes::fixture_tab("shell", b"");
            state.workspace.projects[0].tabs.push(tab);
        }
        state.digits_shown = Some(List::Tabs);
        let runtime = runtime_with(state);
        assert!(runtime.find("tab-8-digit").is_some());
        assert!(runtime.find("tab-9").is_some() && runtime.find("tab-9-digit").is_none());
    }

    #[test]
    fn shifted_tab_digits_do_not_switch_tabs() {
        let mut runtime = workspace_runtime();
        let shifted = chord_event(&format!("shift+{}2", TAB_DIGIT.here()));
        let digit = chord_event(&format!("{}2", TAB_DIGIT.here())).key.clone();
        press(&mut runtime, shifted.key.clone(), shifted.mods);
        press(&mut runtime, digit, shifted.mods);
        let workspace = &runtime.state.workspace;
        assert_eq!((workspace.active, workspace.projects[0].active_tab), (0, 0));
    }

    fn sidebar_width(runtime: &Runtime<State>) -> f32 {
        runtime
            .presented("sidebar")
            .map_or(-1.0, |(rect, _)| rect[2])
    }

    fn zoomed(commands: &[Command]) -> Runtime<State> {
        let mut state = State::default();
        show_scene(&mut state, SCENE_FIXTURE);
        let mut runtime = runtime_with(state);
        for command in commands {
            press_command(&mut runtime, *command);
        }
        runtime
    }

    #[test]
    fn command_equals_and_minus_zoom_the_font_by_one_point() {
        let base = State::default().font_size();
        assert_eq!(zoomed(&[Command::ZoomIn]).state.font_size(), base + 1.0);
        assert_eq!(
            zoomed(&[Command::ZoomIn, Command::ZoomIn, Command::ZoomOut])
                .state
                .font_size(),
            base + 1.0
        );
        assert_eq!(zoomed(&[Command::ZoomOut]).state.font_size(), base - 1.0);
    }

    #[test]
    fn command_zero_restores_the_configured_size() {
        let base = State::default().font_size();
        assert_eq!(
            zoomed(&[Command::ZoomIn, Command::ZoomIn, Command::ZoomReset])
                .state
                .font_size(),
            base
        );
        assert_eq!(
            zoomed(&[Command::ZoomOut, Command::ZoomReset])
                .state
                .font_size(),
            base
        );
    }

    #[test]
    fn zoom_stops_at_the_limits() {
        assert_eq!(
            zoomed(&[Command::ZoomIn; 80]).state.font_size(),
            MAX_FONT_SIZE
        );
        assert_eq!(
            zoomed(&[Command::ZoomOut; 80]).state.font_size(),
            MIN_FONT_SIZE
        );
        let mut runtime = zoomed(&[Command::ZoomOut; 80]);
        press_command(&mut runtime, Command::ZoomIn);
        assert_eq!(runtime.state.font_size(), MIN_FONT_SIZE + 1.0);
    }

    #[test]
    fn zoom_leaves_the_configured_size_alone() {
        let base = State::default().config.font.size;
        assert_eq!(zoomed(&[Command::ZoomIn]).state.config.font.size, base);
    }

    #[test]
    fn collapsing_with_several_projects_leaves_a_rail_of_project_tabs() {
        let mut runtime = workspace_runtime();
        press_command(&mut runtime, Command::ToggleSidebar);
        settle(&mut runtime);
        assert_eq!(sidebar_width(&runtime), RAIL_WIDTH);
        click(&mut runtime, "project-1");
        assert_eq!(runtime.state.workspace.active, 1);
    }

    #[test]
    fn collapsing_with_one_project_slides_the_sidebar_away_and_the_toggle_restores_it() {
        let mut state = State::default();
        show_scene(&mut state, SCENE_FIXTURE);
        let mut runtime = runtime_with(state);
        press_command(&mut runtime, Command::ToggleSidebar);
        runtime.frame(2.0 / 60.0);
        let sliding = sidebar_width(&runtime);
        assert!(0.0 < sliding && sliding < SIDEBAR_WIDTH, "{sliding}");
        settle(&mut runtime);
        assert_eq!(sidebar_width(&runtime), 0.0);
        assert!(runtime.find("project-0").is_none());
        click(&mut runtime, "sidebar-toggle");
        settle(&mut runtime);
        assert_eq!(sidebar_width(&runtime), SIDEBAR_WIDTH);
    }

    #[test]
    fn command_shift_brackets_cycle_tabs() {
        let mut runtime = workspace_runtime();
        press_command(&mut runtime, Command::PrevTab);
        assert_eq!(runtime.state.workspace.projects[0].active_tab, 2);
        press_command(&mut runtime, Command::NextTab);
        assert_eq!(runtime.state.workspace.projects[0].active_tab, 0);
    }

    #[test]
    fn command_w_closes_the_active_tab() {
        let mut runtime = workspace_runtime();
        press_command(&mut runtime, Command::CloseTab);
        let titles: Vec<_> = runtime.state.workspace.projects[0]
            .tabs
            .iter()
            .map(|tab| tab.title.as_str())
            .collect();
        assert_eq!(titles, ["shell", "lazygit"]);
    }

    fn middle_click(runtime: &mut Runtime<State>, key: &str) {
        let (x, y) = runtime.find(key).unwrap();
        runtime.button_down(x, y, PointerButton::Middle);
        runtime.button_up(x, y, PointerButton::Middle);
        runtime.frame(1.0 / 60.0);
    }

    #[test]
    fn a_tab_closes_from_its_button_a_middle_click_or_its_menu() {
        let closes: [fn(&mut Runtime<State>); 3] = [
            |runtime| click(runtime, "tab-close-1"),
            |runtime| middle_click(runtime, "tab-1"),
            |runtime| {
                let (x, y) = runtime.find("tab-1").unwrap();
                runtime.secondary_down(x, y);
                runtime.secondary_up(x, y);
                runtime.frame(1.0 / 60.0);
                runtime.resolve_popup(Some("close")).unwrap();
                runtime.frame(1.0 / 60.0);
            },
        ];
        for close in closes {
            let mut runtime = workspace_runtime();
            press_command(&mut runtime, Command::NextTab);
            press_command(&mut runtime, Command::NextTab);
            settle(&mut runtime);
            close(&mut runtime);
            assert_eq!(tab_titles(&runtime), ["claude", "lazygit"]);
            let project = &runtime.state.workspace.projects[0];
            assert_eq!(project.active_tab, 1, "lazygit stays shown");
            press_command(&mut runtime, Command::ReopenTab);
            assert_eq!(tab_titles(&runtime), ["claude", "shell", "lazygit"]);
        }
    }

    #[test]
    fn closing_a_background_tab_with_a_program_shows_it_and_asks() {
        let mut runtime = workspace_runtime();
        runtime.state.workspace.projects[0].tabs[1].command = Some("vim".to_owned());
        click(&mut runtime, "tab-close-1");
        settle(&mut runtime);
        assert!(runtime.find("close-confirm").is_some());
        assert_eq!(runtime.state.workspace.projects[0].active_tab, 1);
        press(&mut runtime, Key::Enter, Mods::default());
        assert_eq!(tab_titles(&runtime), ["claude", "lazygit"]);
    }

    #[test]
    fn a_closed_tab_reopens_with_its_process_until_the_undo_timeout() {
        let folder = tempfile::tempdir().unwrap();
        let pid_file = folder.path().join("pid");
        let command = format!("echo $$ > '{}'; exec sleep 60", pid_file.display());
        let mut state = workspace_state();
        let tab = state.spawn_tab("sleep", Some(&command), folder.path());
        state.workspace.add_tab(tab);
        let mut runtime = runtime_with(state);
        let pid = wait_for_pid(&pid_file);
        let close = |runtime: &mut Runtime<State>| {
            press_command(runtime, Command::CloseTab);
            press(runtime, Key::Enter, Mods::default());
            assert_eq!(tab_titles(runtime), ["claude", "shell", "lazygit"]);
        };
        close(&mut runtime);
        press_command(&mut runtime, Command::ReopenTab);
        assert_eq!(
            tab_titles(&runtime),
            ["claude", "shell", "lazygit", "sleep"]
        );
        let running = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None);
        assert_eq!(running, Ok(()));
        close(&mut runtime);
        runtime.frame(6.0);
        wait_for_pid_exit(pid, Duration::from_secs(10), "the closed tab");
        press_command(&mut runtime, Command::ReopenTab);
        assert_eq!(tab_titles(&runtime), ["claude", "shell", "lazygit"]);
    }

    #[test]
    fn the_active_project_always_shows_its_close_button() {
        let mut runtime = runtime_with(workspace_state());
        assert!(runtime.find("project-close-0").is_some());
        assert!(runtime.find("project-close-1").is_none());
        click(&mut runtime, "project-close-0");
        assert_eq!(runtime.state.workspace.projects.len(), 1);
    }

    #[test]
    fn hovering_an_inactive_project_reveals_its_close_button_and_clicking_closes_it() {
        let mut runtime = runtime_with(workspace_state());
        hover(&mut runtime, "project-1");
        assert!(runtime.find("project-close-1").is_some());
        click(&mut runtime, "project-close-1");
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.projects.len(), 1);
        assert_eq!(workspace.active, 0);
    }

    #[test]
    fn a_middle_click_closes_a_project_in_the_sidebar_or_the_rail_and_asks_when_it_runs() {
        for rail in [false, true] {
            let mut runtime = workspace_runtime();
            if rail {
                press_command(&mut runtime, Command::ToggleSidebar);
                settle(&mut runtime);
            }
            runtime.state.workspace.projects[1].tabs[0].command = Some("claude".to_owned());
            middle_click(&mut runtime, "project-1");
            assert!(runtime.find("close-confirm").is_some());
            assert_eq!(runtime.state.workspace.active, 0);
            press(&mut runtime, Key::Escape, Mods::default());
            assert_eq!(runtime.state.workspace.projects.len(), 2);
            runtime.state.workspace.projects[1].tabs[0].command = None;
            middle_click(&mut runtime, "project-1");
            let workspace = &runtime.state.workspace;
            assert_eq!(workspace.projects.len(), 1);
            assert_eq!(workspace.projects[0].name, "benches");
        }
    }

    #[test]
    fn dragging_a_project_shows_a_closed_hand_and_a_click_does_not() {
        let mut runtime = runtime_with(workspace_state());
        let (x, y) = runtime.find("project-0").unwrap();
        runtime.pointer_move(x, y);
        runtime.pointer_down(x, y);
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            runtime.cursor(),
            Cursor::Default,
            "pressed, not yet dragged"
        );
        runtime.pointer_move(x + 10.0, y + 10.0);
        runtime.pointer_move(x + 40.0, y + 20.0);
        runtime.frame(2.0 / 60.0);
        assert_eq!(runtime.cursor(), Cursor::Grabbing);
        runtime.pointer_up(x, y);
        runtime.frame(3.0 / 60.0);
        assert_eq!(runtime.cursor(), Cursor::Default);
        assert!(runtime.state.dragging.is_none());
    }

    #[test]
    fn closing_a_running_inactive_project_asks_without_selecting_it() {
        let mut runtime = tray_runtime();
        runtime.state.workspace.projects[1].tabs[0].command = Some("claude".to_owned());
        hover(&mut runtime, "project-1");
        click(&mut runtime, "project-close-1");
        assert!(runtime.find("close-confirm").is_some());
        assert_eq!(runtime.state.workspace.active, 0);
        press(&mut runtime, Key::Escape, Mods::default());
        assert_eq!(runtime.state.workspace.projects.len(), 2);
        hover(&mut runtime, "project-1");
        click(&mut runtime, "project-close-1");
        press(&mut runtime, Key::Enter, Mods::default());
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.projects.len(), 1);
        assert_eq!(workspace.projects[0].name, "benches");
    }

    fn command_tab_runtime() -> Runtime<State> {
        let mut state = workspace_state();
        state.workspace.projects[0].tabs[0].command = Some("claude".to_owned());
        runtime_with(state)
    }

    fn tab_titles(runtime: &Runtime<State>) -> Vec<&str> {
        let tabs = &runtime.state.workspace.projects[0].tabs;
        tabs.iter().map(|tab| tab.title.as_str()).collect()
    }

    #[test]
    fn the_plus_button_opens_a_shell_tab() {
        let mut runtime = workspace_runtime();
        click(&mut runtime, "new-tab");
        assert_eq!(
            tab_titles(&runtime),
            ["claude", "shell", "lazygit", "shell"]
        );
    }

    #[test]
    fn command_w_on_a_running_command_asks_and_escape_keeps_it() {
        let mut runtime = command_tab_runtime();
        press_command(&mut runtime, Command::CloseTab);
        assert!(runtime.find("close-confirm").is_some());
        press(&mut runtime, Key::Escape, Mods::default());
        assert!(runtime.find("close-confirm").is_none());
        assert_eq!(tab_titles(&runtime), ["claude", "shell", "lazygit"]);
    }

    fn reject_paste(runtime: &mut Runtime<State>) {
        let session = runtime.state.session().map(Session::id).unwrap();
        runtime.state.confirms.push(Confirm::Paste {
            session,
            text: "rm -rf x\n".to_owned(),
        });
    }

    #[test]
    fn closing_a_project_lists_what_it_would_end() {
        let mut state = command_tab_runtime().state;
        request_close_project(&mut state, 0);
        let [Confirm::CloseProject { running, .. }] = &state.confirms[..] else {
            panic!("the close should ask once");
        };
        assert_eq!(running[..], ["claude"]);
    }

    #[test]
    fn enter_answers_the_newest_confirmation_first() {
        let mut runtime = command_tab_runtime();
        // Not a confirm for the closing tab's session, which poll drops once the tab is gone.
        let root = runtime.state.workspace.projects[0].root.clone();
        let running = vec!["claude".to_owned()];
        (runtime.state.confirms).push(Confirm::CloseProject { root, running });
        press_command(&mut runtime, Command::CloseTab);
        press(&mut runtime, Key::Enter, Mods::default());
        assert_eq!(tab_titles(&runtime), ["shell", "lazygit"]);
        assert!(matches!(
            runtime.state.confirms[..],
            [Confirm::CloseProject { .. }]
        ));
    }

    #[test]
    fn escape_dismisses_a_newer_paste_before_the_older_close() {
        let mut runtime = command_tab_runtime();
        press_command(&mut runtime, Command::CloseTab);
        reject_paste(&mut runtime);
        press(&mut runtime, Key::Escape, Mods::default());
        assert!(matches!(
            runtime.state.confirms[..],
            [Confirm::Close { .. }]
        ));
        press(&mut runtime, Key::Escape, Mods::default());
        assert_eq!(tab_titles(&runtime), ["claude", "shell", "lazygit"]);
    }

    #[test]
    fn only_the_newest_confirmation_shows() {
        let mut runtime = command_tab_runtime();
        press_command(&mut runtime, Command::CloseTab);
        reject_paste(&mut runtime);
        runtime.invalidate();
        settle(&mut runtime);
        assert!(runtime.find("paste-confirm").is_some());
        assert!(runtime.find("close-confirm").is_none());
        click(&mut runtime, "paste-confirm-no");
        settle(&mut runtime);
        assert!(runtime.find("paste-confirm").is_none());
        assert!(runtime.find("close-confirm").is_some());
    }

    #[test]
    fn enter_confirms_closing_a_running_command() {
        let mut runtime = command_tab_runtime();
        press_command(&mut runtime, Command::CloseTab);
        press(&mut runtime, Key::Enter, Mods::default());
        assert_eq!(tab_titles(&runtime), ["shell", "lazygit"]);
    }

    #[test]
    fn removing_a_running_tray_process_opens_its_drawer_and_asks() {
        let mut runtime = tray_runtime();
        runtime.state.workspace.projects[0].tray[0].command = Some("pnpm dev".to_owned());
        runtime.update(|state, _| tray_action(state, 0, Some("remove")));
        runtime.frame(1.0);
        assert!(runtime.find("close-confirm").is_some());
        assert_eq!(runtime.state.workspace.projects[0].tray.len(), 3);
        press(&mut runtime, Key::Enter, Mods::default());
        assert_eq!(runtime.state.workspace.projects[0].tray.len(), 2);
    }

    #[test]
    fn closing_a_background_project_asks_and_survives_polls() {
        let mut runtime = workspace_runtime();
        runtime.state.workspace.projects[1].tabs[0].command = Some("claude".to_owned());
        let count = runtime.state.workspace.projects.len();
        runtime.update(|state, _| {
            request_close_project(state, 1);
            request_close_project(state, 1);
        });
        runtime.state.workspace.select_project(1);
        runtime.frame(1.0);
        assert_eq!(runtime.state.confirms.len(), 1);
        assert_eq!(runtime.state.workspace.projects.len(), count);
        press(&mut runtime, Key::Enter, Mods::default());
        assert_eq!(runtime.state.workspace.projects.len(), count - 1);
    }

    #[test]
    fn closing_a_project_asks_without_a_focused_session() {
        let mut runtime = workspace_runtime();
        runtime.state.workspace.projects[0].tabs.clear();
        runtime.state.workspace.projects[1].tabs[0].command = Some("claude".to_owned());
        assert!(runtime.state.session().is_none());
        runtime.update(|state, _| request_close_project(state, 1));
        runtime.frame(1.0);
        assert_eq!(runtime.state.confirms.len(), 1);
    }

    #[test]
    fn a_project_confirm_is_dropped_once_the_project_is_gone() {
        let mut runtime = workspace_runtime();
        runtime.state.workspace.projects[1].tabs[0].command = Some("claude".to_owned());
        runtime.update(|state, _| request_close_project(state, 1));
        runtime.update(|state, _| state.workspace.close_project(1));
        runtime.frame(1.0);
        assert!(runtime.state.confirms.is_empty());
    }

    #[test]
    fn command_w_in_the_drawer_removes_its_process_and_keeps_the_tabs() {
        let mut runtime = tray_runtime();
        click(&mut runtime, "chip-1");
        press_command(&mut runtime, Command::CloseTab);
        let project = &runtime.state.workspace.projects[0];
        let tray: Vec<_> = project.tray.iter().map(|tab| tab.title.as_str()).collect();
        assert_eq!(tray, ["pnpm dev", "storybook"]);
        assert_eq!(project.tabs.len(), 3);
        assert_eq!(drawer_id(&runtime), None);
        click(&mut runtime, "chip-0");
        click(&mut runtime, "terminal");
        press_command(&mut runtime, Command::CloseTab);
        let project = &runtime.state.workspace.projects[0];
        assert_eq!(project.tray.len(), 2);
        assert_eq!(project.tabs.len(), 2);
    }

    #[test]
    fn command_n_opening_a_known_folder_selects_its_project() {
        let mut runtime = workspace_runtime();
        press_command(&mut runtime, Command::OpenProject);
        runtime
            .resolve_file_dialog(Some(PathBuf::from("/dev/site")))
            .unwrap();
        runtime.frame(2.0 / 60.0);
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.projects.len(), 2);
        assert_eq!(workspace.active, 1);
    }

    #[test]
    fn change_project_folder_replaces_the_active_projects_root() {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Text("change".into()), Mods::default());
        press(&mut runtime, Key::Enter, Mods::default());
        runtime
            .resolve_file_dialog(Some(PathBuf::from("/dev/moved")))
            .unwrap();
        runtime.frame(2.0 / 60.0);
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.projects.len(), 2);
        assert_eq!(
            workspace.projects[workspace.active].root,
            Path::new("/dev/moved")
        );
        assert_eq!(workspace.projects[workspace.active].name, "moved");
    }

    #[test]
    fn command_up_and_down_are_workspace_shortcuts_and_plain_arrows_are_not() {
        let mut state = workspace_state();
        let mut tx = Tx::default();
        for command in [Command::PrevPrompt, Command::NextPrompt] {
            let event = command_event(&state.config, command);
            assert!(on_key(&mut state, &event, &mut tx));
            let plain = KeyEvent {
                key: event.key.clone(),
                mods: Mods::default(),
            };
            assert!(shortcut(&mut state, &plain, &mut tx).is_none());
        }
        assert_eq!(Command::SelectLastOutput.chord(&state.config), None);
    }

    fn tray_runtime() -> Runtime<State> {
        let mut state = workspace_state();
        add_scene_tray(&mut state);
        runtime_with(state)
    }

    fn drawer_height(runtime: &Runtime<State>) -> f32 {
        runtime
            .presented("drawer")
            .map_or(-1.0, |(rect, _)| rect[3])
    }

    fn drawer_id(runtime: &Runtime<State>) -> Option<u64> {
        runtime.state.workspace.drawer_session().map(Session::id)
    }

    fn tray_id(runtime: &Runtime<State>, index: usize) -> Option<u64> {
        Some(runtime.state.workspace.projects[0].tray[index].session.id())
    }

    #[test]
    fn clicking_a_chip_slides_its_drawer_open_and_again_closes_it() {
        let mut runtime = tray_runtime();
        assert_eq!(drawer_height(&runtime), 0.0);
        click(&mut runtime, "chip-1");
        assert_eq!(drawer_id(&runtime), tray_id(&runtime, 1));
        runtime.frame(2.0 / 60.0);
        let sliding = drawer_height(&runtime);
        assert!(0.0 < sliding && sliding < DRAWER_HEIGHT, "{sliding}");
        let panel = runtime.presented("drawer-panel").map(|(rect, _)| rect[3]);
        assert_eq!(panel, Some(DRAWER_HEIGHT));
        settle(&mut runtime);
        assert_eq!(drawer_height(&runtime), DRAWER_HEIGHT);
        click(&mut runtime, "chip-1");
        settle(&mut runtime);
        assert_eq!(drawer_id(&runtime), None);
        assert_eq!(drawer_height(&runtime), 0.0);
    }

    #[test]
    fn clicking_a_terminal_sends_keys_to_it() {
        let mut runtime = tray_runtime();
        click(&mut runtime, "chip-0");
        settle(&mut runtime);
        let focused = |runtime: &Runtime<State>| runtime.state.session().map(Session::id);
        assert_eq!(focused(&runtime), tray_id(&runtime, 0));
        click(&mut runtime, "terminal");
        let tab = runtime.state.workspace.active_session().map(Session::id);
        assert_eq!(focused(&runtime), tab);
        click(&mut runtime, "drawer-terminal");
        assert_eq!(focused(&runtime), tray_id(&runtime, 0));
    }

    #[test]
    fn command_j_toggles_the_last_drawer() {
        let mut runtime = tray_runtime();
        click(&mut runtime, "chip-2");
        click(&mut runtime, "chip-2");
        press_command(&mut runtime, Command::ToggleDrawer);
        assert_eq!(drawer_id(&runtime), tray_id(&runtime, 2));
        press_command(&mut runtime, Command::ToggleDrawer);
        assert_eq!(drawer_id(&runtime), None);
    }

    fn overlay_id(runtime: &Runtime<State>) -> Option<u64> {
        runtime.state.workspace.overlay_session().map(Session::id)
    }

    fn overlay_runtime() -> Runtime<State> {
        let mut state = workspace_state();
        state
            .workspace
            .show_overlay(Some(fixture_tab("lazygit", b"")));
        state.workspace.hide_overlay();
        runtime_with(state)
    }

    #[test]
    fn command_g_toggles_the_same_overlay_process() {
        let mut runtime = overlay_runtime();
        assert_eq!(overlay_id(&runtime), None);
        assert_eq!(runtime.find("overlay-panel"), None);
        let kept = runtime
            .state
            .workspace
            .overlay_sessions()
            .next()
            .map(Session::id);
        press_command(&mut runtime, Command::ToggleGit);
        assert_eq!(overlay_id(&runtime), kept);
        assert!(runtime.find("overlay-panel").is_some());
        press_command(&mut runtime, Command::ToggleGit);
        assert_eq!(overlay_id(&runtime), None);
        press_command(&mut runtime, Command::ToggleGit);
        assert_eq!(overlay_id(&runtime), kept);
    }

    #[test]
    fn the_overlay_panel_fades_in_by_itself_so_its_blur_shows_at_once() {
        let mut runtime = overlay_runtime();
        press_command(&mut runtime, Command::ToggleGit);
        runtime.frame(1.0 / 60.0);
        runtime.frame(2.0 / 60.0);
        let elements = runtime.elements();
        let panel = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("overlay-panel"))
            .unwrap();
        assert!(panel.backdrop_blur > 0.0);
        assert!(panel.opacity < 1.0, "the panel isn't fading in");
        let fades_around = elements.iter().any(|element| {
            element.opacity < 1.0 && panel.path.starts_with(&format!("{}/", element.path))
        });
        assert!(!fades_around, "an ancestor of {} fades", panel.path);
    }

    #[test]
    fn the_overlay_panel_fits_whole_cells_with_even_padding() {
        let mut state = workspace_state();
        let metrics = Metrics {
            cell_width: 17,
            cell_height: 35,
            padding: 12.0,
            scale: 2.0,
        };
        let project = &mut state.workspace.projects[0];
        project.tabs[project.active_tab].session = Session::fixture(Grid {
            metrics,
            ..fixture_grid(b"")
        });
        state
            .workspace
            .show_overlay(Some(fixture_tab("lazygit", b"")));
        let mut runtime = runtime_with(state);
        runtime.frame(1.0 / 60.0);
        let pixels = |key: &str| runtime.presented(key).unwrap().0.map(|points| points * 2.0);
        let [layer_x, layer_y, layer_width, layer_height] = pixels("overlay-layer");
        let [x, y, width, height] = pixels("overlay-terminal");
        assert_eq!((width - 24.0) % 17.0, 0.0, "{width} wide");
        assert_eq!((height - 24.0) % 35.0, 0.0, "{height} high");
        let centred = |before: f32, after: f32| (before - after).abs() <= 1.0;
        assert!(centred(x - layer_x, layer_x + layer_width - x - width));
        assert!(centred(y - layer_y, layer_y + layer_height - y - height));
        assert_eq!((x.fract(), y.fract()), (0.0, 0.0));
    }

    #[test]
    fn the_overlay_runs_the_configured_git_command_titled_git() {
        let mut state = workspace_state();
        state.config.git_command = Some("sleep 5".to_owned());
        let mut runtime = runtime_with(state);
        press_command(&mut runtime, Command::ToggleGit);
        let tab = runtime.state.workspace.projects[0]
            .overlay
            .as_ref()
            .unwrap();
        assert_eq!(tab.command.as_deref(), Some("sleep 5"));
        assert_eq!(tab.title, "git");
    }

    #[test]
    fn command_g_does_nothing_when_the_git_command_is_blank() {
        let mut state = workspace_state();
        state.config.git_command = Some(String::new());
        let mut runtime = runtime_with(state);
        press_command(&mut runtime, Command::ToggleGit);
        assert!(runtime.state.workspace.projects[0].overlay.is_none());
        assert_eq!(overlay_id(&runtime), None);
    }

    #[test]
    fn the_first_command_g_starts_an_overlay_for_the_project() {
        let mut runtime = runtime_with(workspace_state());
        press_command(&mut runtime, Command::ToggleGit);
        assert!(overlay_id(&runtime).is_some());
        let titles: Vec<_> = runtime.state.workspace.projects[0]
            .tabs
            .iter()
            .map(|tab| tab.title.as_str())
            .collect();
        assert_eq!(titles, ["claude", "shell", "lazygit"]);
    }

    #[test]
    fn the_overlay_takes_keys_and_escape_reaches_it() {
        let mut runtime = overlay_runtime();
        press_command(&mut runtime, Command::ToggleGit);
        assert_eq!(
            runtime.state.session().map(Session::id),
            overlay_id(&runtime)
        );
        press(&mut runtime, Key::Escape, Mods::default());
        assert_eq!(
            overlay_id(&runtime),
            runtime.state.session().map(Session::id)
        );
        assert!(overlay_id(&runtime).is_some());
    }

    #[test]
    fn clicking_outside_the_overlay_hides_it_and_inside_does_not() {
        let mut runtime = overlay_runtime();
        press_command(&mut runtime, Command::ToggleGit);
        click(&mut runtime, "overlay-terminal");
        assert!(overlay_id(&runtime).is_some());
        let (rect, _) = runtime.presented("overlay-layer").unwrap();
        let (x, y) = (rect[0] + 4.0, rect[1] + 4.0);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(2.0 / 60.0);
        assert_eq!(overlay_id(&runtime), None);
    }

    #[test]
    fn a_failing_overlay_process_stays_shown_with_its_status() {
        let mut state = workspace_state();
        let tab = state.spawn_tab(
            "lazygit",
            Some("sh -c 'sleep 0.2; exit 3'"),
            Path::new("/tmp"),
        );
        state.workspace.show_overlay(Some(tab));
        let mut runtime = runtime_with(state);
        frame_until(&mut runtime, "the overlay process to exit", |runtime| {
            !runtime
                .state
                .workspace
                .focused_tab()
                .is_some_and(|(_, tab)| tab.status == Status::Running)
        });
        let status = runtime.state.workspace.overlay_session().map(|_| {
            runtime
                .state
                .workspace
                .focused_tab()
                .map(|(_, tab)| tab.status.clone())
        });
        assert_eq!(status, Some(Some(Status::Failed("exit 3".to_owned()))));
        assert!(runtime.find("restart-hint").is_some());
    }

    #[test]
    fn an_exiting_overlay_process_is_dropped_so_the_next_toggle_starts_afresh() {
        let mut state = workspace_state();
        let tab = state.spawn_tab("lazygit", Some("sleep 0.2"), Path::new("/tmp"));
        state.workspace.show_overlay(Some(tab));
        let mut runtime = runtime_with(state);
        frame_until(&mut runtime, "the overlay to be dropped", |runtime| {
            runtime.state.workspace.overlay_sessions().count() == 0
        });
        assert_eq!(overlay_id(&runtime), None);
    }

    #[test]
    fn a_chip_menu_removes_its_process() {
        let mut runtime = tray_runtime();
        let (x, y) = runtime.find("chip-1").unwrap();
        runtime.secondary_down(x, y);
        runtime.secondary_up(x, y);
        runtime.frame(1.0 / 60.0);
        runtime.resolve_popup(Some("remove")).unwrap();
        runtime.frame(2.0 / 60.0);
        let titles: Vec<_> = runtime.state.workspace.projects[0]
            .tray
            .iter()
            .map(|tab| tab.title.as_str())
            .collect();
        assert_eq!(titles, ["pnpm dev", "storybook"]);
    }

    #[test]
    fn a_chip_menu_acts_on_the_process_it_opened_on_after_the_tray_changes() {
        let mut runtime = tray_runtime();
        open_menu(&mut runtime, "chip-1");
        runtime.state.workspace.projects[0].tray.remove(0);
        pick(&mut runtime, "remove").unwrap();
        let titles: Vec<_> = runtime.state.workspace.projects[0]
            .tray
            .iter()
            .map(|tab| tab.title.as_str())
            .collect();
        assert_eq!(titles, ["storybook"]);
    }

    fn live_tray(command: &str) -> Runtime<State> {
        let mut state = State::default();
        state
            .workspace
            .add_project(Project::new("/tmp".into(), vec![]));
        open_tray(&mut state, command, None);
        runtime_with(state)
    }

    fn poll_tray_until(
        runtime: &mut Runtime<State>,
        waiting_for: &str,
        done: impl Fn(&Tab) -> bool,
    ) {
        frame_until(runtime, waiting_for, |runtime| {
            done(&runtime.state.workspace.projects[0].tray[0])
        });
    }

    #[test]
    fn a_crashing_tray_process_shows_as_failed() {
        let mut runtime = live_tray("sh -c 'sleep 0.2; exit 4'");
        poll_tray_until(&mut runtime, "the tray process to exit", |tab| {
            tab.status != Status::Running
        });
        let tray = &runtime.state.workspace.projects[0].tray[0];
        assert_eq!(tray.status, Status::Failed("exit 4".to_owned()));
        assert_eq!(
            runtime.state.workspace.projects[0].attention(),
            Attention::Alert
        );
    }

    #[test]
    fn a_background_tab_reports_progress_and_blocking_to_its_tab_and_project() {
        let mut state = State::default();
        state
            .workspace
            .add_project(Project::new("/tmp".into(), vec![]));
        let command = "sh -c \"sleep 0.5; printf '\\033]9;4;1;50\\a\\033]7501;state=blocked:kind=auth\\a'; sleep 100\"";
        for command in [Some("sleep 100"), Some(command)] {
            let tab = state.spawn_tab("tab", command, Path::new("/tmp"));
            state.workspace.add_tab(tab);
        }
        state.workspace.select_tab(0);
        let mut runtime = runtime_with(state);
        frame_until(&mut runtime, "the background tab's progress", |runtime| {
            runtime.state.workspace.projects[0].tabs[1]
                .progress
                .is_some()
        });
        let project = &runtime.state.workspace.projects[0];
        assert_eq!(
            project.tabs[1].progress,
            Some(Progress {
                kind: ProgressKind::Normal,
                percent: 50
            })
        );
        assert_eq!(project.attention(), Attention::Alert);
    }

    #[test]
    fn restarting_waits_for_the_old_process_then_runs_the_command_again() {
        let mut runtime = live_tray("sleep 100");
        let old = runtime.state.workspace.projects[0].tray[0].session.id();
        restart_tray(&mut runtime.state, 0);
        assert_eq!(
            runtime.state.workspace.projects[0].tray[0].session.id(),
            old
        );
        poll_tray_until(&mut runtime, "the restarted tray process", |tab| {
            tab.session.id() != old
        });
        let tray = &runtime.state.workspace.projects[0].tray[0];
        assert_eq!(tray.status, Status::Running);
        assert_eq!(tray.command.as_deref(), Some("sleep 100"));
    }

    fn run_tray_action_from_palette(runtime: &mut Runtime<State>, query: &str) {
        press_command(runtime, Command::Palette);
        press(runtime, Key::Text(query.into()), Mods::default());
        runtime.frame(0.0);
        runtime.state.palette.selected = 2;
        press(runtime, Key::Enter, Mods::default());
    }

    #[test]
    fn the_palette_restarts_a_tray_process() {
        let mut runtime = live_tray("sleep 100");
        let old = runtime.state.workspace.projects[0].tray[0].session.id();
        run_tray_action_from_palette(&mut runtime, "restart sleep");
        poll_tray_until(&mut runtime, "the restarted tray process", |tab| {
            tab.session.id() != old
        });
        let tray = &runtime.state.workspace.projects[0].tray[0];
        assert_eq!(tray.status, Status::Running);
    }

    #[test]
    fn the_palette_stops_a_tray_process() {
        let mut runtime = live_tray("sleep 100");
        run_tray_action_from_palette(&mut runtime, "stop sleep");
        poll_tray_until(&mut runtime, "the tray process to stop", |tab| {
            tab.status == Status::Stopped
        });
    }

    #[test]
    fn a_tray_process_starts_and_restarts_in_the_shells_folder() {
        let mut state = State::default();
        state
            .workspace
            .add_project(Project::new("/tmp".into(), vec![]));
        open_tab(&mut state, "shell", Some("cd /usr/bin && sleep 100"), None);
        wait_until(
            Duration::from_secs(5),
            || "shell never left /tmp".to_owned(),
            || (state.session().and_then(Session::cwd) == Some("/usr/bin".into())).then_some(()),
        );
        open_tray(&mut state, "sleep 100", None);
        let mut runtime = runtime_with(state);
        let in_usr_bin = |tab: &Tab| tab.session.cwd() == Some("/usr/bin".into());
        poll_tray_until(&mut runtime, "the tray process in /usr/bin", in_usr_bin);
        let old = runtime.state.workspace.projects[0].tray[0].session.id();
        restart_tray(&mut runtime.state, 0);
        poll_tray_until(
            &mut runtime,
            "the restarted tray process in /usr/bin",
            |tab| tab.session.id() != old && in_usr_bin(tab),
        );
    }

    #[test]
    fn a_tray_process_given_a_folder_starts_and_restarts_there() {
        let mut state = State::default();
        state
            .workspace
            .add_project(Project::new("/tmp".into(), vec![]));
        open_tab(&mut state, "shell", Some("sleep 100"), None);
        open_tray(&mut state, "sleep 100", Some(Path::new("/usr/bin")));
        let mut runtime = runtime_with(state);
        let in_usr_bin = |tab: &Tab| tab.session.cwd() == Some("/usr/bin".into());
        poll_tray_until(&mut runtime, "the tray process in /usr/bin", in_usr_bin);
        let old = runtime.state.workspace.projects[0].tray[0].session.id();
        restart_tray(&mut runtime.state, 0);
        poll_tray_until(
            &mut runtime,
            "the restarted tray process in /usr/bin",
            |tab| tab.session.id() != old && in_usr_bin(tab),
        );
    }

    #[test]
    fn the_tray_bar_shows_only_with_tray_processes() {
        assert!(runtime_with(workspace_state()).find("tray-bar").is_none());
        assert!(tray_runtime().find("tray-bar").is_some());
    }

    #[test]
    fn an_empty_workspace_shows_a_hint() {
        let runtime = runtime_with(State::default());
        assert!(runtime.find("empty-hint").is_some());
    }

    fn pending_clipboard(confirm: impl FnOnce(u64) -> Confirm) -> Runtime<State> {
        let mut state = workspace_state();
        let session = state.session().map(Session::id).unwrap();
        state.confirms.push(confirm(session));
        let mut runtime = runtime_with(state);
        runtime.frame(1.0 / 60.0);
        runtime
    }

    fn pending_paste(session: u64) -> Confirm {
        Confirm::Paste {
            session,
            text: "rm -rf x\n".to_owned(),
        }
    }

    fn pending_read(session: u64) -> Confirm {
        Confirm::ClipboardRead {
            session,
            read: ClipboardRequest::Osc52 {
                location: ClipboardLocation::Standard,
                terminator: Terminator::StringTerminator,
            },
        }
    }

    #[test]
    fn a_clipboard_read_asks_before_answering() {
        let runtime = pending_clipboard(pending_read);
        assert!(runtime.find("clipboard-read-confirm").is_some());
        assert!(runtime.find("clipboard-read-confirm-yes").is_some());
    }

    #[test]
    fn escape_refuses_a_clipboard_read() {
        let mut runtime = pending_clipboard(pending_read);
        press(&mut runtime, Key::Escape, Mods::default());
        assert!(runtime.state.confirms.is_empty());
        assert!(runtime.find("clipboard-read-confirm").is_none());
    }

    #[test]
    fn enter_allows_a_clipboard_read() {
        let mut runtime = pending_clipboard(pending_read);
        press(&mut runtime, Key::Enter, Mods::default());
        assert!(runtime.state.confirms.is_empty());
    }

    #[test]
    fn a_clipboard_write_asks_before_replacing_the_clipboard() {
        let mut runtime = pending_clipboard(|session| Confirm::ClipboardWrite {
            session,
            text: "hi".to_owned(),
        });
        assert!(runtime.find("clipboard-write-confirm").is_some());
        press(&mut runtime, Key::Enter, Mods::default());
        assert!(runtime.state.confirms.is_empty());
    }

    #[test]
    fn switching_tabs_dismisses_a_pending_clipboard_read() {
        let mut runtime = pending_clipboard(pending_read);
        click(&mut runtime, "tab-1");
        runtime.frame(2.0 / 60.0);
        assert!(runtime.state.confirms.is_empty());
    }

    #[test]
    fn switching_tabs_dismisses_a_pending_paste() {
        let mut state = workspace_state();
        let session = state.session().map(Session::id).unwrap();
        state.confirms.push(Confirm::Paste {
            session,
            text: "rm -rf x\n".to_owned(),
        });
        let mut runtime = runtime_with(state);
        runtime.frame(1.0 / 60.0);
        assert!(runtime.find("paste-confirm").is_some());
        click(&mut runtime, "tab-1");
        runtime.frame(2.0 / 60.0);
        assert!(runtime.state.confirms.is_empty());
        assert!(runtime.find("paste-confirm").is_none());
    }

    #[test]
    fn tab_and_escape_reach_the_window_after_clicking_a_tab() {
        let mut runtime = runtime_with(workspace_state());
        runtime.on_key = Some(|_, _, _| {
            WINDOW_KEYS.fetch_add(1, Ordering::SeqCst);
            true
        });
        click(&mut runtime, "tab-0");
        runtime.key(KeyEvent {
            key: Key::Tab,
            mods: Mods::default(),
        });
        runtime.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        runtime.key(KeyEvent {
            key: Key::Text(" ".into()),
            mods: Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(WINDOW_KEYS.load(Ordering::SeqCst), 3);
    }

    fn saved_project(root: &str) -> workspace::SavedProject {
        workspace::SavedProject {
            root: root.into(),
            active_tab: 0,
            splits: Vec::new(),
            tabs: vec![workspace::SavedTab {
                title: "sleep".to_owned(),
                command: Some("sleep 100".to_owned()),
                cwd: None,
            }],
            tray: vec![],
        }
    }

    #[test]
    fn the_first_project_starts_in_the_working_directory() {
        let tmp = std::env::temp_dir().canonicalize().unwrap();
        let mut state = State::default();
        state.config.working_directory = tmp.clone();
        let mut runtime = runtime_with(state);
        runtime.state.started = false;
        runtime.frame(1.0 / 60.0);
        let project = &runtime.state.workspace.projects[0];
        assert_eq!(project.root, tmp);
        assert_eq!(project.tabs[0].cwd, Some(tmp));
    }

    #[test]
    fn a_restored_project_starts_its_tabs_when_first_shown() {
        let tmp = std::env::temp_dir().canonicalize().unwrap();
        let saved = SavedWorkspace {
            active: 0,
            sidebar_hidden: false,
            full_disk_access_asked: false,
            sidebar_width: None,
            dock_width: None,
            projects: vec![saved_project("/"), saved_project(tmp.to_str().unwrap())],
        };
        let mut runtime = runtime_with(State {
            workspace: Workspace::restore(saved),
            started: true,
            ..State::default()
        });
        runtime.frame(1.0 / 60.0);
        let launched = |runtime: &Runtime<State>| -> Vec<bool> {
            let projects = &runtime.state.workspace.projects;
            projects.iter().map(|project| project.launched).collect()
        };
        assert_eq!(launched(&runtime), [true, false]);
        let tab = &runtime.state.workspace.projects[0].tabs[0];
        assert_eq!(tab.command.as_deref(), Some("sleep 100"));
        assert_eq!(tab.cwd, Some("/".into()));
        assert!(tab.session.cwd().is_some(), "a real process runs");
        runtime.state.workspace.select_project(1);
        runtime.frame(2.0 / 60.0);
        assert_eq!(launched(&runtime), [true, true]);
    }

    #[test]
    fn the_layout_saves_and_loads_back() {
        let directory = tempfile::tempdir().unwrap();
        let paths = || config::Paths::under(directory.path());
        let mut state = State::default();
        for root in ["/", "/usr"] {
            let tabs = vec![fixture_tab("shell", b"$ "), fixture_tab("claude", b"")];
            state.workspace.add_project(Project::new(root.into(), tabs));
        }
        state.workspace.select_tab(1);
        state.workspace.add_tray(fixture_tab("pnpm dev", b""));
        state.sidebar_hidden = true;
        state.sidebar_width = 260.0;
        state.dock_width = 500.0;
        state.paths = Some(paths());
        save_layout(&state).unwrap();
        let mut loaded = State {
            paths: Some(paths()),
            ..State::default()
        };
        load_layout(&mut loaded);
        assert!(loaded.sidebar_hidden);
        assert_eq!((loaded.sidebar_width, loaded.dock_width), (260.0, 500.0));
        assert_eq!(
            loaded.workspace.snapshot(true),
            state.workspace.snapshot(true)
        );
    }

    #[test]
    fn the_full_disk_access_notice_ignores_keys_and_its_answer_is_saved() {
        let directory = tempfile::tempdir().unwrap();
        let paths = || config::Paths::under(directory.path());
        let mut runtime = workspace_runtime();
        runtime.state.paths = Some(paths());
        runtime.update(|state, _| {
            state.full_disk_access = Some(Link::Url("x-apple.systempreferences:".to_owned()));
        });
        runtime.frame(1.0 / 60.0);
        press(&mut runtime, Key::Enter, Mods::default());
        press(&mut runtime, Key::Escape, Mods::default());
        assert!(runtime.find("full-disk-access").is_some());

        click(&mut runtime, "full-disk-access-dismiss");
        assert!(runtime.find("full-disk-access").is_none());
        let mut loaded = State {
            paths: Some(paths()),
            ..State::default()
        };
        load_layout(&mut loaded);
        assert!(loaded.full_disk_access_asked);
    }

    #[test]
    fn enter_restarts_an_exited_tab() {
        let mut state = State::default();
        state
            .workspace
            .add_project(Project::new("/tmp".into(), vec![]));
        open_tab(&mut state, "quick", Some("sh -c 'exit 0'"), None);
        let mut runtime = runtime_with(state);
        let old = runtime.state.workspace.active_session().map(Session::id);
        let frame = frame_until(&mut runtime, "the restart hint", |runtime| {
            runtime.find("restart-hint").is_some()
        });
        runtime.key(KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        });
        runtime.frame((frame + 1.0) / 60.0);
        let tab = runtime.state.workspace.active_tab().unwrap();
        assert_ne!(Some(tab.session.id()), old);
        assert_eq!(tab.status, Status::Running);
        assert_eq!(tab.command.as_deref(), Some("sh -c 'exit 0'"));
    }

    #[test]
    fn the_palette_hands_the_active_project_to_a_new_window() {
        let mut runtime = workspace_runtime();
        runtime.state.workspace.select_project(1);
        press_command(&mut runtime, Command::Palette);
        press(
            &mut runtime,
            Key::Text("move project".into()),
            Mods::default(),
        );
        runtime.state.palette.selected = 0;
        press(&mut runtime, Key::Enter, Mods::default());
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.projects.len(), 1);
        assert_eq!(
            workspace.project().map(|project| project.name.as_str()),
            Some("benches")
        );

        let mut second = second_window(&runtime.state.fleet, 1);
        second.frame(3.0 / 60.0);
        let adopted = &second.state.workspace;
        assert_eq!(adopted.projects.len(), 1);
        assert_eq!(
            adopted.project().map(|project| project.name.as_str()),
            Some("site")
        );
        assert_eq!(
            adopted.active_tab().map(|tab| tab.title.as_str()),
            Some("claude")
        );
    }

    fn open_menu(runtime: &mut Runtime<State>, key: &str) {
        let (x, y) = runtime.find(key).unwrap();
        runtime.secondary_down(x, y);
        runtime.secondary_up(x, y);
        runtime.frame(1.0 / 60.0);
    }

    fn pick(runtime: &mut Runtime<State>, item: &str) -> Result<(), rune::PopupMenuError> {
        let picked = runtime.resolve_popup(Some(item));
        runtime.frame(2.0 / 60.0);
        picked
    }

    fn pick_from_menu(
        runtime: &mut Runtime<State>,
        key: &str,
        item: &str,
    ) -> Result<(), rune::PopupMenuError> {
        open_menu(runtime, key);
        pick(runtime, item)
    }

    #[test]
    fn a_project_menu_moves_it_to_a_new_window() {
        let mut runtime = workspace_runtime();
        pick_from_menu(&mut runtime, "project-1", "move").unwrap();
        assert_eq!(runtime.state.workspace.projects.len(), 1);
        assert_eq!(runtime.state.fleet.take(1).len(), 1);
    }

    #[test]
    fn a_torn_off_windows_project_menu_moves_its_last_project_to_the_main_window() {
        let fleet = Fleet::default();
        fleet.send(1, Project::new("/tmp".into(), vec![]));
        let mut second = second_window(&fleet, 1);
        assert_eq!(second.shell_request, None);
        pick_from_menu(&mut second, "project-0", "main").unwrap();
        assert_eq!(fleet.take(MAIN_WINDOW).len(), 1);
        assert_eq!(second.shell_request, Some(rune::Shell::Close));
    }

    #[test]
    fn a_lone_projects_menu_offers_no_move_to_a_new_window() {
        let fleet = Fleet::default();
        fleet.send(1, Project::new("/tmp".into(), vec![]));
        let mut second = second_window(&fleet, 1);
        assert!(pick_from_menu(&mut second, "project-0", "move").is_err());
        assert_eq!(second.state.workspace.projects.len(), 1);
    }

    #[test]
    fn the_main_windows_lone_project_opens_no_empty_menu() {
        let mut state = State::default();
        let tabs = vec![fixture_tab("shell", b"$ ")];
        state
            .workspace
            .add_project(Project::new("/tmp".into(), tabs));
        let mut runtime = runtime_with(state);
        open_menu(&mut runtime, "project-0");
        assert!(runtime.popup_menu().is_none());
    }

    #[test]
    fn the_main_windows_project_menu_offers_no_move_to_itself() {
        let mut runtime = workspace_runtime();
        assert!(pick_from_menu(&mut runtime, "project-1", "main").is_err());
        assert_eq!(runtime.state.workspace.projects.len(), 2);
    }

    #[test]
    fn merging_a_torn_off_window_moves_every_project_to_the_main_window() {
        let fleet = Fleet::default();
        for root in ["/tmp", "/usr"] {
            fleet.send(1, Project::new(root.into(), vec![]));
        }
        let mut second = second_window(&fleet, 1);
        assert_eq!(second.shell_request, None);
        press_command(&mut second, Command::Palette);
        press(
            &mut second,
            Key::Text("merge window".into()),
            Mods::default(),
        );
        press(&mut second, Key::Enter, Mods::default());
        second.frame(2.0 / 60.0);
        assert_eq!(second.shell_request, Some(rune::Shell::Close));
        // The headless runtime doesn't run `on_close`, which hands the projects over.
        assert!(fleet.take(MAIN_WINDOW).is_empty());
        on_close(&mut second.state, &mut Tx::default());
        assert_eq!(fleet.take(MAIN_WINDOW).len(), 2);
    }

    #[test]
    fn a_project_menu_moves_the_project_it_opened_on_after_the_projects_change() {
        let fleet = Fleet::default();
        for root in ["/tmp", "/usr", "/var"] {
            fleet.send(1, Project::new(root.into(), vec![]));
        }
        let mut second = second_window(&fleet, 1);
        open_menu(&mut second, "project-1");
        second.state.workspace.take_project(0);
        pick(&mut second, "main").unwrap();
        let moved: Vec<_> = (fleet.take(MAIN_WINDOW).into_iter())
            .map(|project| project.root)
            .collect();
        assert_eq!(moved, [PathBuf::from("/usr")]);
    }

    #[test]
    fn the_last_window_to_quit_saves_every_windows_projects() {
        let directory = tempfile::tempdir().unwrap();
        let paths = config::Paths::under(directory.path());
        let fleet = Fleet::default();
        let window = |window, root: &str| {
            let mut state = State {
                fleet: fleet.clone(),
                window,
                paths: Some(paths.clone()),
                ..State::default()
            };
            let tabs = vec![fixture_tab("shell", b"$ ")];
            state.workspace.add_project(Project::new(root.into(), tabs));
            state
        };
        let (main, second) = (window(MAIN_WINDOW, "/"), window(1, "/usr"));
        save_layout(&second).unwrap();
        assert!(!paths.state().exists());
        save_layout(&main).unwrap();
        let mut loaded = State {
            paths: Some(paths),
            ..State::default()
        };
        load_layout(&mut loaded);
        let roots: Vec<_> = loaded
            .workspace
            .projects
            .iter()
            .map(|project| project.root.clone())
            .collect();
        assert_eq!(roots, [PathBuf::from("/"), PathBuf::from("/usr")]);
    }

    #[test]
    fn a_torn_off_window_closes_when_its_last_project_goes() {
        let fleet = Fleet::default();
        let mut second = second_window(&fleet, 1);
        second.frame(2.0 / 60.0);
        assert_eq!(second.shell_request, Some(rune::Shell::Close));
    }

    #[test]
    fn a_torn_off_window_with_a_project_stays_open() {
        let fleet = Fleet::default();
        let mut second = second_window(&fleet, 1);
        second
            .state
            .workspace
            .add_project(Project::new("/tmp".into(), vec![]));
        second.shell_request = None;
        second.frame(2.0 / 60.0);
        assert_eq!(second.shell_request, None);
    }

    #[test]
    fn moving_a_project_takes_the_waiting_shell_along_but_leaves_a_program_alone() {
        let parent = tempfile::tempdir().unwrap();
        let parent = parent.path().canonicalize().unwrap();
        let worktree = parent.join("it's a worktree");
        std::fs::create_dir(&worktree).unwrap();
        let mut runtime = runtime_with(State::default());
        let state = &mut runtime.state;
        state
            .workspace
            .add_project(Project::new(parent.clone(), Vec::new()));
        open_tab(state, "shell", None, None);
        frame_until(&mut runtime, "the shell's prompt", |runtime| {
            let session = runtime.state.session().unwrap();
            session.grid().lines().iter().any(|line| line.contains('$'))
        });
        let shell = runtime.state.session().unwrap();
        shell.key(crate::input::raw_text("echo half-typed".to_owned()));
        move_project(&mut runtime.state, &worktree);
        assert_eq!(runtime.state.active_root().as_ref(), Some(&worktree));
        frame_until(&mut runtime, "the shell to move", |runtime| {
            runtime.state.session().and_then(Session::cwd).as_ref() == Some(&worktree)
        });

        open_tab(&mut runtime.state, "cat", Some("cat"), None);
        move_project(&mut runtime.state, &parent);
        assert_eq!(runtime.state.active_root(), Some(parent));
        std::thread::sleep(Duration::from_millis(300));
        runtime.frame(1000.0);
        let session = runtime.state.session().unwrap();
        assert!(
            !session
                .grid()
                .lines()
                .iter()
                .any(|line| line.contains("cd "))
        );
        assert_eq!(session.cwd(), Some(worktree));
    }

    #[test]
    fn the_main_window_stays_open_with_no_projects() {
        let mut main = second_window(&Fleet::default(), MAIN_WINDOW);
        main.frame(2.0 / 60.0);
        assert_eq!(main.shell_request, None);
    }

    #[test]
    fn dragging_the_sidebar_edge_resizes_it_within_bounds() {
        let mut runtime = workspace_runtime();
        drag_item(
            &mut runtime,
            "sidebar-resize",
            (SIDEBAR_WIDTH + 80.0, 300.0),
        );
        settle(&mut runtime);
        let width = runtime.state.sidebar_width;
        assert!((width - (SIDEBAR_WIDTH + 80.0)).abs() < 4.0, "{width}");
        assert_eq!(sidebar_width(&runtime), width);
        drag_item(&mut runtime, "sidebar-resize", (10.0, 300.0));
        assert_eq!(runtime.state.sidebar_width, 140.0);
        drag_item(&mut runtime, "sidebar-resize", (900.0, 300.0));
        assert_eq!(runtime.state.sidebar_width, 480.0);
    }

    #[test]
    fn dragging_a_project_out_of_the_sidebar_tears_it_off() {
        let mut runtime = workspace_runtime();
        drag_item(&mut runtime, "project-1", (SIDEBAR_WIDTH + 200.0, 300.0));
        assert_eq!(runtime.state.workspace.projects.len(), 1);
        assert_eq!(runtime.state.fleet.take(1).len(), 1);
    }

    #[test]
    fn dragging_a_project_down_the_sidebar_reorders_it() {
        let mut runtime = workspace_runtime();
        let root = runtime.state.workspace.projects[0].root.clone();
        drag_item(&mut runtime, "project-0", (SIDEBAR_WIDTH - 20.0, 300.0));
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.project_index(&root), Some(1));
        assert_eq!(workspace.active, 1, "still selected");
    }

    #[test]
    fn dragging_a_tab_reorders_it_and_escape_puts_it_back() {
        let mut runtime = workspace_runtime();
        let order = |runtime: &Runtime<State>| -> Vec<u64> {
            let tabs = &runtime.state.workspace.projects[0].tabs;
            tabs.iter().map(|tab| tab.session.id()).collect()
        };
        let before = order(&runtime);
        let (x, y) = runtime.find("tab-0").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_move(x + 20.0, y);
        runtime.pointer_move(900.0, y);
        press(&mut runtime, Key::Escape, Mods::default());
        runtime.pointer_up(900.0, y);
        runtime.frame(2.0 / 60.0);
        assert_eq!(order(&runtime), before);
        assert!(runtime.state.dragging.is_none());

        drag_item(&mut runtime, "tab-0", (900.0, y));
        let mut after = before;
        after.rotate_left(1);
        assert_eq!(order(&runtime), after);
    }

    fn sessions(runtime: &Runtime<State>) -> Vec<u64> {
        let tabs = &runtime.state.workspace.projects[0].tabs;
        tabs.iter().map(|tab| tab.session.id()).collect()
    }

    fn shown(runtime: &Runtime<State>) -> Vec<u64> {
        (runtime.state.workspace.sessions())
            .filter(|session| session.visibility() == Visibility::Shown)
            .map(Session::id)
            .collect()
    }

    #[test]
    fn dropping_a_tab_on_a_terminal_splits_it_and_dropping_it_again_moves_it() {
        let mut runtime = workspace_runtime();
        let [first, second, third] = sessions(&runtime)[..] else {
            panic!("three tabs");
        };
        drag_item(&mut runtime, "tab-2", (930.0, 320.0));
        assert_eq!(sessions(&runtime), [first, third, second]);
        assert_eq!(runtime.state.shown_split().unwrap().panes(), [first, third]);
        assert_eq!(shown(&runtime), [first, third]);
        assert_eq!(runtime.state.session().map(Session::id), Some(third));

        settle(&mut runtime);
        let (left, right) = (pane(&runtime, first), pane(&runtime, third));
        assert!(left.0 < right.0, "{left:?} {right:?}");
        drag_item(&mut runtime, "tab-1", (left.0, 60.0));
        assert_eq!(runtime.state.shown_split().unwrap().panes(), [third, first]);
        settle(&mut runtime);
        let (top, bottom) = (pane(&runtime, third), pane(&runtime, first));
        assert!(top.1 < bottom.1, "{top:?} {bottom:?}");
    }

    fn pane(runtime: &Runtime<State>, session: u64) -> (f32, f32) {
        runtime.find(&format!("pane-{session}")).unwrap()
    }

    #[test]
    fn the_active_tab_dropped_on_its_own_terminal_splits_with_the_tab_beside_it() {
        let mut runtime = workspace_runtime();
        let before = sessions(&runtime);
        drag_item(&mut runtime, "tab-0", (930.0, 320.0));
        let split = runtime.state.shown_split().unwrap();
        assert_eq!(split.panes(), [before[1], before[0]]);
    }

    #[test]
    fn escape_ends_a_drag_over_a_terminal_without_splitting_it() {
        let mut runtime = workspace_runtime();
        let (x, y) = runtime.find("tab-2").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_move(900.0, 300.0);
        runtime.pointer_move(930.0, 320.0);
        runtime.frame(1.0 / 60.0);
        assert!(runtime.find("drop-highlight").is_some());
        press(&mut runtime, Key::Escape, Mods::default());
        runtime.pointer_up(930.0, 320.0);
        runtime.frame(2.0 / 60.0);
        assert!(runtime.find("drop-highlight").is_none());
        assert!(runtime.state.shown_split().is_none());
    }

    #[test]
    fn pressing_a_split_pane_gives_it_the_keys_and_its_divider_resizes_it() {
        let mut state = State::default();
        show_split_scene(&mut state);
        let mut runtime = runtime_with(state);
        settle(&mut runtime);
        let [first, second, third] = sessions(&runtime)[..] else {
            panic!("three tabs");
        };
        assert_eq!(shown(&runtime), [first, second, third]);
        assert_eq!(runtime.state.session().map(Session::id), Some(third));
        let (x, y) = pane(&runtime, first);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(3.0);
        assert_eq!(runtime.state.session().map(Session::id), Some(first));
        assert_eq!(shown(&runtime), [first, second, third]);

        drag_item(&mut runtime, "divider-0", (SIDEBAR_WIDTH + 190.0, 300.0));
        settle(&mut runtime);
        let split = runtime.state.shown_split().unwrap();
        let size = split.pane_size(first, (760.0, 600.0), DIVIDER).unwrap();
        assert!((size.0 - 190.0).abs() < 4.0, "{size:?}");
        let [.., width, _] = runtime.presented(&format!("pane-{first}")).unwrap().0;
        assert!(
            (size.0 - width).abs() < 0.5,
            "{width} drawn, {size:?} sized"
        );
    }

    #[test]
    fn closing_a_split_tab_shows_the_other_alone() {
        let mut runtime = workspace_runtime();
        let before = sessions(&runtime);
        drag_item(&mut runtime, "tab-2", (930.0, 320.0));
        press_command(&mut runtime, Command::CloseTab);
        assert!(runtime.state.shown_split().is_none());
        assert_eq!(runtime.state.session().map(Session::id), Some(before[0]));
        assert!(runtime.state.workspace.projects[0].splits.is_empty());
    }

    #[test]
    fn dragging_a_tab_out_of_the_window_gives_it_a_window_of_its_own() {
        let mut runtime = workspace_runtime();
        let before = sessions(&runtime);
        let root = runtime.state.active_root().unwrap();
        drag_item(&mut runtime, "tab-1", (400.0, 700.0));
        assert_eq!(sessions(&runtime), [before[0], before[2]]);
        let moved = runtime.state.fleet.take(1);
        let [project] = &moved[..] else {
            panic!("{} projects", moved.len());
        };
        assert_eq!(project.root, root);
        assert_eq!(project.active_tab().unwrap().session.id(), before[1]);
    }

    /// Drags `key` out of `from` and lets go at `to` in `into`, as Rune routes the pointer to
    /// the window under it.
    fn drag_between(
        from: &mut Runtime<State>,
        key: &str,
        into: &mut Runtime<State>,
        to: (f32, f32),
    ) {
        carry_into(from, key, into, to);
        into.pointer_up(to.0, to.1);
        into.frame(3.0 / 60.0);
        from.frame(3.0 / 60.0);
        into.frame(4.0 / 60.0);
    }

    fn pick_up(runtime: &mut Runtime<State>, key: &str) {
        let (x, y) = runtime.find(key).unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_move(x + 20.0, y + 10.0);
        runtime.frame(1.0 / 60.0);
    }

    fn carry_into(from: &mut Runtime<State>, key: &str, into: &mut Runtime<State>, to: (f32, f32)) {
        pick_up(from, key);
        from.pointer_leave();
        from.frame(2.0 / 60.0);
        into.pointer_move(to.0, to.1);
        into.frame(2.0 / 60.0);
    }

    /// The scene's window and another showing `/usr`, with one tab.
    fn two_windows() -> (Runtime<State>, Runtime<State>) {
        let main = workspace_runtime();
        let fleet = &main.state.fleet;
        let tabs = vec![fixture_tab("shell", b"$ ")];
        let window = fleet.reserve_window();
        fleet.send(window, Project::new("/usr".into(), tabs));
        let mut second = second_window(fleet, window);
        settle(&mut second);
        (main, second)
    }

    const STRIP: (f32, f32) = (SIDEBAR_WIDTH + 500.0, 18.0);
    /// Below the projects in the sidebar.
    const BLANK_SIDEBAR: (f32, f32) = (60.0, 400.0);

    #[test]
    fn a_tab_dropped_on_another_windows_strip_joins_the_project_shown_there() {
        let (mut main, mut second) = two_windows();
        let (before, there) = (sessions(&main), sessions(&second));
        let root = main.state.active_root();
        drag_between(&mut main, "tab-1", &mut second, STRIP);
        assert_eq!(sessions(&main), [before[0], before[2]]);
        assert_eq!(sessions(&second), [there[0], before[1]]);
        assert_eq!(second.state.workspace.projects.len(), 1);
        assert_eq!(second.state.session().map(Session::id), Some(before[1]));
        let moved = second.state.workspace.active_tab().unwrap();
        assert_eq!(moved.cwd, root, "it restarts where it was");
        assert!(main.state.dragging.is_none());
        assert!(second.state.drop_place.is_none());
    }

    #[test]
    fn a_tab_dropped_on_another_windows_terminal_splits_it() {
        let (mut main, mut second) = two_windows();
        let (moved, there) = (sessions(&main)[1], sessions(&second)[0]);
        carry_into(&mut main, "tab-1", &mut second, (930.0, 320.0));
        assert!(second.find("drop-highlight").is_some());
        assert!(second.find("dragged").is_some());
        second.pointer_up(930.0, 320.0);
        second.frame(3.0 / 60.0);
        main.frame(3.0 / 60.0);
        second.frame(4.0 / 60.0);
        let split = second.state.shown_split().unwrap();
        assert_eq!(split.panes(), [there, moved]);
        assert_eq!(shown(&second), [there, moved]);
        assert!(second.find("dragged").is_none());
    }

    #[test]
    fn a_tab_dropped_on_another_windows_sidebar_keeps_its_own_folder() {
        let (mut main, mut second) = two_windows();
        let (moved, root) = (sessions(&main)[1], main.state.active_root());
        drag_between(&mut main, "tab-1", &mut second, BLANK_SIDEBAR);
        assert_eq!(second.state.workspace.projects.len(), 2);
        assert_eq!(second.state.active_root(), root);
        assert_eq!(second.state.session().map(Session::id), Some(moved));
    }

    #[test]
    fn a_tab_dropped_on_a_project_in_another_windows_sidebar_joins_it() {
        let (mut main, mut second) = two_windows();
        let (moved, there) = (sessions(&main)[1], sessions(&second)[0]);
        let onto = second.find("project-0").unwrap();
        drag_between(&mut main, "tab-1", &mut second, onto);
        assert_eq!(second.state.workspace.projects.len(), 1);
        assert_eq!(sessions(&second), [there, moved]);
    }

    fn roots(runtime: &Runtime<State>) -> Vec<&Path> {
        let projects = &runtime.state.workspace.projects;
        projects.iter().map(|it| it.root.as_path()).collect()
    }

    #[test]
    fn a_tab_dropped_on_a_project_in_the_sidebar_joins_it() {
        let mut runtime = workspace_runtime();
        let before = sessions(&runtime);
        let root = runtime.state.active_root();
        let onto = runtime.find("project-1").unwrap();
        drag_item(&mut runtime, "tab-1", onto);
        assert_eq!(sessions(&runtime), [before[0], before[2]]);
        let workspace = &runtime.state.workspace;
        assert_eq!((workspace.active, workspace.projects[1].tabs.len()), (1, 3));
        let moved = workspace.active_tab().unwrap();
        assert_eq!(moved.session.id(), before[1]);
        assert_eq!(moved.cwd, root, "it restarts where it was");
        assert_eq!(shown(&runtime), [before[1]]);
    }

    #[test]
    fn a_pane_dropped_on_a_project_in_the_sidebar_leaves_its_split() {
        let mut runtime = workspace_runtime();
        let before = sessions(&runtime);
        drag_item(&mut runtime, "tab-2", (930.0, 320.0));
        settle(&mut runtime);
        let onto = runtime.find("project-1").unwrap();
        drag_grip(&mut runtime, before[2], onto);
        let workspace = &runtime.state.workspace;
        assert!(workspace.projects[0].splits.is_empty());
        assert_eq!(workspace.active, 1);
        assert_eq!(runtime.state.session().map(Session::id), Some(before[2]));
    }

    #[test]
    fn a_projects_last_tab_dropped_on_another_closes_the_project() {
        let mut runtime = workspace_runtime();
        let site = runtime.state.workspace.projects[1].root.clone();
        runtime.state.workspace.projects[0].tabs.truncate(1);
        let moved = sessions(&runtime)[0];
        runtime.frame(1.0 / 60.0);
        let onto = runtime.find("project-1").unwrap();
        drag_item(&mut runtime, "tab-0", onto);
        assert_eq!(roots(&runtime), [site]);
        assert_eq!(runtime.state.session().map(Session::id), Some(moved));
    }

    /// Starts dragging `key`, and answers where the zone that opens a project shows, if it does.
    fn new_project_zone(runtime: &mut Runtime<State>, key: &str) -> Option<(f32, f32)> {
        pick_up(runtime, key);
        settle(runtime);
        runtime.find("new-project")
    }

    #[test]
    fn a_tab_from_a_folder_without_a_project_is_offered_a_new_one() {
        let mut runtime = workspace_runtime();
        let moved = sessions(&runtime)[1];
        runtime.state.workspace.projects[0].tabs[1].cwd = Some("/usr/bin".into());
        assert!(runtime.find("new-project").is_none());
        let zone = new_project_zone(&mut runtime, "tab-1").unwrap();
        let [_, last_top, _, last_height] = runtime.presented("project-1").unwrap().0;
        let [_, zone_top, ..] = runtime.presented("new-project").unwrap().0;
        assert!(zone_top >= last_top + last_height, "covers the projects");
        runtime.pointer_move(zone.0, zone.1);
        settle(&mut runtime);
        assert!(runtime.find("drop-highlight").is_some());
        runtime.pointer_up(zone.0, zone.1);
        settle(&mut runtime);
        assert!(runtime.find("new-project").is_none());
        let opened = runtime.state.workspace.project().unwrap();
        assert_eq!(
            (opened.name.as_str(), opened.root.as_path()),
            ("bin", Path::new("/usr/bin"))
        );
        assert_eq!(runtime.state.workspace.projects.len(), 3);
        assert_eq!(runtime.state.session().map(Session::id), Some(moved));
    }

    #[test]
    fn a_crowded_sidebar_keeps_the_new_project_zone_in_view() {
        let mut runtime = crowded_runtime((700.0, 300.0));
        let projects = runtime.state.workspace.projects.len();
        let tab = runtime.state.workspace.projects[0].active_tab;
        runtime.state.workspace.projects[0].tabs[tab].cwd = Some("/usr/bin".into());
        let zone = new_project_zone(&mut runtime, &format!("tab-{tab}")).unwrap();
        assert!(zone.1 < 300.0, "{zone:?}");
        let last = runtime.presented("project-13").unwrap().0;
        assert!(last[1] > zone.1, "{last:?} is scrolled out of view");
        runtime.pointer_move(zone.0, zone.1);
        settle(&mut runtime);
        runtime.pointer_up(zone.0, zone.1);
        settle(&mut runtime);
        assert_eq!(runtime.state.workspace.projects.len(), projects + 1);
        assert_eq!(runtime.state.active_root(), Some("/usr/bin".into()));
    }

    #[test]
    fn a_tab_whose_folder_has_a_project_is_offered_no_new_one() {
        let mut runtime = workspace_runtime();
        assert_eq!(new_project_zone(&mut runtime, "tab-1"), None);
    }

    #[test]
    fn a_tab_dropped_below_the_projects_joins_the_one_open_for_its_folder() {
        let mut runtime = workspace_runtime();
        let moved = sessions(&runtime)[1];
        let site = runtime.state.workspace.projects[1].root.clone();
        runtime.state.workspace.projects[0].tabs[1].cwd = Some(site);
        drag_item(&mut runtime, "tab-1", BLANK_SIDEBAR);
        let workspace = &runtime.state.workspace;
        assert_eq!((workspace.projects.len(), workspace.active), (2, 1));
        assert_eq!(runtime.state.session().map(Session::id), Some(moved));
    }

    #[test]
    fn a_tab_stays_when_dropped_on_its_own_project_or_in_its_folder() {
        let mut runtime = workspace_runtime();
        let before = sessions(&runtime);
        let own = runtime.find("project-0").unwrap();
        for to in [own, BLANK_SIDEBAR] {
            drag_item(&mut runtime, "tab-1", to);
            assert_eq!(sessions(&runtime), before);
            assert_eq!(runtime.state.workspace.projects.len(), 2);
        }
    }

    #[test]
    fn a_tab_dragged_along_the_strip_past_its_start_is_only_reordered() {
        let mut runtime = workspace_runtime();
        let before = sessions(&runtime);
        drag_item(&mut runtime, "tab-1", (60.0, STRIP.1));
        assert_eq!(sessions(&runtime), [before[1], before[0], before[2]]);
        assert_eq!(runtime.state.workspace.projects.len(), 2);
    }

    #[test]
    fn a_dropped_tab_goes_by_the_folder_its_shell_changed_to() {
        let link_home = tempfile::tempdir().unwrap();
        let root = link_home.path().join("project");
        std::os::unix::fs::symlink("/usr", &root).unwrap();
        let mut state = State::default();
        let staying = state.spawn_tab("staying", Some("sleep 100"), &root);
        let leaving = state.spawn_tab("leaving", Some("cd /usr/bin && sleep 100"), &root);
        let moved = leaving.session.id();
        (state.workspace).add_project(Project::new(root.clone(), vec![staying, leaving]));
        let mut runtime = runtime_with(state);
        frame_until(&mut runtime, "the shells in their folders", |runtime| {
            let tabs = &runtime.state.workspace.projects[0].tabs;
            let at = |tab: &Tab, path: &str| tab.session.cwd() == Some(path.into());
            at(&tabs[0], "/usr") && at(&tabs[1], "/usr/bin")
        });
        drag_item(&mut runtime, "tab-0", BLANK_SIDEBAR);
        assert_eq!(roots(&runtime), [&root], "a symlink to its folder");
        let zone = new_project_zone(&mut runtime, "tab-1").unwrap();
        runtime.pointer_up(zone.0, zone.1);
        settle(&mut runtime);
        assert_eq!(roots(&runtime), [&root, Path::new("/usr/bin")]);
        assert_eq!(runtime.state.session().map(Session::id), Some(moved));
    }

    #[test]
    fn a_project_dropped_on_another_window_moves_there() {
        let (mut main, mut second) = two_windows();
        let root = main.state.workspace.projects[1].root.clone();
        drag_between(&mut main, "project-1", &mut second, (600.0, 300.0));
        assert_eq!(main.state.workspace.projects.len(), 1);
        assert_eq!(second.state.workspace.projects.len(), 2);
        assert_eq!(second.state.active_root(), Some(root));
    }

    #[test]
    fn a_windows_last_tab_dropped_on_another_closes_it() {
        let (mut main, mut second) = two_windows();
        let (moved, there) = (sessions(&second)[0], sessions(&main)[0]);
        drag_between(&mut second, "tab-0", &mut main, (930.0, 320.0));
        assert_eq!(main.state.shown_split().unwrap().panes(), [there, moved]);
        assert!(second.state.workspace.projects.is_empty());
        second.frame(5.0 / 60.0);
        assert_eq!(second.shell_request, Some(rune::Shell::Close));
    }

    #[test]
    fn escape_over_another_window_leaves_the_tab_where_it_was() {
        let (mut main, mut second) = two_windows();
        let before = sessions(&main);
        carry_into(&mut main, "tab-1", &mut second, (930.0, 320.0));
        press(&mut second, Key::Escape, Mods::default());
        second.pointer_up(930.0, 320.0);
        second.frame(3.0 / 60.0);
        main.frame(3.0 / 60.0);
        assert_eq!(sessions(&main), before);
        assert_eq!(sessions(&second).len(), 1);
        assert!(main.state.dragging.is_none());
        assert!(second.find("drop-highlight").is_none());
    }

    #[test]
    fn a_tab_let_go_just_past_the_windows_edge_stays() {
        let mut runtime = workspace_runtime();
        runtime.set_window_pixels(Some((100, 100)));
        runtime.state.placement = Some(WindowPlacement {
            content_position: (100, 100),
            content_size: (1920, 1280),
            scale: 2.0,
            ..WindowPlacement::default()
        });
        drag_item(&mut runtime, "tab-1", (500.0, -10.0));
        assert_eq!(sessions(&runtime).len(), 3);
        drag_item(&mut runtime, "tab-1", (500.0, -30.0));
        assert_eq!(sessions(&runtime).len(), 2);
    }

    fn split_runtime() -> Runtime<State> {
        let mut state = State::default();
        show_split_scene(&mut state);
        let mut runtime = runtime_with(state);
        settle(&mut runtime);
        runtime
    }

    /// Points near the top of the pane, beside its grip.
    fn show_grip(runtime: &mut Runtime<State>, session: u64) {
        let (rect, _) = runtime.presented(&format!("pane-{session}")).unwrap();
        runtime.pointer_move(rect[0] + 10.0, rect[1] + rect[3] * 0.09);
        runtime.frame(1.0 / 60.0);
    }

    fn drag_grip(runtime: &mut Runtime<State>, session: u64, to: (f32, f32)) {
        show_grip(runtime, session);
        drag_item(runtime, &format!("grip-{session}"), to);
    }

    #[test]
    fn a_panes_grip_shows_only_while_the_pointer_is_near_its_top() {
        let mut runtime = split_runtime();
        let [first, second, _] = sessions(&runtime)[..] else {
            panic!("three tabs");
        };
        let grips = |runtime: &Runtime<State>| {
            [first, second].map(|session| runtime.find(&format!("grip-{session}")).is_some())
        };
        assert_eq!(grips(&runtime), [false, false]);
        show_grip(&mut runtime, first);
        assert_eq!(grips(&runtime), [true, false]);
        show_grip(&mut runtime, second);
        assert_eq!(grips(&runtime), [false, true]);
        let (rect, _) = runtime.presented(&format!("pane-{second}")).unwrap();
        runtime.pointer_move(rect[0] + 10.0, rect[1] + rect[3] * 0.12);
        runtime.frame(1.0 / 60.0);
        assert_eq!(grips(&runtime), [false, false]);
    }

    #[test]
    fn pressing_beside_a_panes_grip_still_reaches_its_terminal() {
        let mut runtime = split_runtime();
        let active = |runtime: &Runtime<State>| runtime.state.session().map(Session::id);
        let other = sessions(&runtime)
            .into_iter()
            .find(|session| active(&runtime) != Some(*session))
            .unwrap();
        show_grip(&mut runtime, other);
        let (rect, _) = runtime.presented(&format!("pane-{other}")).unwrap();
        let (x, y) = (rect[0] + 10.0, rect[1] + rect[3] * 0.09);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(2.0 / 60.0);
        assert_eq!(active(&runtime), Some(other));
    }

    #[test]
    fn dragging_a_panes_grip_to_the_strip_takes_it_out_of_the_split() {
        let mut runtime = split_runtime();
        let [first, second, third] = sessions(&runtime)[..] else {
            panic!("three tabs");
        };
        drag_grip(&mut runtime, second, STRIP);
        assert_eq!(runtime.state.grip_shown, None);
        assert!(runtime.state.shown_split().is_none(), "shown alone");
        assert_eq!(shown(&runtime), [second]);
        assert_eq!(sessions(&runtime), [first, second, third]);
        let split = &runtime.state.workspace.projects[0].splits[0];
        assert_eq!(split.panes(), [first, third]);
    }

    #[test]
    fn dragging_a_panes_grip_onto_another_pane_moves_it_there() {
        let mut runtime = split_runtime();
        let [first, second, third] = sessions(&runtime)[..] else {
            panic!("three tabs");
        };
        let (x, _) = pane(&runtime, first);
        drag_grip(&mut runtime, third, (x, 50.0));
        let split = runtime.state.shown_split().unwrap();
        assert_eq!(split.panes(), [third, first, second]);
    }

    #[test]
    fn a_grip_dropped_on_its_own_pane_changes_nothing_and_a_click_gives_the_pane_the_keys() {
        let mut runtime = split_runtime();
        let first = sessions(&runtime)[0];
        let before = runtime.state.shown_split().cloned();
        let onto = pane(&runtime, first);
        drag_grip(&mut runtime, first, onto);
        assert_eq!(runtime.state.shown_split(), before.as_ref());
        show_grip(&mut runtime, first);
        click(&mut runtime, &format!("grip-{first}"));
        assert_eq!(runtime.state.session().map(Session::id), Some(first));
    }

    #[test]
    fn a_torn_off_tab_comes_back_to_its_project() {
        let mut main = workspace_state();
        let project = &main.workspace.projects[0];
        let (tabs, moved) = (project.tabs.len(), project.tabs[0].session.id());
        move_tab_to_new_window(&mut main, moved, None);
        main.workspace.select_project(1);
        let mut second = second_window(&main.fleet, 1);
        assert_eq!(second.state.session().map(Session::id), Some(moved));
        move_to_main_window(&mut second.state, 0);
        assert!(adopt_projects(&mut main));
        assert_eq!(main.workspace.projects.len(), 2);
        assert_eq!(main.workspace.projects[0].tabs.len(), tabs);
        assert_eq!(main.session().map(Session::id), Some(moved));
    }

    #[test]
    fn a_tab_merged_into_a_project_yet_to_launch_keeps_its_process() {
        let mut state = State {
            started: true,
            ..State::default()
        };
        let root = tempfile::tempdir().unwrap();
        let saved = SavedWorkspace {
            projects: vec![saved_project(root.path().to_str().unwrap())],
            ..SavedWorkspace::default()
        };
        state.workspace = Workspace::restore(saved);
        let running = state.spawn_tab("running", Some("sleep 100"), root.path());
        let session = running.session.id();
        (state.workspace).adopt_project(Project::new(root.path().to_owned(), vec![running]));
        launch_active(&mut state);
        let tabs = &state.workspace.projects[0].tabs;
        assert_eq!(tabs.len(), 2);
        assert!(tabs.iter().all(|tab| !tab.awaits_launch()));
        assert_eq!(tabs[1].session.id(), session);
    }

    #[test]
    fn dragging_a_project_within_the_sidebar_keeps_it() {
        let mut runtime = workspace_runtime();
        drag_item(&mut runtime, "project-1", (SIDEBAR_WIDTH - 20.0, 300.0));
        assert_eq!(runtime.state.workspace.projects.len(), 2);
        assert!(runtime.state.fleet.take(1).is_empty());
    }
}
