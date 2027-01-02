//! Running what the user asked for: commands, shortcuts, the command centre's actions and the effects
//! plugins answer with.

use crate::state::State;
use anyhow::{Context as _, Result, bail, ensure};
use benches_core::LogErr;
use benches_core::history;
use benches_core::protocol::Scroll;
use benches_core::session::Session;
use benches_model::action::Action;
use benches_model::contributions;
use benches_model::keymap::{
    COMMANDS, Command, Keys, PROJECT_DIGIT, TAB_DIGIT, is_plugin_command, pressed,
};
use benches_platform::Link;
use benches_plugin::Effect;
use rune::{Key, KeyEvent, Tx};

use crate::actions::{
    merge_project, move_active_tab, move_project, open_find, open_palette, open_palette_with,
    open_project, open_tab, open_tray, pick_folder, request_close, scroll, toggle_git,
    toggle_last_drawer, tray_action,
};
use crate::docking::{cycle_focus, toggle_panel};
use crate::plugins;
use crate::windows::{
    move_tab_to_new_window, move_to_main_window, move_to_new_window, open_settings, reload_config,
};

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
        Command::MoveToNewWindow => move_to_new_window(state, state.workspace.active_index(), None),
        Command::MoveToMainWindow => move_to_main_window(state, state.workspace.active_index()),
        Command::MergeIntoMain => tx.close_window(),
        Command::Palette => open_palette(state, tx),
        Command::Find => open_find(state, tx),
        Command::ToggleSidebar => state.sidebar_hidden = !state.sidebar_hidden,
        Command::ToggleDrawer => toggle_last_drawer(state),
        Command::FocusPanel => cycle_focus(state, tx),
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

/// Workspace shortcuts. These keys never reach the terminal.
pub(crate) fn run_shortcut(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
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
        let last = state.workspace.projects().len().saturating_sub(1);
        state.workspace.select_project((digit - 1).min(last));
    } else if let Some(digit) = digit(TAB_DIGIT) {
        if let Some(project) = state.workspace.project() {
            let last = project.tabs().len().saturating_sub(1);
            state.workspace.select_tab((digit - 1).min(last));
        }
    } else {
        let plugin_command = (state.config.keys.iter())
            .find(|(id, chord)| is_plugin_command(id) && pressed(chord))
            .map(|(id, _)| id.clone());
        return plugin_command.is_some_and(|id| run_plugin_command(state, &id, tx));
    }
    true
}

/// `run_shortcut` for the text a focused field's editor would type, from the field's key handler,
/// which runs first. Off macOS an Alt chord, such as the Alt+digit tab chords, isn't a command
/// chord, so it arrives as text. Other keys are left to the field before `on_key`.
pub(crate) fn field_shortcut(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    matches!(event.key, Key::Text(_)) && run_shortcut(state, event, tx)
}

/// Runs the plugin command that `[keys]` names `id`, or answers that it isn't offered here.
fn run_plugin_command(state: &mut State, id: &str, tx: &mut Tx) -> bool {
    state.palette.forget_files();
    let plugins = state.fleet.plugins.plugins();
    let offered = contributions::command_actions(&plugins, state.here());
    let Some((_, action)) = offered.into_iter().find(|(offered, _)| offered == id) else {
        return false;
    };
    run_action(state, &action, tx);
    true
}

pub(crate) fn run_action(state: &mut State, action: &Action, tx: &mut Tx) {
    match action {
        Action::Command(command) => run_command(state, *command, tx),
        Action::Jump(root) => open_project(state, root.clone()),
        Action::MoveTab(root) => move_active_tab(state, root),
        Action::MoveProject(root) => merge_project(state, root),
        Action::SwitchProject(project, _) => state.workspace.select_project(*project),
        Action::SwitchTab(project, tab, _) => {
            state.workspace.select_project(*project);
            state.workspace.select_tab(*tab);
        }
        Action::RestartTray(index, _) => tray_action(state, *index, Some("restart")),
        Action::StopTray(index, _) => tray_action(state, *index, Some("stop")),
        Action::Run(command) => open_tab(state, &history::flattened(command), Some(command), None),
        Action::Tray(command) => open_tray(state, command, None),
        Action::Plugin(call) => plugins::invoke(state, call, tx),
        Action::Panel(toggle) => toggle_panel(state, toggle, tx),
        Action::Effects { effects, .. } | Action::Prefix { effects, .. } => {
            run_effects(state, effects, tx)
        }
        Action::PrefixRow(row, _) => run_action(state, &row.action, tx),
    }
}

/// Runs `effects` in order, stopping at the first that fails to show why in the command centre.
pub(crate) fn run_effects(state: &mut State, effects: &[Effect], tx: &mut Tx) {
    for effect in effects {
        if let Err(error) = run_effect(state, effect, tx) {
            state.palette.show_error(&error);
            return;
        }
    }
}

fn run_effect(state: &mut State, effect: &Effect, tx: &mut Tx) -> Result<()> {
    match effect {
        Effect::OpenProject { path } => open_project(state, path.clone()),
        Effect::OpenTab {
            title,
            command,
            cwd,
        } => {
            ensure!(
                state.workspace.project().is_some(),
                "No project to open a tab in"
            );
            open_tab(state, title, command.as_deref(), cwd.as_deref());
        }
        Effect::OpenTray { command, cwd } => {
            ensure!(
                state.workspace.project().is_some(),
                "No project to run a command in"
            );
            open_tray(state, command, cwd.as_deref());
        }
        Effect::SwitchProject { root } => {
            let index = state
                .workspace
                .project_index(root)
                .with_context(|| format!("No open project at {}", root.display()))?;
            state.workspace.select_project(index);
        }
        Effect::MoveProject { path } => move_project(state, path),
        Effect::RunCommand { id } => {
            let torn_off = state.is_torn_off();
            let spec = Command::from_id(id)
                .filter(|spec| (spec.enabled)(&state.workspace, &state.config, torn_off))
                .with_context(|| format!("No command “{id}” here"))?;
            run_command(state, spec.command, tx);
        }
        Effect::Fill { text } => open_palette_with(state, text, tx),
        Effect::OpenUrl { url } => {
            let link = Link::Url(url.clone());
            std::thread::spawn(move || benches_platform::open(&link).log_err("open url"));
        }
        Effect::Error { message } => bail!("{message}"),
        Effect::Close => state.palette.close(),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use benches_platform::SECURE_INPUT_SUPPORTED;

    use super::*;
    use crate::actions::open_tab;
    use crate::test_support::{chord_event, workspace_state};

    /// `benches-model`'s `test-support` feature sees to it, and nothing else would show it missing.
    #[test]
    fn tests_start_neither_the_developers_shell_nor_their_plugins() {
        let config = benches_model::config::default_config();
        assert_eq!(config.shell, std::path::Path::new("/bin/sh"));
        let home = tempfile::tempdir().unwrap();
        let paths = benches_core::config::Paths::under(home.path());
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins");
        let found = benches_model::contributions::plugin_dirs(&paths);
        assert!(!found.contains(&source), "{found:?}");
    }

    #[test]
    fn a_configured_chord_replaces_a_commands_default() {
        let mut state = workspace_state();
        let default = Command::ToggleSidebar.chord(&state.config).unwrap();
        state.config.keys = [("toggle_sidebar".to_owned(), "mod+alt+y".to_owned())].into();
        let mut press = |chord: &str| {
            let event = chord_event(chord);
            run_shortcut(&mut state, &event, &mut Tx::default())
        };
        assert!(!press(&default.to_string()));
        assert!(press("mod+alt+y"));
        assert!(state.sidebar_hidden);
    }

    #[test]
    fn the_manual_toggle_survives_tabs_but_not_losing_focus() {
        let mut state = workspace_state();
        state.workspace.set_window_focused(true);
        let mut tx = Tx::default();
        run_command(&mut state, Command::ToggleSecureInput, &mut tx);
        assert!(state.secure_input_wanted());
        assert_eq!(state.secure_input.enabled, SECURE_INPUT_SUPPORTED);
        open_tab(&mut state, "other", Some("cat"), None);
        assert!(state.secure_input_wanted());
        assert!(!state.sync_secure_input());
        assert_eq!(state.secure_input.enabled, SECURE_INPUT_SUPPORTED);
        state.workspace.set_window_focused(false);
        assert!(!state.secure_input_wanted());
        assert_eq!(state.sync_secure_input(), SECURE_INPUT_SUPPORTED);
        assert!(!state.secure_input.enabled);
        state.workspace.set_window_focused(true);
        assert!(state.secure_input_wanted());
        assert_eq!(state.sync_secure_input(), SECURE_INPUT_SUPPORTED);
        run_command(&mut state, Command::ToggleSecureInput, &mut tx);
        assert!(!state.secure_input_wanted());
        assert!(!state.secure_input.enabled);
    }
}
