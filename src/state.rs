//! Per-window state, confirmation prompts, layout persistence, and domain mutators.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Context;
use benches_core::LogErr;
use benches_core::clipboard::ClipboardRequest;
use benches_core::config::{self, OptionAsAlt, Side};
use benches_core::grid::{Grid, Metrics, Surface};
use benches_core::link::{Opener, opener};
use benches_core::process::{quote, run_until_exit};
use benches_core::protocol::Scroll;
use benches_core::session::{Retarget, Session};
use benches_core::terminal_input::open_link;
use benches_platform::Link;
use rune::{
    ClipboardContent, ColorScheme, FileDialogOptions, KeyPlatform, Live, Tx, Waker, WindowPlacement,
};

use crate::drag::{Arriving, Dragging, Place};
use crate::find::Find;
use crate::keymap::ShortcutHint;
use crate::palette::Palette;
use crate::panel::{DOCK_WIDTH, clamp_dock};
use crate::render::TerminalSource;
use crate::reorder::List;
use crate::secure_input::SecureInput;
use crate::split::{DIVIDER, Layout};
use crate::view::{
    DRAWER_MARK, OVERLAY_MARK, PANE_MARK, SIDEBAR_WIDTH, TERMINAL_MARK, clamp_sidebar,
};
use crate::windows::{Fleet, MAIN_WINDOW, ReloadToast, WindowId};
use crate::workspace::{Project, SavedWorkspace, Slot, Status, Tab, Workspace};

/// A new window's size in points, unless `--window-size` sets the main window's.
pub(crate) const WINDOW_SIZE: (f32, f32) = (960.0, 640.0);
pub(crate) const MIN_FONT_SIZE: f64 = 6.0;
pub(crate) const MAX_FONT_SIZE: f64 = 72.0;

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
    pub(crate) fn waker(&self, wake: Waker) -> Waker {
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
    pub(crate) left: bool,
    pub(crate) right: bool,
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
    pub(crate) fn option_types(&self) -> bool {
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

    /// Secure input is on for the user's choice or a password prompt, only while this window has focus.
    pub(crate) fn secure_input_wanted(&self) -> bool {
        let password_prompt = self.config.auto_secure_input
            && self
                .session()
                .is_some_and(|session| session.grid().password_input);
        self.workspace.window_focused && (self.secure_input.manual || password_prompt)
    }

    pub(crate) fn sync_secure_input(&mut self) -> bool {
        let wanted = self.secure_input_wanted();
        self.secure_input.set(wanted)
    }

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

/// Opens a tab in the active project, running in `cwd`, else the project's folder.
pub(crate) fn open_tab(state: &mut State, title: &str, command: Option<&str>, cwd: Option<&Path>) {
    if let Some(root) = state.active_root() {
        let tab = state.spawn_tab(title, command, cwd.unwrap_or(&root));
        state.workspace.add_tab(tab);
    }
}

/// Previews a file clicked in `session` in Quick Look, where the platform has it, else opens it.
pub(crate) fn open_clicked(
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
pub(crate) fn open_file(state: &mut State, session: u64, path: PathBuf, line: Option<u32>) {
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
pub(crate) fn close_editor(state: &mut State, index: usize, opened_from: u64) {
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
pub(crate) fn restart_tray(state: &mut State, index: usize) {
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
pub(crate) fn respawn(state: &mut State, project: usize, slot: Slot) {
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
pub(crate) fn launch_active(state: &mut State) {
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

pub(crate) fn load_layout(state: &mut State) {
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
pub(crate) fn request_close(state: &mut State) {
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
pub(crate) fn asks_to_read(confirms: &[Confirm], session: u64) -> bool {
    confirms.iter().any(
        |confirm| matches!(confirm, Confirm::ClipboardRead { session: asking, .. } if *asking == session),
    )
}

/// Hands the program its clipboard once the UI has read it.
pub(crate) fn read_clipboard_for(tx: &mut Tx, session: u64, read: ClipboardRequest) {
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
pub(crate) fn toggle_git(state: &mut State) {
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

pub(crate) fn toggle_last_drawer(state: &mut State) {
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

pub(crate) fn pick_folder(tx: &mut Tx, directory: Option<PathBuf>, replace_active: bool) {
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

pub(crate) fn scroll(state: &State, scroll: Scroll) {
    if let Some(session) = state.session() {
        session.scroll(scroll);
    }
}
