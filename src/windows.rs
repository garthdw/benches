use std::path::Path;

use rune::{CloseResponse, ColorScheme, QuitReason, QuitResponse, Tx, WakeKey, WindowSpec};

use crate::actions::{dismiss_confirms, push_confirm, save_layout};
use crate::app::window_app;
use crate::drag::Arriving;
use crate::fleet::{Destination, MAIN_WINDOW, WindowId};
use crate::keymap::check_keys;
use crate::plugins::load_plugins;
use crate::render::TerminalCompositor;
use crate::settings::{Page, settings_app};
use crate::state::{Confirm, State, WINDOW_SIZE, default_config};
use crate::ui::dark_chrome;
use crate::workspace::{Project, Slot};
use benches_core::LogErr;
use benches_core::config::{Config, Paths};

const TEAR_OFF_DISTANCE: f32 = 48.0;
const TAB_TEAR_OFF_DISTANCE: f32 = 16.0;
/// Longer than `terminate`'s grace before it kills, so stubborn processes are killed too.
const QUIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Asks before quitting if a program runs in this window, bringing it forward to show the question.
fn confirm_quit(state: &mut State) -> bool {
    let running = state.workspace.running_names();
    let asks = !running.is_empty();
    if asks {
        push_confirm(&mut state.confirms, Confirm::Quit { running });
        if let Some(session) = state.session() {
            state.fleet.windows.reveal(session.id());
        }
    }
    asks
}

/// Whether a quit waits for an answer here, or for the later windows to be asked in turn.
pub(crate) fn quit_waits(state: &mut State) -> bool {
    confirm_quit(state) || state.fleet.windows.ask_next_to_quit(state.window)
}

/// Only closing the main window ends programs, every window's, as it quits.
pub(crate) fn on_close_request(state: &mut State, _: &mut Tx) -> CloseResponse {
    if !state.is_torn_off() && quit_waits(state) {
        CloseResponse::Defer
    } else {
        CloseResponse::Close
    }
}

/// Rune asks each window in turn. A logout or shutdown isn't held up, as deferring cancels it.
pub(crate) fn on_quit_request(state: &mut State, reason: QuitReason, _: &mut Tx) -> QuitResponse {
    if !reason.is_session_end() && confirm_quit(state) {
        QuitResponse::Defer
    } else {
        QuitResponse::Quit
    }
}

/// Closing the main window quits, as it did when it was the only one. Closing another gives its
/// projects, still running, back to the main window.
pub(crate) fn on_close(state: &mut State, tx: &mut Tx) {
    if rune::quitting() {
        return;
    }
    if state.is_torn_off() {
        merge_into_main(state);
    } else {
        tx.quit();
    }
}

fn merge_into_main(state: &mut State) {
    while let Some(project) = release_project(state, 0) {
        hand_to(state, MAIN_WINDOW, project);
    }
    state.fleet.unregister(state.window);
}

/// Saves the layout, then ends every process so none outlives the app.
pub(crate) fn on_quit(state: &mut State, _: &mut Tx) {
    save_layout(state).log_err("save layout");
    state.workspace.shutdown(QUIT_TIMEOUT);
}

/// Hands project `index` to a new window, with its processes still running. A window's last
/// project stays, as it would leave that window empty.
pub(crate) fn move_to_new_window(state: &mut State, index: usize, position: Option<(i32, i32)>) {
    if state.workspace.projects.len() < 2 {
        return;
    }
    if let Some(project) = release_project(state, index) {
        open_in_new_window(state, project, position);
    }
}

/// Hands the tab running `session` to a new window, unless that would leave this one empty.
pub(crate) fn move_tab_to_new_window(
    state: &mut State,
    session: u64,
    position: Option<(i32, i32)>,
) {
    if !state.workspace.can_move_tab() {
        return;
    }
    if let Some(project) = release_tab(state, session) {
        open_in_new_window(state, project, position);
    }
}

fn open_in_new_window(state: &State, project: Project, position: Option<(i32, i32)>) {
    let window = state.fleet.windows.reserve_window();
    state.fleet.windows.send(window, project);
    let (config, paths) = (state.config.clone(), state.paths.clone());
    let app = window_app(
        &state.fleet,
        window,
        WINDOW_SIZE,
        &state.config,
        TerminalCompositor::default(),
        move |state| {
            state.config = config;
            state.paths = paths;
            state.started = true;
        },
    );
    let mut spec = WindowSpec::from_app(format!("benches-{window}"), app);
    spec.options.position = position;
    rune::open_window(spec);
}

/// Opens the settings window, or brings it forward if it's open.
pub(crate) fn open_settings(state: &State) {
    let open = state.fleet.config.settings();
    if let Some(handle) = open.filter(|handle| !handle.is_closed()) {
        handle.open();
        return;
    }
    let window = state.fleet.windows.reserve_window();
    let app = settings_app(state.paths.clone(), state.fleet.clone(), window);
    let handle = rune::open_window(WindowSpec::from_app("settings", app));
    state.fleet.config.set_settings(handle);
}

pub(crate) fn open_about(state: &State) {
    state.fleet.config.ask_for_settings_page(Page::About);
    open_settings(state);
}

/// Hands project `index`, still running, back to the main window. Unlike a move to a new
/// window this takes a window's last project too, as the emptied window then closes.
pub(crate) fn move_to_main_window(state: &mut State, index: usize) {
    if let Some(project) = release_project(state, index) {
        hand_to(state, MAIN_WINDOW, project);
    }
}

/// Hands the project in folder `root` to the window it was dropped in.
pub(crate) fn send_project(state: &mut State, root: &Path, destination: Destination) {
    let index = state.workspace.project_index(root);
    if let Some(project) = index.and_then(|index| release_project(state, index)) {
        hand_to(state, destination.window, project);
    }
}

/// Hands the tab running `session` to the window it was dropped in.
pub(crate) fn send_tab(state: &mut State, session: u64, destination: Destination) {
    let Some(mut project) = release_tab(state, session) else {
        return;
    };
    if let Some(root) = destination.root {
        project.move_to(root);
    }
    hand_to(state, destination.window, project);
}

/// Sends `project`, still running, to `window` and brings that window forward on it.
fn hand_to(state: &State, window: WindowId, project: Project) {
    let session = project.active_tab().map(|tab| tab.session.id());
    state.fleet.windows.send(window, project);
    if let Some(session) = session {
        state.fleet.windows.reveal(session);
    }
}

/// Takes the tab running `session` out of this window, as `Workspace::detach_tab` does.
fn release_tab(state: &mut State, session: u64) -> Option<Project> {
    let (index, Slot::Tab(_)) = state.workspace.locate(session)? else {
        return None;
    };
    if state.workspace.projects.get(index)?.tabs.len() == 1 {
        return release_project(state, index);
    }
    release_confirms(state, &[session]);
    state.workspace.detach_tab(session)
}

/// Takes project `index` out of this window.
fn release_project(state: &mut State, index: usize) -> Option<Project> {
    let project = state.workspace.projects.get(index)?;
    let sessions: Vec<u64> = project.tabs().map(|tab| tab.session.id()).collect();
    release_confirms(state, &sessions);
    state.workspace.take_project(index)
}

/// Drops the pending confirms of `sessions` before they leave this window, refusing their
/// clipboard reads while they are still here to answer, so no program waits on one.
fn release_confirms(state: &mut State, sessions: &[u64]) {
    dismiss_confirms(state, |_, confirm| {
        !(confirm.session()).is_some_and(|session| sessions.contains(&session))
    });
}

/// Whether a project dragged from the sidebar was let go far enough outside it, or off the
/// window's top or left edge, to leave for a window of its own.
pub(crate) fn torn_off([x, y]: [f32; 2], sidebar_width: f32) -> bool {
    x < 0.0 || y < 0.0 || x > sidebar_width + TEAR_OFF_DISTANCE
}

/// Whether a tab let go at desktop point `screen` is still near the window. The strip runs along
/// the window's top, so a drag along it may stray past the edge.
pub(crate) fn tab_strays(state: &State, screen: Option<(i32, i32)>) -> bool {
    let (Some((x, y)), Some(placement)) = (screen, state.placement) else {
        return false;
    };
    let slack = (f64::from(TAB_TEAR_OFF_DISTANCE) * placement.scale).round() as i32;
    let near = |at: i32, start: i32, length: u32| {
        (start - slack..=start + length as i32 + slack).contains(&at)
    };
    let ((left, top), (width, height)) = (placement.content_position, placement.content_size);
    near(x, left, width) && near(y, top, height)
}

/// The config at launch, read before any window opens, as it decides whether they are
/// transparent. A config.toml that fails falls back to the defaults, with the reason.
pub(crate) fn load_config(paths: Option<&Paths>) -> (Config, Option<anyhow::Error>) {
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

/// Starts a window on the config `load_config` read, saying why config.toml was skipped.
pub(crate) fn start_config(state: &mut State, (config, error): (Config, Option<anyhow::Error>)) {
    state.config = config;
    report_config_error(state, error);
    load_plugins(state);
}

/// How long the toast saying a reload applied stays up.
pub(crate) const RELOADED_TOAST_SECONDS: f64 = 2.0;
// Unique in the window: the palette's lookups take 1 to 3.
const RELOADED_TOAST: WakeKey = WakeKey::new(4);

/// The toast saying a reload applied, which waits for the plugins the reload rescans.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum ReloadToast {
    #[default]
    Hidden,
    LoadingPlugins,
    Shown {
        until: f64,
    },
}

/// Rereads the config for every window. A config.toml that fails to parse changes nothing, and
/// this window says why; one that applies, this window says so with a toast.
pub(crate) fn reload_config(state: &mut State, tx: &mut Tx) {
    let Some(paths) = &state.paths else { return };
    let reloaded = Config::reload(paths, default_config())
        .and_then(|config| check_keys(&config).map(|()| config));
    match reloaded {
        Ok(config) => {
            report_config_error(state, None);
            state.fleet.config.share_config(state.window, &config);
            apply_config(state, config, tx);
            load_plugins(state);
            state.reload_toast = ReloadToast::LoadingPlugins;
        }
        Err(error) => report_config_error(state, Some(error)),
    }
}

/// Shows the reload toast once the plugins have loaded, and hides it once its time is up.
pub(crate) fn poll_reload_toast(state: &mut State, now: f64, tx: &mut Tx) -> bool {
    state.reload_toast = match state.reload_toast {
        ReloadToast::LoadingPlugins if !state.fleet.plugins.plugins_loading() => {
            let until = now + RELOADED_TOAST_SECONDS;
            tx.wake_at_key(RELOADED_TOAST, until);
            ReloadToast::Shown { until }
        }
        ReloadToast::Shown { until } if now >= until => ReloadToast::Hidden,
        _ => return false,
    };
    true
}

/// Logs why config.toml was skipped and shows it in the banner, or clears the banner.
fn report_config_error(state: &mut State, error: Option<anyhow::Error>) {
    if let Some(error) = &error {
        eprintln!("benches: config: {error:#}");
    }
    state.config_error = error.map(|error| format!("{error:#}"));
}

pub(crate) fn adopt_config(state: &mut State, tx: &mut Tx) -> bool {
    let config = state.fleet.config.take_config(state.window);
    let adopted = config.is_some();
    if let Some(config) = config {
        apply_config(state, config, tx);
    }
    adopted
}

/// Running sessions take the theme and the like; the shell, tabs and folder apply to new tabs.
fn apply_config(state: &mut State, config: Config, tx: &mut Tx) {
    for tab in state.workspace.tabs_mut() {
        tab.session.configure(&config, state.dark);
    }
    tx.set_window_transparent(config.background_opacity < 1.0);
    state.fleet.config.configured(state.window, &config);
    state.config = config;
}

/// Shows the theme for the system's appearance, and keeps the window's native appearance, as
/// its menus and titlebar buttons have, with the theme's.
pub(crate) fn poll_appearance(state: &mut State, tx: &mut Tx) -> bool {
    let dark = state.system_dark.get();
    let flipped = dark != state.dark && state.config.themes.light != state.config.themes.dark;
    state.dark = dark;
    if flipped {
        for tab in state.workspace.tabs_mut() {
            tab.session.configure(&state.config, dark);
        }
    }
    let background = state.theme().background;
    match_color_scheme(&mut state.color_scheme, background, tx);
    flipped
}

/// Gives the window the native appearance that suits `background`, unless it's `shown` already.
pub(crate) fn match_color_scheme(
    shown: &mut Option<ColorScheme>,
    background: benches_core::grid::Rgb,
    tx: &mut Tx,
) {
    let scheme = if dark_chrome(background) {
        ColorScheme::Dark
    } else {
        ColorScheme::Light
    };
    if shown.replace(scheme) != Some(scheme) {
        tx.set_color_scheme(scheme);
    }
}

/// Takes the projects other windows handed over, pointing their sessions at this window.
pub(crate) fn adopt_projects(state: &mut State) -> bool {
    let projects = state.fleet.windows.take(state.window);
    let adopted = !projects.is_empty();
    for project in projects {
        project.retarget(&state.window_waker());
        let arrived =
            (state.arriving).take_if(|arriving| project.position(arriving.session).is_some());
        state.workspace.adopt_project(project);
        if let Some(Arriving {
            session,
            pane,
            edge,
        }) = arrived
        {
            state.workspace.split_tab(session, pane, edge);
        }
    }
    adopted
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::open_tab;
    use crate::fleet::Fleet;
    use crate::keymap::Command;
    use crate::render::TerminalSource;
    use crate::scenes::fixture_tab;
    use crate::test_support::*;
    use crate::view::{SIDEBAR_WIDTH, TERMINAL_MARK};
    use benches_core::clipboard::{ClipboardLocation, ClipboardRequest, Terminator};
    use benches_core::plugins;
    use benches_core::protocol::Visibility;
    use benches_core::session::Session;
    use rune::{Key, Mods, Runtime};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::atomic::Ordering;

    fn sh_config() -> Config {
        Config {
            shell: "/bin/sh".into(),
            ..Config::default()
        }
    }

    #[test]
    fn loaded_plugins_wake_the_windows_without_waiting_for_a_poll() {
        let dir = benches_core::test_support::stub_plugin("name = \"stub\"\nexec = \"run\"\n", "");
        let fleet = Fleet::default();
        let (waker, wakes) = counting_waker();
        fleet.windows.register(MAIN_WINDOW, waker);
        let before = fleet.plugins.plugin_generation();
        fleet
            .plugins
            .load_plugins(&[dir.path().to_owned()], &sh_config());
        wait_until(
            std::time::Duration::from_secs(15),
            || "a wake once plugins load".to_owned(),
            || (wakes.load(Ordering::Relaxed) > 0).then_some(()),
        );
        assert!(fleet.plugins.poll_plugins() > before);
        assert_eq!(fleet.plugins.plugins().len(), 1);
    }

    #[test]
    fn a_newer_plugin_load_replaces_one_still_probing() {
        let dir = benches_core::test_support::stub_plugin("name = \"stub\"\nexec = \"run\"\n", "");
        let fleet = Fleet::default();
        fleet
            .plugins
            .load_plugins(&[dir.path().to_owned()], &sh_config());
        let disabled = Config {
            disabled_plugins: vec!["stub".to_owned()],
            ..sh_config()
        };
        fleet
            .plugins
            .load_plugins(&[dir.path().to_owned()], &disabled);
        wait_until(
            std::time::Duration::from_secs(15),
            || "the newer load".to_owned(),
            || {
                fleet.plugins.poll_plugins();
                (!fleet.plugins.is_pending()).then_some(())
            },
        );
        assert!(fleet.plugins.plugins().is_empty());
    }

    #[test]
    fn reloading_plugins_ends_the_old_persistent_ones() {
        let dir = benches_core::test_support::stub_plugin(
            "name = \"stub\"\nexec = \"run\"\nmode = \"persistent\"\n",
            "echo $$ > pid\nwhile read -r line; do :; done",
        );
        let fleet = Fleet::default();
        let load = || {
            fleet
                .plugins
                .load_plugins(&[dir.path().to_owned()], &sh_config());
            wait_until(
                std::time::Duration::from_secs(15),
                || "plugins to load".to_owned(),
                || {
                    fleet.plugins.poll_plugins();
                    (!fleet.plugins.is_pending()).then_some(())
                },
            );
        };
        load();
        let request = benches_plugin::Request::new(plugins::next_request_id(), "start");
        let started = plugins::invoke(
            Path::new("/bin/sh"),
            &fleet.plugins.plugins()[0],
            &request,
            std::time::Duration::from_millis(100),
            &benches_core::process::Cancel::default(),
        );
        assert!(started.is_err(), "the stub never answers");
        let pid = wait_for_pid(&dir.path().join("stub/pid"));
        load();
        wait_for_pid_exit(pid, std::time::Duration::from_secs(15), "old plugin");
    }

    #[test]
    fn a_window_keeps_its_last_project() {
        let mut state = State::default();
        state
            .workspace
            .add_project(Project::new("/tmp".into(), vec![]));
        move_to_new_window(&mut state, 0, None);
        assert_eq!(state.workspace.projects.len(), 1);
        assert!(state.fleet.windows.take(1).is_empty());
    }

    #[test]
    fn each_window_shows_only_its_own_active_session() {
        let mut runtime = workspace_runtime();
        move_to_new_window(&mut runtime.state, 1, None);
        let mut second = second_window(&runtime.state.fleet, 1);
        second.frame(3.0 / 60.0);
        let shown = |runtime: &Runtime<State>| {
            runtime
                .state
                .workspace
                .active_session()
                .map(|session| session.visibility())
        };
        assert_eq!(shown(&runtime), Some(Visibility::Shown));
        assert_eq!(shown(&second), Some(Visibility::Shown));
    }

    #[test]
    fn a_reloaded_config_reaches_every_window() {
        let mut runtime = workspace_runtime();
        move_to_new_window(&mut runtime.state, 1, None);
        let mut second = second_window(&runtime.state.fleet, 1);
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        std::fs::create_dir_all(&paths.dir).unwrap();
        std::fs::write(paths.dir.join("config.toml"), "jump-command = \"j\"\n").unwrap();
        runtime.state.paths = Some(paths);
        press_command(&mut runtime, Command::ReloadConfig);
        second.frame(2.0 / 60.0);
        let jump = |state: &State| state.config.jump_command.clone();
        assert_eq!(jump(&runtime.state).as_deref(), Some("j"));
        assert_eq!(jump(&second.state).as_deref(), Some("j"));
    }

    #[test]
    fn a_reloaded_opacity_applies_without_a_restart() {
        let mut runtime = workspace_runtime();
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        std::fs::create_dir_all(&paths.dir).unwrap();
        runtime.state.paths = Some(paths.clone());
        for opacity in [0.8, 1.0] {
            let text = format!("background-opacity = {opacity}\n");
            std::fs::write(paths.dir.join("config.toml"), text).unwrap();
            press_command(&mut runtime, Command::ReloadConfig);
            assert_eq!(runtime.state.background_alpha(TERMINAL_MARK), opacity);
            assert!(runtime.find("banners").is_none());
        }
    }

    #[test]
    fn only_a_bell_in_an_unfocused_window_flashes_it() {
        let flashes = |focused: bool, alert: &str| {
            let mut state = State::default();
            state
                .workspace
                .add_project(Project::new("/tmp".into(), vec![]));
            let flashes = Rc::new(Cell::new(0));
            state.fleet.windows.on_flash(MAIN_WINDOW, {
                let flashes = flashes.clone();
                move || flashes.set(flashes.get() + 1)
            });
            // The title says that the alert before it has arrived.
            let command = format!(
                "sh -c \"sleep 0.3; printf '{alert}'; sleep 0.2; printf '\\033]2;rang\\a'; sleep 100\""
            );
            open_tab(&mut state, "bell", Some(&command), None);
            open_tab(&mut state, "shown", Some("sleep 100"), None);
            let mut runtime = runtime_with(state);
            runtime.state.workspace.set_window_focused(focused);
            frame_until(&mut runtime, "the title", |runtime| {
                let tab = &runtime.state.workspace.projects[0].tabs[0];
                tab.program_title.as_deref() == Some("rang")
            });
            flashes.get()
        };
        assert_eq!(flashes(false, "\\a"), 1);
        assert_eq!(flashes(true, "\\a"), 0);
        // A notification shows its own banner.
        assert_eq!(flashes(false, "\\033]9;Done\\a"), 0);
    }

    #[test]
    fn a_broken_config_at_launch_falls_back_and_shows_the_banner() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        std::fs::create_dir_all(&paths.dir).unwrap();
        std::fs::write(paths.dir.join("config.toml"), "shel = 1\n").unwrap();
        let mut state = State::default();
        start_config(&mut state, load_config(Some(&paths)));
        assert_eq!(state.config, default_config());
        assert!(
            state
                .config_error
                .as_deref()
                .is_some_and(|error| error.contains("shel"))
        );
    }

    #[test]
    fn bad_keys_at_launch_keep_the_default_shortcuts_and_the_other_settings() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        std::fs::create_dir_all(&paths.dir).unwrap();
        let text = "git-command = \"gitui\"\n[keys]\nfind = \"mod+c+c\"\n";
        std::fs::write(paths.dir.join("config.toml"), text).unwrap();
        let (config, error) = load_config(Some(&paths));
        assert!(error.is_some_and(|error| format!("{error:#}").contains("[keys] find")));
        assert_eq!(config.git_command(), Some("gitui"));
        assert_eq!(
            Command::Find.chord(&config),
            Command::Find.chord(&default_config())
        );
    }

    #[test]
    fn reloading_keys_changes_the_shortcuts_unless_they_are_bad() {
        let mut runtime = workspace_runtime();
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        std::fs::create_dir_all(&paths.dir).unwrap();
        runtime.state.paths = Some(paths.clone());
        let told = Rc::new(Cell::new(0));
        runtime.state.fleet.config.on_config(MAIN_WINDOW, {
            let told = told.clone();
            move |_| told.set(told.get() + 1)
        });
        let mut reload = |text: &str| {
            std::fs::write(paths.dir.join("config.toml"), text).unwrap();
            runtime.update(reload_config);
            let state = &runtime.state;
            let chord = Command::Find.chord(&state.config).unwrap().to_string();
            (chord, state.config_error.is_some())
        };
        let rebound = ("mod+alt+y".to_owned(), false);
        assert_eq!(reload("[keys]\nfind = \"mod+alt+y\"\n"), rebound);
        assert_eq!(reload("[keys]\nfind = \"y\"\n"), (rebound.0, true));
        assert_eq!(told.get(), 1, "the menu hears of applied configs only");
    }

    #[test]
    fn a_broken_config_shows_a_banner_until_a_reload_succeeds_or_it_is_dismissed() {
        let mut runtime = workspace_runtime();
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        std::fs::create_dir_all(&paths.dir).unwrap();
        let write = |text: &str| std::fs::write(paths.dir.join("config.toml"), text).unwrap();
        runtime.state.paths = Some(paths.clone());
        let reload = |runtime: &mut Runtime<State>| {
            press_command(runtime, Command::ReloadConfig);
        };

        write("shel = 1\n");
        reload(&mut runtime);
        assert!(runtime.find("config-error").is_some());
        assert_eq!(runtime.state.config, default_config());
        write("shell = \"/bin/zsh\"\n");
        reload(&mut runtime);
        assert!(runtime.find("config-error").is_none());

        write("shel = 1\n");
        reload(&mut runtime);
        click(&mut runtime, "config-error-dismiss");
        assert!(runtime.find("config-error").is_none());
    }

    #[test]
    fn a_reload_that_applies_shows_a_toast_once_plugins_load_that_hides_itself() {
        let mut runtime = workspace_runtime();
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        let stub = paths.plugins().join("stub");
        std::fs::create_dir_all(&stub).unwrap();
        let manifest = "name = \"stub\"\nexec = \"run\"\nrequires = [\"true\"]\n";
        std::fs::write(stub.join("plugin.toml"), manifest).unwrap();
        // The login shell probing `requires` answers once the gate opens.
        let gate = root.path().join("gate");
        let shell = root.path().join("shell");
        let script = format!(
            "#!/bin/sh\nwhile [ ! -e '{}' ]; do sleep 0.01; done\n",
            gate.display()
        );
        benches_core::test_support::write_executable(&shell, &script);
        let write = |text: &str| std::fs::write(paths.dir.join("config.toml"), text).unwrap();
        runtime.state.paths = Some(paths.clone());

        write("shel = 1\n");
        press_command(&mut runtime, Command::ReloadConfig);
        assert!(runtime.find("config-reloaded").is_none());

        write(&format!("shell = \"{}\"\n", shell.display()));
        press_command(&mut runtime, Command::ReloadConfig);
        for _ in 0..30 {
            runtime.frame(1.0 / 60.0);
        }
        assert!(
            runtime.find("config-reloaded").is_none(),
            "plugins still loading"
        );
        std::fs::write(&gate, "").unwrap();
        frame_until(&mut runtime, "the toast", |runtime| {
            runtime.find("config-reloaded").is_some()
        });
        assert_eq!(runtime.state.fleet.plugins.plugins().len(), 1);
        for _ in 0..(RELOADED_TOAST_SECONDS * 60.0) as usize + 60 {
            runtime.frame(1.0 / 60.0);
        }
        assert!(runtime.find("config-reloaded").is_none());
    }

    #[test]
    fn a_moved_session_keeps_running_and_wakes_its_new_window() {
        let (first_waker, first_wakes) = counting_waker();
        let mut state = State {
            waker: Some(first_waker),
            ..State::default()
        };
        state
            .workspace
            .add_project(Project::new("/tmp".into(), vec![]));
        open_tab(
            &mut state,
            "slow",
            Some("sh -c 'sleep 0.5; echo moved'"),
            None,
        );
        state
            .workspace
            .add_project(Project::new("/dev/site".into(), vec![]));
        state.workspace.select_project(0);
        move_to_new_window(&mut state, 0, None);

        let (second_waker, second_wakes) = counting_waker();
        let second_state = State {
            fleet: state.fleet.clone(),
            window: 1,
            waker: Some(second_waker),
            ..State::default()
        };
        second_state
            .fleet
            .windows
            .register(1, std::sync::Arc::new(|| {}));
        let mut second = runtime_with(second_state);
        assert_eq!(second.state.workspace.projects.len(), 1);
        let before = first_wakes.load(Ordering::Relaxed);

        frame_until(&mut second, "the moved tab's output", |second| {
            second
                .state
                .workspace
                .active_session()
                .is_some_and(|session| {
                    let grid = session.grid();
                    let text: String = grid.cells.iter().map(|cell| cell.character).collect();
                    text.contains("moved")
                })
        });
        assert!(second_wakes.load(Ordering::Relaxed) > 0);
        assert_eq!(first_wakes.load(Ordering::Relaxed), before);
    }

    #[test]
    fn closing_a_window_gives_its_running_projects_back_to_the_main_window() {
        let (main_waker, _) = counting_waker();
        let mut main = State {
            waker: Some(main_waker),
            ..State::default()
        };
        main.workspace
            .add_project(Project::new("/dev/site".into(), vec![]));
        let mut second = State {
            fleet: main.fleet.clone(),
            window: 1,
            started: true,
            ..State::default()
        };
        second
            .workspace
            .add_project(Project::new("/tmp".into(), vec![]));
        open_tab(
            &mut second,
            "slow",
            Some("sh -c 'sleep 0.5; echo back'"),
            None,
        );
        let session = second.workspace.active_session().map(Session::id);
        merge_into_main(&mut second);
        assert!(second.workspace.projects.is_empty());

        assert!(adopt_projects(&mut main));
        assert_eq!(main.workspace.projects.len(), 2);
        assert_eq!(main.workspace.active_session().map(Session::id), session);
        assert_eq!(
            main.workspace.active_session().map(Session::visibility),
            Some(Visibility::Shown)
        );
        assert!(!adopt_projects(&mut main));
    }

    #[test]
    fn closing_a_window_refuses_its_pending_clipboard_read() {
        let mut second = window_asking_to_read(1);
        merge_into_main(&mut second);
        assert!(second.confirms.is_empty());
        assert_read_refused(&second.fleet, MAIN_WINDOW);
    }

    fn run_program(state: &mut State) {
        state.workspace.projects[1].tabs[0].command = Some("claude".to_owned());
    }

    #[test]
    fn closing_the_main_window_asks_while_a_program_runs() {
        let mut runtime = workspace_runtime();
        let close = |runtime: &mut Runtime<State>| {
            let mut response = None;
            runtime.update(|state, tx| response = Some(on_close_request(state, tx)));
            runtime.frame(1.0);
            response.unwrap()
        };
        assert_eq!(close(&mut runtime), CloseResponse::Close);
        run_program(&mut runtime.state);
        assert_eq!(close(&mut runtime), CloseResponse::Defer);
        assert!(runtime.find("quit-confirm").is_some());
        press(&mut runtime, Key::Escape, Mods::default());
        assert!(runtime.find("quit-confirm").is_none());
        assert_eq!(runtime.shell_request, None);

        assert_eq!(close(&mut runtime), CloseResponse::Defer);
        press(&mut runtime, Key::Enter, Mods::default());
        assert_eq!(runtime.shell_request, Some(rune::Shell::Quit));
    }

    #[test]
    fn closing_a_torn_off_window_never_asks() {
        let mut state = workspace_state();
        state.window = 1;
        run_program(&mut state);
        assert_eq!(
            on_close_request(&mut state, &mut Tx::default()),
            CloseResponse::Close
        );
        assert!(state.confirms.is_empty());
    }

    #[test]
    fn closing_the_main_window_leaves_the_answer_to_the_next_window() {
        let mut main = workspace_state();
        let asked = Rc::new(RefCell::new(Vec::new()));
        for window in [2, MAIN_WINDOW, 1] {
            let asked = asked.clone();
            main.fleet
                .windows
                .on_ask_to_quit(window, move || asked.borrow_mut().push(window));
        }
        assert_eq!(
            on_close_request(&mut main, &mut Tx::default()),
            CloseResponse::Defer
        );
        assert_eq!(*asked.borrow(), [1]);
        let mut last = State {
            fleet: main.fleet.clone(),
            window: 2,
            ..State::default()
        };
        assert!(!quit_waits(&mut last));
    }

    #[test]
    fn a_quit_asks_while_a_program_runs_but_a_logout_does_not() {
        let mut state = workspace_state();
        run_program(&mut state);
        let mut quit = |reason| on_quit_request(&mut state, reason, &mut Tx::default());
        assert_eq!(quit(QuitReason::SessionEnd), QuitResponse::Quit);
        assert_eq!(quit(QuitReason::User), QuitResponse::Defer);
        let [Confirm::Quit { running }] = &state.confirms[..] else {
            panic!("the quit should ask once");
        };
        assert_eq!(running[..], ["claude (site)"]);
    }

    /// A torn-off window holding `roots`, each with a shell tab, and what the main window was
    /// last asked to reveal.
    fn window_watching_main_reveal(roots: &[&str]) -> (State, Rc<Cell<Option<u64>>>) {
        let mut second = State {
            window: 1,
            ..State::default()
        };
        for root in roots {
            let tabs = vec![fixture_tab("shell", b"$ ")];
            second
                .workspace
                .add_project(Project::new(root.into(), tabs));
        }
        let revealed = Rc::new(Cell::new(None));
        second.fleet.windows.on_reveal(MAIN_WINDOW, {
            let revealed = revealed.clone();
            move |session| revealed.set(Some(session))
        });
        (second, revealed)
    }

    #[test]
    fn moving_a_project_to_the_main_window_reveals_it_there() {
        let (mut second, revealed) = window_watching_main_reveal(&["/tmp", "/usr"]);
        second.workspace.select_project(0);
        let session = second.workspace.active_session().map(Session::id);
        move_to_main_window(&mut second, 0);
        assert_eq!(revealed.get(), session);
    }

    #[test]
    fn merging_a_window_into_the_main_window_reveals_its_projects_there() {
        let (mut second, revealed) = window_watching_main_reveal(&["/tmp", "/usr"]);
        let last = second.workspace.active_session().map(Session::id);
        merge_into_main(&mut second);
        assert_eq!(revealed.get(), last);
    }

    #[test]
    fn a_closed_window_is_no_longer_revealed() {
        let mut closed = State {
            window: 1,
            ..State::default()
        };
        let revealed = Rc::new(Cell::new(false));
        closed.fleet.windows.on_reveal(1, {
            let revealed = revealed.clone();
            move |_| revealed.set(true)
        });
        merge_into_main(&mut closed);

        closed.fleet.windows.reveal(0);
        assert!(!revealed.get());
    }

    /// A window whose first project's program waits on a clipboard read, beside a project with
    /// a close of its own pending.
    fn window_asking_to_read(window: WindowId) -> State {
        let mut state = State {
            window,
            started: true,
            ..State::default()
        };
        state
            .workspace
            .add_project(Project::new("/tmp".into(), vec![]));
        open_tab(
            &mut state,
            "ask",
            Some(r#"sh -c 'printf "\\033]52;c;?\\007"; cat'"#),
            None,
        );
        let session = state.workspace.active_session().map(Session::id).unwrap();
        state.confirms.push(Confirm::ClipboardRead {
            session,
            read: ClipboardRequest::Osc52 {
                location: ClipboardLocation::Standard,
                terminator: Terminator::StringTerminator,
            },
        });
        let tabs = vec![fixture_tab("shell", b"$ ")];
        state
            .workspace
            .add_project(Project::new("/usr".into(), tabs));
        let session = state.workspace.active_session().map(Session::id).unwrap();
        state.confirms.push(Confirm::Close {
            session,
            program: None,
        });
        state
    }

    /// Takes the moved projects into `window` and waits for the asking program to hear the refusal.
    fn assert_read_refused(fleet: &Fleet, window: WindowId) {
        let mut receiver = State {
            fleet: fleet.clone(),
            window,
            ..State::default()
        };
        assert!(adopt_projects(&mut receiver));
        let asking = receiver.workspace.project_index(Path::new("/tmp")).unwrap();
        receiver.workspace.select_project(asking);
        let session = receiver.workspace.active_session().unwrap();
        wait_until(
            std::time::Duration::from_secs(5),
            || "the read was never refused".to_owned(),
            || {
                (session.grid().lines().iter())
                    .any(|line| line.contains("]52;c;"))
                    .then_some(())
            },
        );
    }

    #[test]
    fn moving_a_project_to_the_main_window_refuses_only_its_own_clipboard_read() {
        let mut second = window_asking_to_read(1);
        move_to_main_window(&mut second, 0);
        assert!(matches!(second.confirms[..], [Confirm::Close { .. }]));
        assert_read_refused(&second.fleet, MAIN_WINDOW);
    }

    #[test]
    fn moving_a_project_to_a_new_window_refuses_only_its_own_clipboard_read() {
        let mut main = window_asking_to_read(MAIN_WINDOW);
        move_to_new_window(&mut main, 0, None);
        assert!(matches!(main.confirms[..], [Confirm::Close { .. }]));
        assert_read_refused(&main.fleet, 1);
    }

    #[test]
    fn a_project_released_off_the_windows_edge_is_torn_off() {
        assert!(torn_off([-4.0, 100.0], SIDEBAR_WIDTH));
        assert!(torn_off([40.0, -4.0], SIDEBAR_WIDTH));
        assert!(!torn_off([SIDEBAR_WIDTH + 10.0, 100.0], SIDEBAR_WIDTH));
    }
}
