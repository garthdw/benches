//! Domain mutators that act on a window's `State` across modules.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use benches_core::LogErr;
use benches_core::clipboard::{ClipboardAnswer, ClipboardReadError, ClipboardRequest};
use benches_core::config;
use benches_core::history;
use benches_core::link::{Opener, opener};
use benches_core::process::{quote, run_until_exit};
use benches_core::protocol::Scroll;
use benches_core::session::Session;
use benches_core::terminal_input::open_link;
use benches_model::dock::{DOCK_WIDTH, clamp_dock};
use benches_model::state::{Confirm, SIDEBAR_WIDTH, State, clamp_sidebar};
use benches_model::work::spawn_waking;
use benches_model::workspace::{Project, SavedWorkspace, Slot, Status, Tab, Workspace};
use benches_platform::Link;
use rune::{ClipboardOffer, ClipboardReadOptions, FileDialogOptions, TextEdit, Tx};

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

/// Has the shell in `tab` `cd` to `root` if it waits at its prompt. It stays put when the path holds
/// a control character, which acts as a key press whatever the quotes around it: Ctrl+C would end
/// the line, and the rest of the name would run as a command.
fn move_waiting_shell(state: &State, tab: &Tab, root: &Path) {
    if tab.status == Status::Running
        && !tab.runs_program()
        && let Some(root) = root.to_str()
        && !root.contains(char::is_control)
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
    let tab = state.spawn_tab(&history::flattened(command), Some(command), &cwd);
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
    let Some(layout) = state.fleet.windows.deposit(state.window, layout) else {
        return Ok(());
    };
    let json = serde_json::to_string_pretty(&layout)?;
    config::replace_private_file(&paths.state(), &json)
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

/// Only Linux has a selection apart from the clipboard; elsewhere the clipboard stands in for it.
const HAS_PRIMARY: bool = cfg!(target_os = "linux");

/// Sets the clipboard, or the selection if `primary`, to a program's text.
pub(crate) fn write_clipboard_for(tx: &mut Tx, text: String, primary: bool) {
    if primary && HAS_PRIMARY {
        tx.offer_primary_selection_formats(ClipboardOffer::new().text(text));
    } else {
        tx.copy(text);
    }
}

/// The most a program may read at once, as its whole answer waits in memory for the PTY.
pub(crate) const CLIPBOARD_READ_LIMIT: usize = 32 * 1024 * 1024;
/// How long the app that owns the clipboard may go without sending anything.
const CLIPBOARD_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Hands the program its clipboard once the UI has read it.
pub(crate) fn read_clipboard_for(tx: &mut Tx, session: u64, read: ClipboardRequest) {
    let wanted = read.wanted();
    let mut reading = ClipboardReading {
        session,
        primary: read.primary() && HAS_PRIMARY,
        read,
        mimes: wanted.mimes.into_iter(),
        answer: ClipboardAnswer::default(),
        left: CLIPBOARD_READ_LIMIT,
    };
    if wanted.list && reading.primary {
        // Rune doesn't list the selection's types, and text is what selections hold.
        tx.read_primary_selection(move |state: &mut State, text, tx| {
            reading.answer.available = text.map(|_| "text/plain".to_owned()).into_iter().collect();
            reading.read_next(state, tx);
        });
    } else if wanted.list {
        tx.clipboard_formats(move |state: &mut State, available, tx| {
            reading.answer.available = available;
            reading.read_next(state, tx);
        });
    } else if let Some(mime) = reading.mimes.next() {
        reading.read_type(mime, tx);
    }
}

/// A program's clipboard read in progress, which takes one type at a time.
struct ClipboardReading {
    session: u64,
    read: ClipboardRequest,
    primary: bool,
    mimes: std::vec::IntoIter<String>,
    answer: ClipboardAnswer,
    left: usize,
}

impl ClipboardReading {
    fn read_next(mut self, state: &State, tx: &mut Tx) {
        match self.mimes.next() {
            Some(mime) => self.read_type(mime, tx),
            None => answer_clipboard_read(state, self.session, self.read, Ok(self.answer)),
        }
    }

    fn read_type(mut self, mime: String, tx: &mut Tx) {
        let options = ClipboardReadOptions::new()
            .max_bytes(self.left)
            .idle_timeout(CLIPBOARD_READ_TIMEOUT);
        let (primary, wanted) = (self.primary, mime.clone());
        let then = move |state: &mut State, contents, tx: &mut Tx| {
            match contents {
                Ok(contents) => {
                    self.left = self.left.saturating_sub(Vec::len(&contents));
                    self.answer.contents.push((mime, contents));
                }
                Err(rune::ClipboardReadError::Unavailable) => {}
                Err(error) => {
                    eprintln!("benches: read {mime:?} from the clipboard for a program: {error}");
                    let failed = Err(ClipboardReadError::IoError);
                    return answer_clipboard_read(state, self.session, self.read, failed);
                }
            }
            self.read_next(state, tx);
        };
        if primary {
            tx.read_primary_selection_format_with(wanted, options, then);
        } else {
            tx.read_clipboard_format_with(wanted, options, then);
        }
    }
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
            answer_clipboard_read(state, session, read, Err(ClipboardReadError::Denied));
        }
    }
    any
}

fn answer_clipboard_read(
    state: &State,
    session: u64,
    read: ClipboardRequest,
    answer: Result<ClipboardAnswer, ClipboardReadError>,
) {
    if let Some(session) = state.workspace.session_by_id(session) {
        session.clipboard_reply(read, answer);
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
                answer_clipboard_read(state, session, read, Err(ClipboardReadError::Denied));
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
        Confirm::ClipboardWrite { text, primary, .. } => write_clipboard_for(tx, text, primary),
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

pub(crate) fn open_palette(state: &mut State, tx: &mut Tx) {
    state.palette.prefix.clear();
    open_palette_with(state, "", tx);
}

pub(crate) fn open_palette_with(state: &mut State, text: &str, tx: &mut Tx) {
    state.palette.edit = TextEdit::new(text);
    state.palette.open = true;
    state.palette.selected = 0;
    state.palette.page = None;
    state.palette.error = None;
    state.palette.files.forget();
    tx.focus("palette-input", false);
    if state.paths.is_some() {
        let shell = state.config.shell.clone();
        let known = state.palette.history_stamp.clone();
        state.palette.history_pending = Some(spawn_waking(state.waker.clone(), move || {
            history::load(&shell, &known)
                .log_err("shell history")
                .flatten()
        }));
    }
}

pub(crate) fn open_find(state: &mut State, tx: &mut Tx) {
    let Some(session) = state.session().map(Session::id) else {
        return;
    };
    if !state.find.open {
        prefill_from_other_apps(state, tx);
    }
    state.find.session = session;
    state.find.open = true;
    tx.focus("find-input", false);
}

/// Mac apps share the text last searched for. It arrives a frame or more later, so it gives way to
/// typing, and is selected for typing to replace.
fn prefill_from_other_apps(state: &State, tx: &mut Tx) {
    let before = state.find.edit.text.clone();
    tx.read_find(move |state: &mut State, shared, _| {
        let Some(shared) = shared.filter(|shared| !shared.contains(['\n', '\r'])) else {
            return;
        };
        let edit = &mut state.find.edit;
        if state.find.open && edit.text == before {
            edit.anchor = 0;
            edit.focus = shared.len();
            edit.text = shared;
        }
    });
}
