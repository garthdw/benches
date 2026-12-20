//! Plugin panels: docked beside the terminals, one for each project that opened one, drawn from
//! the views their plugins push. See `docs/plugins/reference.md#panels`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};

use anyhow::{Result, anyhow, bail};
use benches_core::LogErr;
use benches_core::config::Theme;
use benches_core::grid::theme_palette;
use benches_core::plugins::{self, PanelEvent, Plugin};
use benches_core::process::Cancel;
use benches_plugin::{
    Answer, Context, Effect, Enter, Method, PanelRow, PanelView, ProjectInfo, Request, Response,
    TextColor,
};
use rune::{Key, KeyEvent, Mods, Tx, Waker};
use serde_json::Value;

use crate::app::State;
use crate::palette::{Action, show_error, spawn_waking};
use crate::plugins::{Here, context, run_effects, spawn_request};
use crate::session::Retarget;
use crate::view::detail_columns;

/// A panel contribution, which its command toggles.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PanelToggle {
    pub(crate) plugin: String,
    pub(crate) contribution: String,
    pub(crate) title: String,
}

/// The commands toggling the plugin panels offered here.
pub(crate) fn panel_actions(plugins: &[Plugin], here: Here) -> Vec<Action> {
    plugins
        .iter()
        .flat_map(|plugin| {
            (plugin.manifest.panels.iter())
                .filter(|panel| here.holds(panel.when, &panel.files))
                .map(|panel| {
                    Action::Panel(PanelToggle {
                        plugin: plugin.name().to_owned(),
                        contribution: panel.id.clone(),
                        title: panel.title.clone(),
                    })
                })
        })
        .collect()
}

/// What the window's panels share. Each project keeps its own open panel.
#[derive(Default)]
pub(crate) struct Panels {
    /// Whether the active project's panel has the keys, as its focus changes report, for the view,
    /// which can't ask Rune.
    pub(crate) focused: bool,
    /// The terminal palette of the theme the panels' detail text was last drawn in.
    palette: Option<(Theme, [[u8; 3]; 256])>,
}

impl Panels {
    /// The active project's panel.
    pub(crate) fn active(state: &State) -> Option<&OpenPanel> {
        state.workspace.project()?.panel.as_ref()
    }

    fn active_mut(state: &mut State) -> Option<&mut OpenPanel> {
        let active = state.workspace.active;
        state.workspace.projects.get_mut(active)?.panel.as_mut()
    }

    /// The colour of `color` in the terminal theme.
    pub(crate) fn color(&self, color: TextColor) -> Option<[u8; 3]> {
        match color {
            TextColor::Rgb(rgb) => Some(rgb),
            TextColor::Palette(index) => {
                let (_, palette) = self.palette.as_ref()?;
                palette.get(usize::from(index)).copied()
            }
        }
    }
}

/// A plugin panel open for a project.
pub(crate) struct OpenPanel {
    pub(crate) toggle: PanelToggle,
    /// The folder the panel was opened for, so it opens again when its project moves.
    root: PathBuf,
    /// Wakes the window showing the panel, which changes when its project moves to another.
    retarget: Retarget,
    /// The `open` request's id, which names the panel to its plugin.
    id: u64,
    /// The plugins as loaded when the panel opened, which it is closed through.
    plugins: Arc<Vec<Plugin>>,
    /// The panel's plugin, by its index in `plugins`.
    plugin: usize,
    /// What the plugin last told the panel, until `poll_panels` takes it.
    heard: Arc<Mutex<Heard>>,
    pub(crate) view: Option<PanelView>,
    /// The view's section titles and rows in order, each with its element key, which the panel
    /// lays out only near the visible part of.
    pub(crate) lines: Vec<(Line, String)>,
    /// Why the last call failed.
    pub(crate) error: Option<String>,
    /// Why the plugin's process ended, which ended the panel.
    pub(crate) ended: Option<String>,
    /// The selected row, by its section and key, so it holds across views.
    pub(crate) selected: Option<(usize, String)>,
    /// The effects that the `open` and each row's invoke answer with, once they come.
    calls: Vec<mpsc::Receiver<Result<Vec<Effect>>>>,
}

/// A line of a panel's list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Line {
    /// The title of the section at this index.
    Title(usize),
    /// A section's row, by their indices.
    Row(usize, usize),
}

impl OpenPanel {
    /// Wakes the window `waker` wakes from now on, as the project moved to it.
    pub(crate) fn retarget(&self, waker: Waker) {
        self.retarget.set(waker);
    }

    fn show(&mut self, view: PanelView) {
        let sections = view.sections.iter().enumerate();
        self.lines = sections
            .flat_map(|(index, section)| {
                let rows = section.rows.iter().enumerate();
                let rows =
                    rows.map(move |(at, row)| (Line::Row(index, at), row_key(index, &row.key)));
                std::iter::once((Line::Title(index), format!("panel-{index}"))).chain(rows)
            })
            .collect();
        self.view = Some(view);
    }

    fn row(&self, (section, key): &(usize, String)) -> Option<&PanelRow> {
        let rows = &self.view.as_ref()?.sections.get(*section)?.rows;
        rows.iter().find(|row| row.key == *key)
    }

    /// The selectable rows, in order, by their section and key.
    fn row_keys(&self) -> Vec<(usize, &str)> {
        let Some(view) = &self.view else {
            return Vec::new();
        };
        (self.lines.iter())
            .filter_map(|(line, _)| match *line {
                Line::Row(section, at) => {
                    let row = view.sections.get(section)?.rows.get(at)?;
                    Some((section, row.key.as_str()))
                }
                Line::Title(_) => None,
            })
            .collect()
    }
}

#[derive(Default)]
struct Heard {
    view: Option<PanelView>,
    ended: Option<String>,
}

impl Drop for OpenPanel {
    fn drop(&mut self) {
        let (plugins, plugin, id) = (self.plugins.clone(), self.plugin, self.id);
        let contribution = std::mem::take(&mut self.toggle.contribution);
        // Off the UI thread, as a plugin that reads slowly can hold up the write.
        std::thread::spawn(move || plugins[plugin].close_panel(id, &contribution));
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The panel's element key, which Rune focuses to give it the keys.
pub(crate) const PANEL_KEY: &str = "plugin-panel";

/// Closes the active project's panel if `toggle` opened it, else opens `toggle`'s in its place,
/// with the keys.
pub(crate) fn toggle_panel(state: &mut State, toggle: &PanelToggle, tx: &mut Tx) {
    let index = state.workspace.active;
    let Some(project) = state.workspace.projects.get_mut(index) else {
        return show_error(state, &anyhow!("No project to show {} for", toggle.title));
    };
    if (project.panel.take()).is_some_and(|open| open.toggle == *toggle) {
        return;
    }
    match open_panel(state, toggle.clone(), index) {
        Ok(panel) => {
            state.workspace.projects[index].panel = Some(panel);
            tx.focus(PANEL_KEY, false);
        }
        Err(error) => show_error(state, &error),
    }
}

/// Opens the active project's panel again, as after its plugin ended.
pub(crate) fn reopen_panel(state: &mut State, tx: &mut Tx) {
    let active = state.workspace.active;
    let open = (state.workspace.projects.get_mut(active)).and_then(|project| project.panel.take());
    if let Some(open) = open {
        toggle_panel(state, &open.toggle, tx);
    }
}

/// Asks the plugin, off the UI thread, to open the panel for project `index`, waking the window
/// with each view it pushes.
fn open_panel(state: &State, toggle: PanelToggle, index: usize) -> Result<OpenPanel> {
    let Some(project) = state.workspace.projects.get(index) else {
        bail!("No project to show {} for", toggle.title);
    };
    let context = Context {
        project: Some(ProjectInfo {
            root: project.root.clone(),
            name: project.name.clone(),
        }),
        ..context(state)
    };
    let plugins = state.fleet.plugins();
    let Some(plugin) = plugins
        .iter()
        .position(|plugin| plugin.name() == toggle.plugin)
    else {
        bail!("The {} plugin is no longer loaded", toggle.plugin);
    };
    let id = plugins::next_request_id();
    let request = Request {
        method: Method::Open,
        columns: Some(detail_columns(state.panel_width)),
        context,
        ..Request::new(id, toggle.contribution.clone())
    };
    let heard = Arc::new(Mutex::new(Heard::default()));
    let retarget = Retarget::new(state.window_waker());
    let show = {
        let (heard, waker) = (heard.clone(), retarget.waker());
        move |event| {
            match event {
                PanelEvent::View(view) => lock(&heard).view = Some(view),
                PanelEvent::Ended(why) => lock(&heard).ended = Some(why),
            }
            waker();
        }
    };
    let (shell, timeout) = (state.config.shell.clone(), plugins[plugin].timeout(None));
    let opening = spawn_waking(Some(retarget.waker()), {
        let plugins = plugins.clone();
        move || panel_effects(plugins[plugin].open_panel(&shell, &request, timeout, show))
    });
    Ok(OpenPanel {
        toggle,
        root: project.root.clone(),
        retarget,
        id,
        plugins,
        plugin,
        heard,
        view: None,
        lines: Vec::new(),
        error: None,
        ended: None,
        selected: None,
        calls: vec![opening],
    })
}

fn panel_effects(response: Result<Response>) -> Result<Vec<Effect>> {
    match response?.answer {
        Answer::Effects(effects) => Ok(effects),
        Answer::Error(message) => Err(anyhow!(message)),
        Answer::Rows(_) | Answer::Subjects(_) => bail!("A panel's answers can only be effects"),
    }
}

/// Opens again the panels that went stale, takes what the plugins told the panels, and runs the
/// effects their calls answered with.
pub(crate) fn poll_panels(state: &mut State, tx: &mut Tx) -> bool {
    let mut changed = reopen_stale(state);
    let theme = state.theme();
    if (state.workspace.projects.iter()).any(|project| project.panel.is_some())
        && (state.panels.palette.as_ref()).is_none_or(|(of, _)| of != theme)
        && let Some(palette) = theme_palette(theme).log_err("resolve the panel palette")
    {
        state.panels.palette = Some((theme.clone(), palette));
        changed = true;
    }
    let mut answers = Vec::new();
    let panels = state.workspace.projects.iter_mut();
    for panel in panels.filter_map(|project| project.panel.as_mut()) {
        let heard = std::mem::take(&mut *lock(&panel.heard));
        if let Some(view) = heard.view
            && panel.view.as_ref() != Some(&view)
        {
            panel.show(view);
            changed = true;
        }
        if heard.ended.is_some() {
            panel.ended = heard.ended;
            changed = true;
        }
        panel.calls.retain(|call| match call.try_recv() {
            Ok(answer) => {
                answers.push((panel.id, answer));
                false
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => false,
        });
    }
    for (id, answer) in answers {
        changed = true;
        let error = match answer {
            Ok(effects) => {
                run_effects(state, &effects, tx);
                None
            }
            Err(error) => Some(format!("{error:#}")),
        };
        let panels = state.workspace.projects.iter_mut();
        if let Some(panel) = panels
            .filter_map(|project| project.panel.as_mut())
            .find(|panel| panel.id == id)
        {
            panel.error = error;
        }
    }
    changed
}

/// Opens again the panels of projects moved to another folder, and those that the reloaded
/// plugins' predecessors kept, which ended with them; and closes those whose plugin or panel is
/// gone.
fn reopen_stale(state: &mut State) -> bool {
    let plugins = state.fleet.plugins();
    let stale: Vec<usize> = (state.workspace.projects.iter().enumerate())
        .filter(|(_, project)| {
            project.panel.as_ref().is_some_and(|panel| {
                !Arc::ptr_eq(&panel.plugins, &plugins) || panel.root != project.root
            })
        })
        .map(|(index, _)| index)
        .collect();
    for &index in &stale {
        let Some(old) = state.workspace.projects[index].panel.take() else {
            continue;
        };
        let offered = plugins.iter().any(|plugin| {
            plugin.name() == old.toggle.plugin
                && (plugin.manifest.panels.iter()).any(|panel| panel.id == old.toggle.contribution)
        });
        if !offered {
            continue;
        }
        match open_panel(state, old.toggle.clone(), index) {
            Ok(mut panel) => {
                panel.selected = old.selected.clone();
                state.workspace.projects[index].panel = Some(panel);
            }
            Err(error) => eprintln!("benches: reopen a plugin panel: {error:#}"),
        }
    }
    !stale.is_empty()
}

/// What clicking a panel's row or button does: its effects, or an invoke of its plugin with
/// its `data`, off the UI thread.
pub(crate) fn activate(state: &mut State, enter: &Enter, data: Option<Value>, tx: &mut Tx) {
    let invoke = match enter {
        Enter::Effects(effects) => return run_effects(state, effects, tx),
        Enter::Invoke { invoke } => invoke.clone(),
    };
    let Some(panel) = Panels::active(state) else {
        return;
    };
    let request = Request {
        data,
        panel: Some(panel.id),
        columns: Some(detail_columns(state.panel_width)),
        context: context(state),
        ..Request::new(plugins::next_request_id(), invoke)
    };
    let call = spawn_request(
        state,
        panel.plugins.clone(),
        panel.plugin,
        request,
        panel.plugins[panel.plugin].timeout(None),
        Cancel::default(),
        panel_effects,
    );
    if let Some(panel) = Panels::active_mut(state) {
        panel.calls.push(call);
    }
}

/// The element key of the row with `key` in section `section`.
pub(crate) fn row_key(section: usize, key: &str) -> String {
    format!("panel-{section}-row-{key}")
}

/// Selects a row of the active panel, and does what selecting it does. Whether selecting it
/// does anything.
pub(crate) fn select(state: &mut State, section: usize, key: &str, tx: &mut Tx) -> bool {
    let Some(panel) = Panels::active_mut(state) else {
        return false;
    };
    let selected = (section, key.to_owned());
    let select =
        (panel.row(&selected)).and_then(|row| Some((row.select.clone()?, row.data.clone())));
    panel.selected = Some(selected);
    let Some((select, data)) = select else {
        return false;
    };
    activate(state, &select, data, tx);
    true
}

/// Does what ↵ on the active panel's selected row does.
fn enter(state: &mut State, tx: &mut Tx) {
    let row = Panels::active(state).and_then(|panel| panel.row(panel.selected.as_ref()?));
    if let Some((enter, data)) = row.and_then(|row| Some((row.enter.clone()?, row.data.clone()))) {
        activate(state, &enter, data, tx);
    }
}

/// What clicking a row does: selects it, and presses it when it has nothing to show on
/// selection. The press gives the panel the keys.
pub(crate) fn click_row(state: &mut State, section: usize, key: &str, tx: &mut Tx) {
    if !select(state, section, key, tx) {
        enter(state, tx);
    }
}

/// The keys the focused panel takes: ↑ and ↓ select a row, ↵ presses it, and Esc gives the
/// keys back to the terminal. The rest go on to the window's shortcuts, and no further, as the
/// terminal doesn't have the keys.
pub(crate) fn on_key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if event.mods != Mods::default() {
        return false;
    }
    let Some(panel) = Panels::active(state) else {
        return false;
    };
    match event.key {
        Key::Escape => tx.blur(),
        Key::Up | Key::Down => {
            let rows = panel.row_keys();
            let Some(last) = rows.len().checked_sub(1) else {
                return true;
            };
            let at = (panel.selected.as_ref())
                .and_then(|(section, key)| rows.iter().position(|row| *row == (*section, key)));
            let next = match (event.key == Key::Up, at) {
                (true, Some(at)) => at.saturating_sub(1),
                (true, None) => last,
                (false, Some(at)) => (at + 1).min(last),
                (false, None) => 0,
            };
            let (section, key) = rows[next];
            tx.scroll_into_view(row_key(section, key));
            if Some(next) != at {
                let key = key.to_owned();
                select(state, section, &key, tx);
            }
        }
        Key::Enter => enter(state, tx),
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use benches_core::test_support::stub_plugin;
    use rune::{Mods, Runtime};

    use super::*;
    use crate::test_support::*;
    use crate::workspace::Status;

    const MANIFEST: &str = r#"
name = "stub"
exec = "run"
mode = "persistent"

[[panel]]
id = "changes"
title = "Changes"
"#;

    /// Pushes two rows on `open`, then answers; keeps each request in `opens`, `closes` or
    /// `invokes`.
    const SCRIPT: &str = r#"while read -r line; do
    id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
    case "$line" in
    *'"method":"open"'*)
        echo "$line" >> opens
        printf '{"panel":%s,"view":{"status":"main","sections":[{"title":"Files","rows":[{"key":"a","label":"a.rs","data":"a","enter":{"invoke":"pick"}},{"key":"b","label":"b.rs","data":"b","enter":{"invoke":"pick"}}]}]}}\n' "$id"
        printf '{"id":%s,"effects":[]}\n' "$id" ;;
    *'"method":"close"'*) echo "$line" >> closes ;;
    *)
        echo "$line" >> invokes
        printf '{"id":%s,"effects":[]}\n' "$id" ;;
    esac
done"#;

    /// As `SCRIPT`, with rows that show a diff when selected and stage when pressed.
    const DETAIL_SCRIPT: &str = r#"while read -r line; do
    id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
    panel=$(printf '%s' "$line" | sed 's/.*"panel":\([0-9]*\).*/\1/')
    rows='[{"key":"a","label":"a.rs","badge":{"text":"M"},"data":"a","enter":{"invoke":"stage"},"select":{"invoke":"show"}},{"key":"b","label":"b.rs","badge":{"text":"M"},"data":"b","enter":{"invoke":"stage"},"select":{"invoke":"show"}}]'
    case "$line" in
    *'"method":"open"'*)
        printf '{"panel":%s,"view":{"sections":[{"title":"Files","rows":%s}]}}\n' "$id" "$rows"
        printf '{"id":%s,"effects":[]}\n' "$id" ;;
    *'"method":"close"'*) ;;
    *'"contribution":"show"'*)
        echo "$line" >> invokes
        printf '{"panel":%s,"view":{"sections":[{"title":"Files","rows":%s}],"detail":{"title":"diff","lines":[{"text":"@@ -1 +1 @@"},{"text":"+added","styles":[{"start":0,"end":6,"fg":2,"bold":true}]}]}}}\n' "$panel" "$rows"
        printf '{"id":%s,"effects":[]}\n' "$id" ;;
    *)
        echo "$line" >> invokes
        printf '{"id":%s,"effects":[]}\n' "$id" ;;
    esac
done"#;

    fn stub(script: &str) -> (tempfile::TempDir, Vec<Plugin>) {
        let dir = stub_plugin(MANIFEST, script);
        let (plugins, errors) = plugins::discover(&[dir.path().to_owned()], &[]);
        assert!(errors.is_empty(), "{errors:?}");
        (dir, plugins)
    }

    fn requests(dir: &tempfile::TempDir, file: &str) -> Vec<Request> {
        let text = std::fs::read_to_string(dir.path().join("stub").join(file)).unwrap_or_default();
        let lines = text.lines();
        lines
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// The requests in `file`, once there are at least `count`.
    fn wait_for_requests(dir: &tempfile::TempDir, file: &str, count: usize) -> Vec<Request> {
        wait_until(
            Duration::from_secs(15),
            || format!("{count} requests in {file}"),
            || Some(requests(dir, file)).filter(|requests| requests.len() >= count),
        )
    }

    fn toggle() -> PanelToggle {
        PanelToggle {
            plugin: "stub".to_owned(),
            contribution: "changes".to_owned(),
            title: "Changes".to_owned(),
        }
    }

    /// The window with the stub plugin running `script` and its panel open for the first
    /// project, showing its rows.
    fn open_runtime(script: &str) -> (tempfile::TempDir, Runtime<State>) {
        let (dir, plugins) = stub(script);
        let mut runtime = workspace_runtime();
        runtime.state.fleet.set_plugins(plugins);
        runtime.update(|state, tx| toggle_panel(state, &toggle(), tx));
        frame_until(&mut runtime, "the panel's rows", |runtime| {
            runtime.find(&row_key(0, "b")).is_some()
        });
        (dir, runtime)
    }

    #[test]
    fn a_panel_takes_the_keys_until_esc() {
        let (dir, mut runtime) = open_runtime(SCRIPT);
        assert!(runtime.state.panels.focused);
        press(&mut runtime, Key::Down, Mods::default());
        press(&mut runtime, Key::Down, Mods::default());
        press(&mut runtime, Key::Enter, Mods::default());
        let invokes = wait_for_requests(&dir, "invokes", 1);
        let opened = requests(&dir, "opens")[0].id;
        assert_eq!(invokes[0].contribution, "pick");
        assert_eq!(invokes[0].data, Some(Value::from("b")));
        assert_eq!(invokes[0].panel, Some(opened));
        press(&mut runtime, Key::Escape, Mods::default());
        assert!(!runtime.state.panels.focused);
    }

    #[test]
    fn the_terminal_shows_unfocused_while_the_panel_has_the_keys() {
        let (_dir, mut runtime) = open_runtime(SCRIPT);
        runtime.state.workspace.set_window_focused(true);
        settle(&mut runtime);
        let focused = |runtime: &Runtime<State>| runtime.state.session().unwrap().focused();
        assert!(!focused(&runtime));
        press(&mut runtime, Key::Escape, Mods::default());
        settle(&mut runtime);
        assert!(focused(&runtime));
    }

    #[test]
    fn enter_presses_the_focused_panels_row_though_the_tab_exited() {
        let (dir, mut runtime) = open_runtime(SCRIPT);
        let project = &mut runtime.state.workspace.projects[0];
        project.tabs[project.active_tab].status = Status::Exited;
        press(&mut runtime, Key::Down, Mods::default());
        press(&mut runtime, Key::Enter, Mods::default());
        assert_eq!(
            wait_for_requests(&dir, "invokes", 1)[0].contribution,
            "pick"
        );
        let tab = runtime.state.workspace.active_tab().unwrap();
        assert_eq!(tab.status, Status::Exited, "the tab didn't respawn");
    }

    #[test]
    fn clicking_the_terminal_takes_the_keys_from_the_panel() {
        let (_dir, mut runtime) = open_runtime(SCRIPT);
        // Rune checks a live-only handler once the view has been still for a while.
        runtime.frame(1.0);
        click(&mut runtime, "terminal");
        settle(&mut runtime);
        assert!(!runtime.state.panels.focused);
        assert_eq!(runtime.live_only_warnings(), &[] as &[String]);
    }

    #[test]
    fn clicking_a_row_gives_the_panel_the_keys() {
        let (_dir, mut runtime) = open_runtime(SCRIPT);
        press(&mut runtime, Key::Escape, Mods::default());
        assert!(!runtime.state.panels.focused);
        click(&mut runtime, &row_key(0, "b"));
        assert!(runtime.state.panels.focused);
        let panel = Panels::active(&runtime.state).unwrap();
        assert_eq!(panel.selected, Some((0, "b".to_owned())));
    }

    #[test]
    fn selecting_a_row_shows_its_detail_and_enter_presses_it() {
        let (dir, mut runtime) = open_runtime(DETAIL_SCRIPT);
        click(&mut runtime, &row_key(0, "a"));
        let invokes = wait_for_requests(&dir, "invokes", 1);
        assert_eq!(invokes[0].contribution, "show", "a click only selects");
        assert_eq!(invokes[0].data, Some(Value::from("a")));
        let columns = detail_columns(runtime.state.panel_width);
        assert_eq!(invokes[0].columns, Some(columns));
        frame_until(&mut runtime, "the detail", |runtime| {
            runtime.find("panel-detail-1").is_some()
        });
        let panels = &runtime.state.panels;
        assert!(panels.color(TextColor::Palette(2)).is_some());

        press(&mut runtime, Key::Down, Mods::default());
        let invokes = wait_for_requests(&dir, "invokes", 2);
        assert_eq!(invokes[1].contribution, "show");
        assert_eq!(invokes[1].data, Some(Value::from("b")));
        press(&mut runtime, Key::Down, Mods::default());
        press(&mut runtime, Key::Enter, Mods::default());
        let invokes = wait_for_requests(&dir, "invokes", 3);
        assert_eq!(invokes.len(), 3, "the last row stays selected");
        assert_eq!(invokes[2].contribution, "stage");
        assert_eq!(invokes[2].data, Some(Value::from("b")));
    }

    #[test]
    fn a_selecting_rows_badge_presses_it() {
        let (dir, mut runtime) = open_runtime(DETAIL_SCRIPT);
        click(&mut runtime, &format!("{}-badge", row_key(0, "a")));
        let invokes = wait_for_requests(&dir, "invokes", 1);
        assert_eq!(invokes[0].contribution, "stage");
        assert_eq!(invokes[0].data, Some(Value::from("a")));
    }

    #[test]
    fn dragging_the_panel_edge_resizes_it() {
        let (_dir, mut runtime) = open_runtime(SCRIPT);
        let before = runtime.state.panel_width;
        let (x, y) = runtime.find("panel-resize").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_move(x - 50.0, y);
        runtime.pointer_move(x - 100.0, y);
        runtime.pointer_up(x - 100.0, y);
        settle(&mut runtime);
        let width = runtime.state.panel_width;
        assert!((width - (before + 100.0)).abs() < 4.0, "{width}");
        let shown = runtime.presented("plugin-panel").map(|(rect, _)| rect[2]);
        assert_eq!(shown, Some(width));
    }

    #[test]
    fn each_project_keeps_its_own_panel() {
        let (dir, mut runtime) = open_runtime(SCRIPT);
        runtime.state.workspace.select_project(1);
        settle(&mut runtime);
        assert!(runtime.find(&row_key(0, "a")).is_none());
        assert!(!runtime.state.panels.focused, "keys follow the panel away");
        runtime.state.workspace.select_project(0);
        settle(&mut runtime);
        assert!(runtime.find(&row_key(0, "a")).is_some());
        let opens = requests(&dir, "opens");
        assert_eq!(opens.len(), 1, "switching back reuses the panel");
        let project = opens[0].context.project.as_ref().unwrap();
        assert_eq!(project.root, Path::new("/dev/benches"));
    }

    #[test]
    fn a_panel_opens_again_for_its_projects_new_folder() {
        let (dir, mut runtime) = open_runtime(SCRIPT);
        runtime.state.workspace.change_root("/dev/moved".into());
        frame_until(&mut runtime, "the panel to open again", |_| {
            requests(&dir, "opens").len() == 2
        });
        let opens = requests(&dir, "opens");
        let project = opens[1].context.project.as_ref().unwrap();
        assert_eq!(project.root, Path::new("/dev/moved"));
        assert_eq!(requests(&dir, "closes").len(), 1, "the old panel closed");
    }

    #[test]
    fn a_panel_moves_with_its_project_to_another_window() {
        let (dir, mut runtime) = open_runtime(SCRIPT);
        let project = runtime.state.workspace.take_project(0).unwrap();
        runtime.state.fleet.send(1, project);
        let mut second = second_window(&runtime.state.fleet, 1);
        frame_until(&mut second, "the panel's rows", |second| {
            second.find(&row_key(0, "a")).is_some()
        });
        assert_eq!(requests(&dir, "opens").len(), 1, "it moved, not reopened");
        assert!(requests(&dir, "closes").is_empty());
    }

    #[test]
    fn closing_a_panel_tells_its_plugin() {
        let (dir, mut runtime) = open_runtime(SCRIPT);
        click(&mut runtime, "panel-close");
        settle(&mut runtime);
        assert!(runtime.find("plugin-panel").is_none());
        let closes = wait_for_requests(&dir, "closes", 1);
        assert_eq!(closes[0].panel, Some(requests(&dir, "opens")[0].id));
    }

    #[test]
    fn a_panel_says_its_plugin_stopped_and_reopens() {
        let (dir, mut runtime) = open_runtime(SCRIPT);
        runtime.state.fleet.plugins()[0].shutdown();
        frame_until(&mut runtime, "the stop notice", |runtime| {
            runtime.find("panel-reopen").is_some()
        });
        click(&mut runtime, "panel-reopen");
        frame_until(&mut runtime, "the panel's rows again", |runtime| {
            runtime.find(&row_key(0, "a")).is_some() && runtime.find("panel-reopen").is_none()
        });
        assert_eq!(requests(&dir, "opens").len(), 2);
    }

    #[test]
    fn reloaded_plugins_open_their_panels_again() {
        let (dir, mut runtime) = open_runtime(SCRIPT);
        let (reloaded, _) = plugins::discover(&[dir.path().to_owned()], &[]);
        runtime.state.fleet.set_plugins(reloaded);
        frame_until(&mut runtime, "the panel to open again", |_| {
            requests(&dir, "opens").len() == 2
        });
        frame_until(&mut runtime, "its rows", |runtime| {
            runtime.find(&row_key(0, "a")).is_some()
        });
    }
}
