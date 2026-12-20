//! Plugin panels: docked beside the terminals, one for each project that opened one, drawn from
//! the views their plugins push. See `docs/plugins/reference.md#panels`.

use std::path::{Path, PathBuf};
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
use rune::{Key, KeyEvent, Tx};
use serde_json::Value;

use crate::app::State;
use crate::palette::{Action, show_error, spawn_waking};
use crate::plugins::{Here, context, run_effects};

/// A panel contribution, which its command toggles.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PanelToggle {
    pub(crate) plugin: String,
    pub(crate) contribution: String,
    pub(crate) title: String,
}

/// The commands toggling the plugin panels offered here.
pub(crate) fn panel_actions(plugins: &[Plugin], here: Here) -> Vec<Action> {
    let panels = plugins.iter().flat_map(|plugin| {
        let panels = plugin.manifest.panels.iter();
        panels.map(move |panel| (plugin, panel))
    });
    panels
        .filter(|(_, panel)| here.holds(panel.when, &panel.files))
        .map(|(plugin, panel)| {
            Action::Panel(PanelToggle {
                plugin: plugin.name().to_owned(),
                contribution: panel.id.clone(),
                title: panel.title.clone(),
            })
        })
        .collect()
}

/// The window's open panels, at most one for each project.
#[derive(Default)]
pub(crate) struct Panels {
    open: Vec<OpenPanel>,
    /// Whether keys go to the active project's panel rather than its terminal.
    pub(crate) focused: bool,
    /// The terminal palette of the theme the panels' detail text was last drawn in.
    palette: Option<(Theme, [[u8; 3]; 256])>,
}

impl Panels {
    /// The active project's panel.
    pub(crate) fn active(&self, state: &State) -> Option<&OpenPanel> {
        let root = &state.workspace.project()?.root;
        self.open.iter().find(|panel| panel.root == *root)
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

    fn active_index(state: &State) -> Option<usize> {
        let root = &state.workspace.project()?.root;
        state
            .panels
            .open
            .iter()
            .position(|panel| panel.root == *root)
    }
}

/// A plugin panel open for a project.
pub(crate) struct OpenPanel {
    pub(crate) toggle: PanelToggle,
    root: PathBuf,
    /// The `open` request's id, which names the panel to its plugin.
    id: u64,
    /// The plugins as loaded when the panel opened, which it is closed through.
    plugins: Arc<Vec<Plugin>>,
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
}

#[derive(Default)]
struct Heard {
    view: Option<PanelView>,
    ended: Option<String>,
}

impl Drop for OpenPanel {
    fn drop(&mut self) {
        let close = Request {
            method: Method::Close,
            panel: Some(self.id),
            ..Request::new(plugins::next_request_id(), self.toggle.contribution.clone())
        };
        let (plugins, name, id) = (self.plugins.clone(), self.toggle.plugin.clone(), self.id);
        // Off the UI thread, as a plugin that reads slowly can hold up the write.
        std::thread::spawn(move || {
            if let Some(plugin) = plugins.iter().find(|plugin| plugin.name() == name) {
                plugin.close_panel(id, &close);
            }
        });
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Closes the active project's panel if `toggle` opened it, else opens `toggle`'s in its place,
/// with the keys.
pub(crate) fn toggle_panel(state: &mut State, toggle: &PanelToggle) {
    let open = Panels::active_index(state).map(|index| state.panels.open.remove(index));
    if open.is_some_and(|open| open.toggle == *toggle) {
        state.panels.focused = false;
        return;
    }
    let Some(root) = state
        .workspace
        .project()
        .map(|project| project.root.clone())
    else {
        return show_error(state, &anyhow!("No project to show {} for", toggle.title));
    };
    match open_panel(state, toggle.clone(), &root) {
        Ok(panel) => {
            state.panels.open.push(panel);
            state.panels.focused = true;
        }
        Err(error) => show_error(state, &error),
    }
}

/// Opens the active project's panel again, as after its plugin ended.
pub(crate) fn reopen_panel(state: &mut State) {
    let Some(index) = Panels::active_index(state) else {
        return;
    };
    let toggle = state.panels.open.remove(index).toggle.clone();
    toggle_panel(state, &toggle);
}

/// Asks the plugin, off the UI thread, to open the panel for the project at `root`, waking the
/// window with each view it pushes.
fn open_panel(state: &State, toggle: PanelToggle, root: &Path) -> Result<OpenPanel> {
    let index = state.workspace.project_index(root);
    let project = index.and_then(|index| state.workspace.projects.get(index));
    let Some(project) = project else {
        bail!(
            "No project at {} to show {} for",
            root.display(),
            toggle.title
        );
    };
    let context = Context {
        project: Some(ProjectInfo {
            root: project.root.clone(),
            name: project.name.clone(),
        }),
        ..context(state)
    };
    let plugins = state.fleet.plugins();
    let Some(index) = plugins
        .iter()
        .position(|plugin| plugin.name() == toggle.plugin)
    else {
        bail!("The {} plugin is no longer loaded", toggle.plugin);
    };
    let id = plugins::next_request_id();
    let request = Request {
        method: Method::Open,
        columns: Some(detail_columns(state)),
        context,
        ..Request::new(id, toggle.contribution.clone())
    };
    let heard = Arc::new(Mutex::new(Heard::default()));
    let show = {
        let (heard, waker) = (heard.clone(), state.waker.clone());
        move |event| {
            match event {
                PanelEvent::View(view) => lock(&heard).view = Some(view),
                PanelEvent::Ended(why) => lock(&heard).ended = Some(why),
            }
            if let Some(waker) = &waker {
                waker();
            }
        }
    };
    let (shell, timeout) = (state.config.shell.clone(), plugins[index].timeout(None));
    let opening = spawn_waking(state.waker.clone(), {
        let plugins = plugins.clone();
        move || panel_effects(plugins[index].open_panel(&shell, &request, timeout, show))
    });
    Ok(OpenPanel {
        toggle,
        root: root.to_owned(),
        id,
        plugins,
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

/// Closes the panels of projects the window no longer has, opens again those whose plugins were
/// reloaded, takes what the plugins told them, and runs the effects their calls answered with.
pub(crate) fn poll_panels(state: &mut State, tx: &mut Tx) -> bool {
    let before = state.panels.open.len();
    let roots: Vec<PathBuf> = (state.workspace.projects.iter())
        .map(|project| project.root.clone())
        .collect();
    state
        .panels
        .open
        .retain(|panel| roots.contains(&panel.root));
    let mut changed = state.panels.open.len() != before;
    changed |= reopen_reloaded(state);
    let theme = state.theme();
    if state
        .panels
        .palette
        .as_ref()
        .is_none_or(|(of, _)| of != theme)
        && let Some(palette) = theme_palette(theme).log_err("resolve the panel palette")
    {
        state.panels.palette = Some((theme.clone(), palette));
        changed = true;
    }
    let mut answers = Vec::new();
    for panel in &mut state.panels.open {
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
        if let Some(panel) = state.panels.open.iter_mut().find(|panel| panel.id == id) {
            panel.error = error;
        }
    }
    if state.panels.focused && state.panels.active(state).is_none() {
        state.panels.focused = false;
        changed = true;
    }
    changed
}

/// Opens again, through the reloaded plugins, the panels that the old ones kept, which ended
/// with them; and closes those whose plugin or panel is gone.
fn reopen_reloaded(state: &mut State) -> bool {
    let plugins = state.fleet.plugins();
    let stale: Vec<OpenPanel> = {
        let (stale, current) = std::mem::take(&mut state.panels.open)
            .into_iter()
            .partition(|panel| !Arc::ptr_eq(&panel.plugins, &plugins));
        state.panels.open = current;
        stale
    };
    let changed = !stale.is_empty();
    for old in stale {
        let offered = plugins.iter().any(|plugin| {
            plugin.name() == old.toggle.plugin
                && (plugin.manifest.panels.iter()).any(|panel| panel.id == old.toggle.contribution)
        });
        if !offered {
            continue;
        }
        match open_panel(state, old.toggle.clone(), &old.root) {
            Ok(mut panel) => {
                panel.selected = old.selected.clone();
                state.panels.open.push(panel);
            }
            Err(error) => eprintln!("benches: reopen a plugin panel: {error:#}"),
        }
    }
    changed
}

/// What clicking a panel's row or button does: its effects, or an invoke of its plugin with
/// its `data`, off the UI thread.
pub(crate) fn activate(state: &mut State, enter: &Enter, data: Option<Value>, tx: &mut Tx) {
    let invoke = match enter {
        Enter::Effects(effects) => return run_effects(state, effects, tx),
        Enter::Invoke { invoke } => invoke.clone(),
    };
    let Some(index) = Panels::active_index(state) else {
        return;
    };
    let panel = &state.panels.open[index];
    let Some(plugin_index) =
        (panel.plugins.iter()).position(|plugin| plugin.name() == panel.toggle.plugin)
    else {
        return;
    };
    let plugins = panel.plugins.clone();
    let request = Request {
        data,
        panel: Some(panel.id),
        columns: Some(detail_columns(state)),
        context: context(state),
        ..Request::new(plugins::next_request_id(), invoke)
    };
    let (shell, timeout) = (
        state.config.shell.clone(),
        plugins[plugin_index].timeout(None),
    );
    let call = spawn_waking(state.waker.clone(), move || {
        let plugin = &plugins[plugin_index];
        panel_effects(plugins::invoke(
            &shell,
            plugin,
            &request,
            timeout,
            &Cancel::default(),
        ))
    });
    state.panels.open[index].calls.push(call);
}

/// The element key of the row with `key` in section `section`.
pub(crate) fn row_key(section: usize, key: &str) -> String {
    format!("panel-{section}-row-{key}")
}

/// How many monospace cells wide the active panel's detail is.
fn detail_columns(state: &State) -> u16 {
    crate::view::detail_columns(state.panel_width)
}

/// Selects a row of the active panel, and does what selecting it does.
pub(crate) fn select(state: &mut State, section: usize, key: &str, tx: &mut Tx) {
    let Some(index) = Panels::active_index(state) else {
        return;
    };
    let panel = &mut state.panels.open[index];
    let selected = (section, key.to_owned());
    let select =
        (panel.row(&selected)).and_then(|row| Some((row.select.clone()?, row.data.clone())));
    panel.selected = Some(selected);
    if let Some((select, data)) = select {
        activate(state, &select, data, tx);
    }
}

/// Does what ↵ on the active panel's selected row does.
fn enter(state: &mut State, tx: &mut Tx) {
    let row = Panels::active_index(state).and_then(|index| {
        let panel = &state.panels.open[index];
        panel.row(panel.selected.as_ref()?)
    });
    if let Some((enter, data)) = row.and_then(|row| Some((row.enter.clone()?, row.data.clone()))) {
        activate(state, &enter, data, tx);
    }
}

/// What clicking a row does: selects it and gives the panel the keys, and presses it when it
/// has nothing to show on selection.
pub(crate) fn click_row(state: &mut State, section: usize, key: &str, tx: &mut Tx) {
    state.panels.focused = true;
    select(state, section, key, tx);
    let shows = state
        .panels
        .active(state)
        .and_then(|panel| panel.row(&(section, key.to_owned())));
    if shows.is_some_and(|row| row.select.is_none()) {
        enter(state, tx);
    }
}

/// The keys a focused panel takes: ↑ and ↓ select a row, ↵ presses it, and Esc gives
/// the keys back to the terminal. It keeps the rest from the terminal, which isn't focused.
pub(crate) fn on_key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if !state.panels.focused {
        return false;
    }
    let Some(index) = Panels::active_index(state) else {
        return false;
    };
    let panel = &mut state.panels.open[index];
    let rows: Vec<(usize, &str)> = (panel.view.iter())
        .flat_map(|view| view.sections.iter().enumerate())
        .flat_map(|(section, rows)| rows.rows.iter().map(move |row| (section, row.key.as_str())))
        .collect();
    let at = (panel.selected.as_ref())
        .and_then(|(section, key)| rows.iter().position(|row| *row == (*section, key.as_str())));
    match event.key {
        Key::Escape => state.panels.focused = false,
        Key::Up | Key::Down if !rows.is_empty() => {
            let last = rows.len() - 1;
            let up = event.key == Key::Up;
            let next = match (up, at) {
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
        _ => {}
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

    fn toggle() -> PanelToggle {
        PanelToggle {
            plugin: "stub".to_owned(),
            contribution: "changes".to_owned(),
            title: "Changes".to_owned(),
        }
    }

    /// The window with the stub plugin's panel open for the first project, showing its rows.
    fn open_runtime() -> (tempfile::TempDir, Runtime<State>) {
        open_runtime_running(SCRIPT)
    }

    fn open_runtime_running(script: &str) -> (tempfile::TempDir, Runtime<State>) {
        let (dir, plugins) = stub(script);
        let mut runtime = workspace_runtime();
        runtime.state.fleet.set_plugins(plugins);
        toggle_panel(&mut runtime.state, &toggle());
        frame_until(&mut runtime, "the panel's rows", |runtime| {
            runtime.find(&row_key(0, "b")).is_some()
        });
        (dir, runtime)
    }

    #[test]
    fn a_panel_takes_the_keys_until_esc() {
        let (dir, mut runtime) = open_runtime();
        assert!(runtime.state.panels.focused);
        press(&mut runtime, Key::Down, Mods::default());
        press(&mut runtime, Key::Down, Mods::default());
        press(&mut runtime, Key::Enter, Mods::default());
        let invokes = wait_until(
            Duration::from_secs(15),
            || "the row's invoke".to_owned(),
            || Some(requests(&dir, "invokes")).filter(|invokes| !invokes.is_empty()),
        );
        let opened = requests(&dir, "opens")[0].id;
        assert_eq!(invokes[0].contribution, "pick");
        assert_eq!(invokes[0].data, Some(Value::from("b")));
        assert_eq!(invokes[0].panel, Some(opened));
        press(&mut runtime, Key::Escape, Mods::default());
        assert!(!runtime.state.panels.focused);
    }

    #[test]
    fn clicking_the_terminal_takes_the_keys_from_the_panel() {
        let (_dir, mut runtime) = open_runtime();
        // Rune checks a live-only handler once the view has been still for a while.
        runtime.frame(1.0);
        click(&mut runtime, "terminal");
        settle(&mut runtime);
        assert!(!runtime.state.panels.focused);
        assert_eq!(runtime.live_only_warnings(), &[] as &[String]);
    }

    #[test]
    fn clicking_a_row_gives_the_panel_the_keys() {
        let (_dir, mut runtime) = open_runtime();
        press(&mut runtime, Key::Escape, Mods::default());
        assert!(!runtime.state.panels.focused);
        click(&mut runtime, &row_key(0, "b"));
        assert!(runtime.state.panels.focused);
        let panel = runtime.state.panels.active(&runtime.state).unwrap();
        assert_eq!(panel.selected, Some((0, "b".to_owned())));
    }

    fn invokes_of(dir: &tempfile::TempDir, count: usize) -> Vec<Request> {
        wait_until(
            Duration::from_secs(15),
            || format!("{count} invokes"),
            || Some(requests(dir, "invokes")).filter(|invokes| invokes.len() >= count),
        )
    }

    #[test]
    fn selecting_a_row_shows_its_detail_and_enter_presses_it() {
        let (dir, mut runtime) = open_runtime_running(DETAIL_SCRIPT);
        click(&mut runtime, &row_key(0, "a"));
        let invokes = invokes_of(&dir, 1);
        assert_eq!(invokes[0].contribution, "show", "a click only selects");
        assert_eq!(invokes[0].data, Some(Value::from("a")));
        let columns = crate::view::detail_columns(runtime.state.panel_width);
        assert_eq!(invokes[0].columns, Some(columns));
        frame_until(&mut runtime, "the detail", |runtime| {
            runtime.find("panel-detail-1").is_some()
        });
        let panels = &runtime.state.panels;
        assert!(panels.color(TextColor::Palette(2)).is_some());

        press(&mut runtime, Key::Down, Mods::default());
        let invokes = invokes_of(&dir, 2);
        assert_eq!(invokes[1].contribution, "show");
        assert_eq!(invokes[1].data, Some(Value::from("b")));
        press(&mut runtime, Key::Down, Mods::default());
        press(&mut runtime, Key::Enter, Mods::default());
        let invokes = invokes_of(&dir, 3);
        assert_eq!(invokes.len(), 3, "the last row stays selected");
        assert_eq!(invokes[2].contribution, "stage");
        assert_eq!(invokes[2].data, Some(Value::from("b")));
    }

    #[test]
    fn a_selecting_rows_badge_presses_it() {
        let (dir, mut runtime) = open_runtime_running(DETAIL_SCRIPT);
        click(&mut runtime, &format!("{}-badge", row_key(0, "a")));
        let invokes = invokes_of(&dir, 1);
        assert_eq!(invokes[0].contribution, "stage");
        assert_eq!(invokes[0].data, Some(Value::from("a")));
    }

    #[test]
    fn dragging_the_panel_edge_resizes_it() {
        let (_dir, mut runtime) = open_runtime();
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
        let (dir, mut runtime) = open_runtime();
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
    fn closing_a_panel_tells_its_plugin() {
        let (dir, mut runtime) = open_runtime();
        click(&mut runtime, "panel-close");
        settle(&mut runtime);
        assert!(runtime.find("plugin-panel").is_none());
        let closes = wait_until(
            Duration::from_secs(15),
            || "the close".to_owned(),
            || Some(requests(&dir, "closes")).filter(|closes| !closes.is_empty()),
        );
        assert_eq!(closes[0].panel, Some(requests(&dir, "opens")[0].id));
    }

    #[test]
    fn a_panel_says_its_plugin_stopped_and_reopens() {
        let (dir, mut runtime) = open_runtime();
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
        let (dir, mut runtime) = open_runtime();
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
