//! Plugin panels: each project has a dock beside its terminals, which shows one of the panels
//! open for it, drawn from the views their plugins push. See `docs/plugins/reference.md#panels`.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};

use anyhow::{Result, anyhow, bail};
use benches_core::LogErr;
use benches_core::plugins::{self, PanelFeed, Plugin};
use benches_core::process::Cancel;
use benches_plugin::{
    Answer, Context, Effect, Enter, Method, PanelButton, PanelRow, PanelSection, PanelView,
    ProjectInfo, Request, Response, Tone,
};
use rune::{
    Color, Cx, El, GrowthSpec, Key, KeyEvent, Mods, ScrollSpec, Tx, Waker, col, el, row, text, tok,
};
use serde_json::Value;

use crate::app::State;
use crate::palette::{show_error, spawn_waking};
use crate::plugins::{context, run_effects};
use crate::session::Retarget;
use crate::view::{
    TAB_MAX_WIDTH, TAB_STRIP_HEIGHT, danger, pill, reactive, resize_grip, sidebar_metrics, success,
    warning,
};

pub(crate) const DOCK_WIDTH: f32 = 320.0;
const DOCK_WIDTHS: (f32, f32) = (240.0, 1200.0);
/// The width the dock leaves the terminals in a narrow window, while it can.
const TERMINALS_MIN_WIDTH: f32 = 320.0;
const LINE_HEIGHT: f32 = 26.0;
const PADDING: f32 = 12.0;

/// A panel a plugin declares, which its command toggles.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PanelToggle {
    pub(crate) plugin: String,
    pub(crate) contribution: String,
    pub(crate) title: String,
}

impl PanelToggle {
    /// Whether `other` is the same panel, whose title a reload may have changed.
    fn is(&self, other: &Self) -> bool {
        (&self.plugin, &self.contribution) == (&other.plugin, &other.contribution)
    }
}

/// A project's open panels, one of which shows.
#[derive(Default)]
pub(crate) struct Dock {
    panels: Vec<OpenPanel>,
    /// Always a panel's index, unless there are none.
    shown: usize,
}

impl Dock {
    pub(crate) fn is_empty(&self) -> bool {
        self.panels.is_empty()
    }

    fn shown(&self) -> Option<&OpenPanel> {
        self.panels.get(self.shown)
    }

    fn shown_mut(&mut self) -> Option<&mut OpenPanel> {
        self.panels.get_mut(self.shown)
    }

    fn position(&self, toggle: &PanelToggle) -> Option<usize> {
        self.panels.iter().position(|panel| panel.toggle.is(toggle))
    }

    fn close(&mut self, index: usize) {
        if index < self.panels.len() {
            self.panels.remove(index);
        }
        if index < self.shown {
            self.shown -= 1;
        }
        self.shown = self.shown.min(self.panels.len().saturating_sub(1));
    }

    /// Takes in the panels of another dock for the same folder, besides those already here.
    pub(crate) fn merge(&mut self, other: Self) {
        for panel in other.panels {
            if self.position(&panel.toggle).is_none() {
                self.panels.push(panel);
            }
        }
    }

    /// Wakes the window `waker` wakes from now on, as the project moved to it.
    pub(crate) fn retarget(&self, waker: &Waker) {
        for panel in &self.panels {
            panel.retarget.set(waker.clone());
        }
    }
}

type Opening = mpsc::Receiver<Result<(PanelFeed, Response)>>;

struct OpenPanel {
    toggle: PanelToggle,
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
    /// The plugin's answer to the `open`, until it comes.
    opening: Option<Opening>,
    feed: Option<PanelFeed>,
    view: Option<PanelView>,
    /// The view's section titles and rows in order, each with its element key, which the panel
    /// lays out only near the visible part of.
    lines: Vec<(Line, String)>,
    /// Why the last update or call failed.
    error: Option<String>,
    /// Why the panel can't go on until it opens again.
    ended: Option<String>,
    selected: Option<RowName>,
    /// Where the selected row is in its section, or was before it went, which the arrows go on
    /// from.
    selected_at: usize,
    /// What each row's or button's invoke answers with, once it does.
    calls: Vec<mpsc::Receiver<Result<Response>>>,
}

/// What a row is known by, which holds across views as its place doesn't.
#[derive(Clone, Debug, PartialEq)]
struct RowName {
    /// The section's id.
    section: String,
    key: String,
}

impl RowName {
    fn of(section: &PanelSection, row: &PanelRow) -> Self {
        Self {
            section: section.id.clone(),
            key: row.key.clone(),
        }
    }

    /// The row's element key. The length keeps apart names that would join up the same.
    fn element(&self) -> String {
        let Self { section, key } = self;
        format!("panel-row-{}-{section}-{key}", section.len())
    }
}

/// A line of a panel's list.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Line {
    /// The title of the section at this index.
    Title(usize),
    /// A section's row, by their indices.
    Row(usize, usize),
}

impl OpenPanel {
    /// The row `name` names, and where it is in its section.
    fn find(&self, name: &RowName) -> Option<(usize, &PanelRow)> {
        let mut sections = self.view.as_ref()?.sections.iter();
        let section = sections.find(|section| section.id == name.section)?;
        let mut rows = section.rows.iter().enumerate();
        rows.find(|(_, row)| row.key == name.key)
    }

    fn select(&mut self, name: &RowName) {
        self.selected = Some(name.clone());
        self.place_selected();
    }

    fn place_selected(&mut self) {
        let found = self.selected.as_ref().and_then(|name| self.find(name));
        if let Some((at, _)) = found {
            self.selected_at = at;
        }
    }

    /// The row before or after the selected one, or after the place it went from, and the last or
    /// first without one.
    fn next(&self, back: bool) -> Option<RowName> {
        let mut rows = self.rows();
        let selected = self.selected.as_ref();
        let at = selected.and_then(|name| rows.iter().position(|row| row == name));
        let gap = || {
            let name = selected?;
            let start = rows.iter().position(|row| row.section == name.section)?;
            let count = (rows.iter().filter(|row| row.section == name.section)).count();
            Some(start + self.selected_at.min(count))
        };
        let last = rows.len().checked_sub(1)?;
        let next = match (back, at, gap()) {
            (true, at, gap) if let Some(at) = at.or(gap) => at.checked_sub(1)?,
            (true, ..) => last,
            (false, Some(at), _) => at + 1,
            // The row after the gap is in its place.
            (false, None, gap) => gap.unwrap_or(0).min(last),
        };
        (next <= last).then(|| rows.swap_remove(next))
    }

    /// The rows' names in order.
    fn rows(&self) -> Vec<RowName> {
        let sections = self.view.iter().flat_map(|view| &view.sections);
        sections
            .flat_map(|section| section.rows.iter().map(|row| RowName::of(section, row)))
            .collect()
    }

    /// Takes what the plugin answered and pushed, adding the effects it asked for to `effects`.
    /// Whether the panel looks different.
    fn poll(&mut self, effects: &mut Vec<Effect>) -> bool {
        let mut changed = false;
        let opened = self.opening.as_ref().map(mpsc::Receiver::try_recv);
        match opened {
            None | Some(Err(mpsc::TryRecvError::Empty)) => {}
            Some(answer) => {
                self.opening = None;
                changed = true;
                match answer.map_err(Into::into).flatten() {
                    Ok((feed, response)) => {
                        self.feed = Some(feed);
                        self.answered(Ok(response), effects);
                    }
                    Err(error) => self.ended = Some(format!("It didn't open: {error:#}")),
                }
            }
        }
        if let Some(feed) = &mut self.feed {
            let change = feed.update(&mut self.view);
            if change.changed {
                self.lines = lines(self.view.as_ref());
                self.place_selected();
                self.error = None;
            }
            changed |= change.changed || change.error.is_some() || change.ended.is_some();
            self.error = change.error.or(self.error.take());
            if let Some(why) = change.ended {
                self.ended = Some(format!("It stopped: {why}"));
            }
        }
        for call in std::mem::take(&mut self.calls) {
            match call.try_recv() {
                Err(mpsc::TryRecvError::Empty) => self.calls.push(call),
                answer => {
                    changed = true;
                    self.answered(answer.map_err(Into::into).flatten(), effects);
                }
            }
        }
        changed
    }

    fn answered(&mut self, response: Result<Response>, effects: &mut Vec<Effect>) {
        let error = match response.map(|response| response.answer) {
            Ok(Answer::Effects(answered)) => {
                effects.extend(answered);
                None
            }
            Ok(Answer::Error(message)) => Some(message),
            Ok(Answer::Rows(_) | Answer::Subjects(_)) => {
                Some("the plugin answered with rows, but a panel only takes effects".to_owned())
            }
            Err(error) => Some(format!("{error:#}")),
        };
        self.error = error;
    }
}

impl Drop for OpenPanel {
    fn drop(&mut self) {
        let (plugins, plugin, id) = (self.plugins.clone(), self.plugin, self.id);
        let contribution = std::mem::take(&mut self.toggle.contribution);
        let opening = self.opening.take();
        // Off the UI thread, as a plugin that reads slowly can hold up the write.
        std::thread::spawn(move || {
            // Closing a panel that hasn't registered yet would leave it open.
            if let Some(opening) = opening {
                opening.recv().ok();
            }
            plugins[plugin].close_panel(id, &contribution);
        });
    }
}

fn lines(view: Option<&PanelView>) -> Vec<(Line, String)> {
    let sections = view.map_or(&[][..], |view| &view.sections);
    (sections.iter().enumerate())
        .flat_map(|(section, shown)| {
            let rows = (shown.rows.iter().enumerate()).map(move |(index, row)| {
                (Line::Row(section, index), RowName::of(shown, row).element())
            });
            std::iter::once((Line::Title(section), format!("panel-section-{section}"))).chain(rows)
        })
        .collect()
}

/// The dock's element key, which Rune focuses to give it the keys. Each project has its own, so
/// that selecting another gives the keys to its terminal.
fn dock_key(root: &Path) -> String {
    format!("dock-{}", root.display())
}

fn shown(state: &State) -> Option<&OpenPanel> {
    state.workspace.project()?.dock.shown()
}

fn shown_mut(state: &mut State) -> Option<&mut OpenPanel> {
    let active = state.workspace.active;
    (state.workspace.projects.get_mut(active)?.dock).shown_mut()
}

fn focus(state: &State, tx: &mut Tx) {
    if let Some(project) = state.workspace.project() {
        tx.focus(dock_key(&project.root), false);
    }
}

/// Shows the panel at `index` of the active project's dock, with the keys.
fn show(state: &mut State, index: usize, tx: &mut Tx) {
    let active = state.workspace.active;
    if let Some(project) = state.workspace.projects.get_mut(active)
        && index < project.dock.panels.len()
    {
        project.dock.shown = index;
        focus(state, tx);
    }
}

/// Gives the keys to the dock's first panel, then to each next one, then back to the terminal.
pub(crate) fn cycle_focus(state: &mut State, tx: &mut Tx) {
    let Some(project) = state.workspace.project() else {
        return;
    };
    let next = if state.dock_focused {
        project.dock.shown + 1
    } else {
        0
    };
    if next < project.dock.panels.len() {
        show(state, next, tx);
    } else if state.dock_focused {
        tx.blur();
    }
}

/// Closes the active project's panel `toggle` names if it shows, else shows it with the keys,
/// opening it first if it isn't.
pub(crate) fn toggle_panel(state: &mut State, toggle: &PanelToggle, tx: &mut Tx) {
    let active = state.workspace.active;
    let Some(project) = state.workspace.projects.get_mut(active) else {
        return show_error(state, &anyhow!("No project to show {} for", toggle.title));
    };
    match project.dock.position(toggle) {
        Some(index) if index == project.dock.shown => project.dock.close(index),
        Some(index) => show(state, index, tx),
        None => match open(state, toggle, active) {
            Ok(panel) => {
                let panels = &mut state.workspace.projects[active].dock.panels;
                panels.push(panel);
                let last = panels.len() - 1;
                show(state, last, tx);
            }
            Err(error) => show_error(state, &error),
        },
    }
}

fn close_shown(state: &mut State) {
    let active = state.workspace.active;
    if let Some(project) = state.workspace.projects.get_mut(active) {
        project.dock.close(project.dock.shown);
    }
}

/// Opens the shown panel again, as after its plugin ended.
fn reopen_shown(state: &mut State, tx: &mut Tx) {
    let active = state.workspace.active;
    if let Some(project) = state.workspace.project() {
        reopen(state, active, project.dock.shown);
        focus(state, tx);
    }
}

/// Opens the panel at `index` of project `project`'s dock again, in its place, or closes it if
/// its plugin no longer has it.
fn reopen(state: &mut State, project: usize, index: usize) {
    let panel = |state: &State| {
        Some(
            state
                .workspace
                .projects
                .get(project)?
                .dock
                .panels
                .get(index)?
                .toggle
                .clone(),
        )
    };
    let Some(toggle) = panel(state) else {
        return;
    };
    let opened = open(state, &toggle, project).log_err("reopen a plugin's panel");
    let dock = &mut state.workspace.projects[project].dock;
    match opened {
        Some(mut opened) => {
            let old = &mut dock.panels[index];
            opened.selected = old.selected.take();
            opened.selected_at = old.selected_at;
            *old = opened;
        }
        None => dock.close(index),
    }
}

/// Asks the plugin, off the UI thread, to open a panel for project `project`, waking the window
/// with each view it pushes.
fn open(state: &State, toggle: &PanelToggle, project: usize) -> Result<OpenPanel> {
    let Some(project) = state.workspace.projects.get(project) else {
        bail!("No project to show {} for", toggle.title);
    };
    let plugins = state.fleet.plugins();
    let declared = plugins.iter().enumerate().find_map(|(index, plugin)| {
        let mut panels = panels_of(plugin);
        Some((index, panels.find(|panel| panel.is(toggle))?))
    });
    let Some((plugin, toggle)) = declared else {
        bail!(
            "The {} plugin no longer has {}",
            toggle.plugin,
            toggle.title
        );
    };
    let id = plugins::next_request_id();
    let request = Request {
        method: Method::Open,
        context: Context {
            project: Some(ProjectInfo {
                root: project.root.clone(),
                name: project.name.clone(),
            }),
            cwd: (project.active_tab()).and_then(|tab| tab.session.cwd()),
            ..context(state)
        },
        ..Request::new(id, toggle.contribution.clone())
    };
    let retarget = Retarget::new(state.window_waker());
    let opening = spawn_waking(Some(retarget.waker()), {
        let (shell, timeout) = (state.config.shell.clone(), plugins[plugin].timeout(None));
        let (plugins, notify) = (plugins.clone(), retarget.waker());
        move || plugins[plugin].open_panel(&shell, &request, timeout, move || notify())
    });
    Ok(OpenPanel {
        toggle,
        root: project.root.clone(),
        retarget,
        id,
        plugins,
        plugin,
        opening: Some(opening),
        feed: None,
        view: None,
        lines: Vec::new(),
        error: None,
        ended: None,
        selected: None,
        selected_at: 0,
        calls: Vec::new(),
    })
}

/// The panels `plugin` declares.
pub(crate) fn panels_of(plugin: &Plugin) -> impl Iterator<Item = PanelToggle> {
    plugin.manifest.panels.iter().map(|panel| PanelToggle {
        plugin: plugin.name().to_owned(),
        contribution: panel.id.clone(),
        title: panel.title.clone(),
    })
}

/// Opens again the panels that went stale, takes what the plugins told the panels, and runs the
/// effects their calls answered with.
pub(crate) fn poll_panels(state: &mut State, tx: &mut Tx) -> bool {
    let mut changed = reopen_stale(state);
    let mut effects = Vec::new();
    let active = state.workspace.active;
    for (index, project) in state.workspace.projects.iter_mut().enumerate() {
        let shown = project.dock.shown;
        for (at, panel) in project.dock.panels.iter_mut().enumerate() {
            changed |= panel.poll(&mut effects) && (index, at) == (active, shown);
        }
    }
    changed |= !effects.is_empty();
    run_effects(state, &effects, tx);
    changed
}

/// Opens again the panels of projects moved to another folder, and those kept by the plugins
/// from before a reload, whose processes end with them.
fn reopen_stale(state: &mut State) -> bool {
    let plugins = state.fleet.plugins();
    let mut stale = Vec::new();
    for (index, project) in state.workspace.projects.iter().enumerate() {
        // Backwards, as a panel that is gone moves those after it.
        for (at, panel) in project.dock.panels.iter().enumerate().rev() {
            if !Arc::ptr_eq(&panel.plugins, &plugins) || panel.root != project.root {
                stale.push((index, at));
            }
        }
    }
    for &(project, index) in &stale {
        reopen(state, project, index);
    }
    !stale.is_empty()
}

/// Does what pressing a row or button of the shown panel does: its effects, or an invoke of its
/// plugin with its `data`, off the UI thread.
fn activate(state: &mut State, enter: &Enter, data: Option<Value>, tx: &mut Tx) {
    let invoke = match enter {
        Enter::Effects(effects) => return run_effects(state, effects, tx),
        Enter::Invoke { invoke } => invoke.clone(),
    };
    let (context, shell) = (context(state), state.config.shell.clone());
    let Some(panel) = shown_mut(state) else {
        return;
    };
    let request = Request {
        data,
        panel: Some(panel.id),
        context,
        ..Request::new(plugins::next_request_id(), invoke)
    };
    let (plugins, plugin) = (panel.plugins.clone(), panel.plugin);
    panel
        .calls
        .push(spawn_waking(Some(panel.retarget.waker()), move || {
            let plugin = &plugins[plugin];
            plugins::invoke(
                &shell,
                plugin,
                &request,
                plugin.timeout(None),
                &Cancel::default(),
            )
        }));
}

/// Selects a row of the shown panel, and does what selecting it does. Whether that is anything.
fn select(state: &mut State, name: &RowName, tx: &mut Tx) -> bool {
    let Some(panel) = shown_mut(state) else {
        return false;
    };
    let Some((_, row)) = panel.find(name) else {
        return false;
    };
    let does = row.select.clone().map(|select| (select, row.data.clone()));
    panel.select(name);
    let Some((select, data)) = does else {
        return false;
    };
    activate(state, &select, data, tx);
    true
}

/// Presses a row of the shown panel.
fn press_row(state: &mut State, name: &RowName, tx: &mut Tx) {
    let row = shown(state).and_then(|panel| panel.find(name));
    if let Some((enter, data)) =
        row.and_then(|(_, row)| Some((row.enter.clone()?, row.data.clone())))
    {
        activate(state, &enter, data, tx);
    }
}

/// Selects the row before or after the selected one.
fn step(state: &mut State, back: bool, tx: &mut Tx) {
    if let Some(name) = shown(state).and_then(|panel| panel.next(back)) {
        tx.scroll_into_view(name.element());
        select(state, &name, tx);
    }
}

/// The keys the focused dock takes. The rest go on to the window's shortcuts, and no further, as
/// the terminal doesn't have the keys.
fn on_key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    // A pending confirmation takes ↵ and Esc wherever the keys are.
    if event.mods != Mods::default() || !state.confirms.is_empty() {
        return false;
    }
    match event.key {
        Key::Escape => tx.blur(),
        Key::Up | Key::Down => step(state, event.key == Key::Up, tx),
        Key::Enter => {
            if let Some(name) = shown(state).and_then(|panel| panel.selected.clone()) {
                press_row(state, &name, tx);
            }
        }
        _ => return false,
    }
    true
}

pub(crate) fn clamp_dock(width: f32) -> f32 {
    width.clamp(DOCK_WIDTHS.0, DOCK_WIDTHS.1)
}

/// The active project's dock, to the right of the terminals, if it has any panels.
pub(crate) fn dock(state: &State, cx: &Cx<State>, theme: &tok::Theme) -> Option<El> {
    let project = state.workspace.project()?;
    let panel = project.dock.shown()?;
    let (_, sidebar_width, _) = sidebar_metrics(state);
    let room = cx.window_size().0 - sidebar_width - TERMINALS_MIN_WIDTH;
    let width = state.dock_width.min(room).max(DOCK_WIDTHS.0);
    let view = panel.view.as_ref();
    let status = view
        .and_then(|view| view.status.clone())
        .or_else(|| (view.is_none() && panel.ended.is_none()).then(|| "Loading…".to_owned()));
    let status = status.map(|status| {
        note("panel-status").child(text(status).color(theme.text_secondary).truncate())
    });
    // A call that the plugin's end failed says the same as the end does.
    let error = (panel.error.clone())
        .filter(|_| panel.ended.is_none())
        .map(|error| note("panel-error").child(text(error).color(danger())));
    let ended = panel.ended.clone().map(|why| {
        note("panel-ended")
            .gap(6.0)
            .child(text(why).color(danger()))
            .child(
                row().child(small_button(theme, "panel-reopen", "Reopen").on_press(reopen_shown)),
            )
    });
    let row_theme = *theme;
    let list = col()
        .key("panel-lines")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            panel.lines.len(),
            LINE_HEIGHT,
            |state: &State, index| {
                let line = shown(state).and_then(|panel| panel.lines.get(index));
                line.map_or(Cow::Borrowed(""), |(_, key)| Cow::Borrowed(key))
            },
            move |state: &State, index| line(state, &row_theme, index).unwrap_or_else(el),
        );
    Some(
        col()
            .key(dock_key(&project.root))
            .w(width)
            .h_full()
            .min_h(0.0)
            .fill(theme.card.alpha(state.config.background_opacity))
            .focusable(true)
            // The title and the selected row show that it has the keys.
            .no_focus_ring()
            .on_key(on_key)
            .on_focus_within_change(|state: &mut State, focused, _: &mut Tx| {
                state.dock_focused = focused;
            })
            .child(header(state, theme, &project.dock))
            .children(status)
            .children(error)
            .children(ended)
            .child(
                col()
                    // Each panel scrolls on its own.
                    .key(format!("panel-body-{}", panel.id))
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .pb(PADDING)
                    .child(list),
            )
            .child(
                el().pin(Some(0.0), Some(0.0), None, Some(0.0))
                    .w(1.0)
                    .fill(theme.card_border),
            )
            .child(
                resize_grip("dock-resize", width, |state, width, dx| {
                    state.dock_width = clamp_dock(width - dx);
                })
                .pin(Some(0.0), Some(0.0), None, Some(0.0)),
            ),
    )
}

/// The shown panel's title, or with several panels a tab for each, and a button that closes it.
fn header(state: &State, theme: &tok::Theme, dock: &Dock) -> El {
    let titles: Vec<El> = match dock.panels.as_slice() {
        [panel] => vec![
            text(panel.toggle.title.clone())
                .color(if state.dock_focused {
                    theme.text
                } else {
                    theme.text_secondary
                })
                .truncate(),
        ],
        panels => (panels.iter().enumerate())
            .map(|(index, panel)| {
                let shown = index == dock.shown;
                let title = &panel.toggle.title;
                let tab = pill(theme, format!("panel-tab-{index}"), title, shown, None)
                    .max_w(TAB_MAX_WIDTH)
                    .on_press(move |state: &mut State, tx: &mut Tx| show(state, index, tx));
                if shown && !state.dock_focused {
                    tab.fill(theme.control_track)
                } else {
                    tab
                }
            })
            .collect(),
    };
    row()
        .key("dock-header")
        .window_drag()
        .w_full()
        .h(TAB_STRIP_HEIGHT)
        .pl(if dock.panels.len() > 1 { 8.0 } else { PADDING })
        .pr(8.0)
        .items_center()
        .gap(4.0)
        .children(titles)
        .child(el().grow(1.0))
        .child(
            small_button(theme, "panel-close", "×")
                .label("Close panel")
                .on_press(|state: &mut State, _: &mut Tx| close_shown(state)),
        )
}

/// Text above a panel's list.
fn note(key: &str) -> El {
    col().key(key.to_owned()).px(PADDING).pb(8.0)
}

fn small_button(theme: &tok::Theme, key: &str, label: &str) -> El {
    reactive(theme, el())
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .px(8.0)
        .py(2.0)
        .radius(4.0)
        .child(text(label.to_owned()).color(theme.text_secondary))
}

/// Line `index` of the shown panel's list: a section's title or one of its rows.
fn line(state: &State, theme: &tok::Theme, index: usize) -> Option<El> {
    let panel = shown(state)?;
    let sections = &panel.view.as_ref()?.sections;
    Some(match panel.lines.get(index)?.0 {
        Line::Title(index) => section_title(theme, index, sections.get(index)?),
        Line::Row(section, index) => {
            let section = sections.get(section)?;
            let shown = section.rows.get(index)?;
            let name = RowName::of(section, shown);
            let fill = match (panel.selected.as_ref() == Some(&name), state.dock_focused) {
                (true, true) => theme.control_off,
                (true, false) => theme.control_track,
                (false, _) => Color::TRANSPARENT,
            };
            row_line(theme, name, shown).fill(fill)
        }
    })
}

fn section_title(theme: &tok::Theme, index: usize, section: &PanelSection) -> El {
    let action = section.action.clone().map(|button| {
        let PanelButton { label, data, enter } = button;
        small_button(theme, &format!("panel-action-{index}"), &label).on_press(
            move |state: &mut State, tx: &mut Tx| activate(state, &enter, data.clone(), tx),
        )
    });
    row()
        .px(PADDING)
        .pt(10.0)
        .pb(4.0)
        .items_center()
        .child(
            text(section.title.clone())
                .color(theme.text_secondary)
                .truncate(),
        )
        .child(el().grow(1.0))
        .children(action)
}

fn row_line(theme: &tok::Theme, name: RowName, shown: &PanelRow) -> El {
    let badge = shown.badge.as_ref().map(|badge| {
        let badge = text(badge.text.clone()).color(tone_color(theme, badge.tone));
        match (&shown.select, &shown.enter) {
            // A click on the row only selects it, so its badge presses it.
            (Some(_), Some(_)) => {
                let name = name.clone();
                el().key(format!("{}-badge", name.element()))
                    .role("button")
                    .child(badge)
                    .on_press(move |state: &mut State, tx: &mut Tx| press_row(state, &name, tx))
            }
            _ => el().child(badge),
        }
        // So that the labels line up whichever letter a badge has.
        .min_w(14.0)
    });
    let detail =
        (shown.detail.clone()).map(|detail| text(detail).color(theme.text_secondary).truncate());
    let line = row()
        .role("button")
        .label(shown.label.clone())
        .pl(PADDING + f32::from(shown.depth) * PADDING)
        .pr(PADDING)
        .py(3.0)
        .gap(8.0)
        .items_center()
        .children(badge)
        .child(text(shown.label.clone()).color(theme.text).truncate())
        .children(detail);
    reactive(theme, line).on_press(move |state: &mut State, tx: &mut Tx| {
        if !select(state, &name, tx) {
            press_row(state, &name, tx);
        }
    })
}

fn tone_color(theme: &tok::Theme, tone: Tone) -> Color {
    match tone {
        Tone::Plain => theme.text_secondary,
        Tone::Added => success(),
        Tone::Changed => warning(),
        Tone::Removed => danger(),
        Tone::Conflict => rune::color::oklch(0.68, 0.2, 330.0),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use benches_core::test_support::stub_plugin;
    use rune::Runtime;

    use super::*;
    use crate::keymap::Command;
    use crate::plugins::{Here, ProjectFiles, panel_actions};
    use crate::test_support::*;
    use crate::workspace::{Project, Status};

    const MANIFEST: &str = r#"
name = "stub"
exec = "run"
mode = "persistent"

[[panel]]
id = "changes"
title = "Changes"

[[panel]]
id = "log"
title = "Log"
"#;

    /// Answers an `open` after pushing a view: for `changes`, rows `a` and `b` to pick, and `c`,
    /// which shows when selected and is staged when pressed; for `log`, 500 rows. Keeps each
    /// request in `opens`, `closes` or `invokes`, and removes row `b` for an invoke of `all`.
    const SCRIPT: &str = r#"many=$(i=0; while [ $i -lt 500 ]; do printf '{"key":"%s","label":"commit %s"},' $i $i; i=$((i+1)); done)
while read -r line; do
    id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
    case "$line" in
    *'"method":"open"'*)
        echo "$line" >> opens
        [ -e slow ] && sleep 0.5
        case "$line" in
        *'"contribution":"log"'*) rows="${many%,}" ;;
        *) rows='{"key":"a","label":"a.rs","data":"a","enter":{"invoke":"pick"}},{"key":"b","label":"b.rs","data":"b","enter":{"invoke":"pick"}},{"key":"c","label":"c.rs","badge":{"text":"M"},"data":"c","enter":{"invoke":"stage"},"select":{"invoke":"show"}}' ;;
        esac
        printf '{"panel":%s,"view":{"status":"main","sections":[{"id":"files","title":"Files","action":{"label":"All","enter":{"invoke":"all"}},"rows":[%s]}]}}\n' "$id" "$rows"
        printf '{"id":%s,"effects":[]}\n' "$id" ;;
    *'"method":"close"'*) echo "$line" >> closes ;;
    *'"contribution":"stage"'*)
        echo "$line" >> invokes
        printf '{"id":%s,"error":"index is locked"}\n' "$id" ;;
    *'"contribution":"all"'*)
        echo "$line" >> invokes
        panel=$(printf '%s' "$line" | sed 's/.*"panel":\([0-9]*\).*/\1/')
        printf '{"panel":%s,"patch":[{"op":"remove","section":"files","keys":["b"]}]}\n' "$panel"
        printf '{"id":%s,"effects":[]}\n' "$id" ;;
    *)
        echo "$line" >> invokes
        printf '{"id":%s,"effects":[]}\n' "$id" ;;
    esac
done"#;

    fn requests(dir: &tempfile::TempDir, file: &str) -> Vec<Request> {
        let text = std::fs::read_to_string(dir.path().join("stub").join(file)).unwrap_or_default();
        text.lines()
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

    fn toggle(contribution: &str, title: &str) -> PanelToggle {
        PanelToggle {
            plugin: "stub".to_owned(),
            contribution: contribution.to_owned(),
            title: title.to_owned(),
        }
    }

    fn stub_runtime() -> (tempfile::TempDir, Runtime<State>) {
        stub_in(workspace_runtime())
    }

    /// `runtime` with the stub plugin loaded.
    fn stub_in(runtime: Runtime<State>) -> (tempfile::TempDir, Runtime<State>) {
        let dir = stub_plugin(MANIFEST, SCRIPT);
        let (plugins, errors) = plugins::discover(&[dir.path().to_owned()], &[]);
        assert!(errors.is_empty(), "{errors:?}");
        runtime.state.fleet.set_plugins(plugins);
        (dir, runtime)
    }

    fn toggle_changes(runtime: &mut Runtime<State>) {
        runtime.update(|state, tx| toggle_panel(state, &toggle("changes", "Changes"), tx));
    }

    fn wait_for_row(runtime: &mut Runtime<State>, key: &str) {
        frame_until(runtime, "the panel's rows", |runtime| {
            runtime.find(&row_key(key)).is_some()
        });
    }

    /// The window with the first project's Changes panel open.
    fn open_runtime() -> (tempfile::TempDir, Runtime<State>) {
        let (dir, mut runtime) = stub_runtime();
        toggle_changes(&mut runtime);
        wait_for_row(&mut runtime, "c");
        (dir, runtime)
    }

    /// As `open_runtime`, with the Log panel open too, and shown.
    fn two_panels() -> (tempfile::TempDir, Runtime<State>) {
        let (dir, mut runtime) = open_runtime();
        runtime.update(|state, tx| toggle_panel(state, &toggle("log", "Log"), tx));
        wait_for_row(&mut runtime, "0");
        (dir, runtime)
    }

    /// The element key of the row with `key`.
    fn row_key(key: &str) -> String {
        let (section, key) = ("files".to_owned(), key.to_owned());
        RowName { section, key }.element()
    }

    fn press_key(runtime: &mut Runtime<State>, key: Key) {
        press(runtime, key, Mods::default());
    }

    fn shown_title(runtime: &Runtime<State>) -> Option<&str> {
        shown(&runtime.state).map(|panel| panel.toggle.title.as_str())
    }

    fn selected(runtime: &Runtime<State>) -> Option<&str> {
        let selected = shown(&runtime.state)?.selected.as_ref()?;
        Some(&selected.key)
    }

    fn dock_width(runtime: &Runtime<State>) -> Option<f32> {
        let root = &runtime.state.workspace.project()?.root;
        Some(runtime.presented(&dock_key(root))?.0[2])
    }

    #[test]
    fn a_panel_takes_the_keys_until_esc() {
        let (dir, mut runtime) = open_runtime();
        assert!(runtime.state.dock_focused);
        press_key(&mut runtime, Key::Down);
        press_key(&mut runtime, Key::Down);
        press_key(&mut runtime, Key::Enter);
        let invokes = wait_for_requests(&dir, "invokes", 1);
        assert_eq!(invokes[0].contribution, "pick");
        assert_eq!(invokes[0].data, Some(Value::from("b")));
        assert_eq!(invokes[0].panel, Some(requests(&dir, "opens")[0].id));
        press_key(&mut runtime, Key::Up);
        press_key(&mut runtime, Key::Up);
        assert_eq!(
            selected(&runtime),
            Some("a"),
            "the first row stays selected"
        );
        press_key(&mut runtime, Key::Escape);
        assert!(!runtime.state.dock_focused);
    }

    #[test]
    fn the_arrows_go_on_from_the_place_of_a_selected_row_that_went() {
        for (key, next) in [(Key::Down, "c"), (Key::Up, "a")] {
            let (_dir, mut runtime) = open_runtime();
            press_key(&mut runtime, Key::Down);
            press_key(&mut runtime, Key::Down);
            click(&mut runtime, "panel-action-0");
            frame_until(&mut runtime, "the row to go", |runtime| {
                runtime.find(&row_key("b")).is_none()
            });
            press_key(&mut runtime, key);
            assert_eq!(selected(&runtime), Some(next));
        }
    }

    #[test]
    fn keys_the_panel_does_not_take_are_the_windows_shortcuts() {
        let (_dir, mut runtime) = open_runtime();
        press_command(&mut runtime, Command::ToggleSidebar);
        assert!(runtime.state.sidebar_hidden);
        assert!(runtime.state.dock_focused);
    }

    #[test]
    fn the_terminal_shows_unfocused_while_the_panel_has_the_keys() {
        let (_dir, mut runtime) = open_runtime();
        runtime.state.workspace.set_window_focused(true);
        settle(&mut runtime);
        let focused = |runtime: &Runtime<State>| runtime.state.session().unwrap().focused();
        assert!(!focused(&runtime));
        press_key(&mut runtime, Key::Escape);
        settle(&mut runtime);
        assert!(focused(&runtime));
    }

    #[test]
    fn enter_presses_the_row_rather_than_start_an_exited_tab_again() {
        let (dir, mut runtime) = open_runtime();
        let project = &mut runtime.state.workspace.projects[0];
        project.tabs[project.active_tab].status = Status::Exited;
        press_key(&mut runtime, Key::Down);
        press_key(&mut runtime, Key::Enter);
        wait_for_requests(&dir, "invokes", 1);
        let tab = runtime.state.workspace.active_tab().unwrap();
        assert_eq!(tab.status, Status::Exited);
    }

    #[test]
    fn a_confirmation_takes_enter_and_esc_from_the_panel() {
        let (dir, mut runtime) = open_runtime();
        press_key(&mut runtime, Key::Down);
        let confirm = || crate::app::Confirm::Quit {
            running: Vec::new(),
        };
        for key in [Key::Escape, Key::Enter] {
            runtime.state.confirms.push(confirm());
            press_key(&mut runtime, key);
            assert!(runtime.state.confirms.is_empty());
        }
        assert!(runtime.state.dock_focused);
        assert!(requests(&dir, "invokes").is_empty());
    }

    #[test]
    fn clicking_the_terminal_takes_the_keys_from_the_panel() {
        let (_dir, mut runtime) = open_runtime();
        // Rune checks a live-only handler once the view has been still for a while.
        runtime.frame(1.0);
        click(&mut runtime, "terminal");
        settle(&mut runtime);
        assert!(!runtime.state.dock_focused);
        assert_eq!(runtime.live_only_warnings(), &[] as &[String]);
    }

    #[test]
    fn a_click_selects_and_presses_a_row_and_gives_the_panel_the_keys() {
        let (dir, mut runtime) = open_runtime();
        press_key(&mut runtime, Key::Escape);
        click(&mut runtime, &row_key("b"));
        assert!(runtime.state.dock_focused);
        assert_eq!(selected(&runtime), Some("b"));
        assert_eq!(
            wait_for_requests(&dir, "invokes", 1)[0].contribution,
            "pick"
        );
        click(&mut runtime, "panel-action-0");
        assert_eq!(wait_for_requests(&dir, "invokes", 2)[1].contribution, "all");
    }

    #[test]
    fn a_row_with_a_select_runs_it_as_it_is_selected_and_its_badge_presses_it() {
        let (dir, mut runtime) = open_runtime();
        click(&mut runtime, &row_key("b"));
        wait_for_requests(&dir, "invokes", 1);
        press_key(&mut runtime, Key::Down);
        press_key(&mut runtime, Key::Down);
        let invokes = wait_for_requests(&dir, "invokes", 2);
        assert_eq!(invokes[1].contribution, "show");
        assert_eq!(invokes[1].data, Some(Value::from("c")));
        click(&mut runtime, &format!("{}-badge", row_key("c")));
        let invokes = wait_for_requests(&dir, "invokes", 3);
        assert_eq!(invokes.len(), 3, "the badge only presses");
        assert_eq!(invokes[2].contribution, "stage");
        frame_until(&mut runtime, "the plugin's error", |runtime| {
            runtime.find("panel-error").is_some()
        });
        click(&mut runtime, &row_key("a"));
        frame_until(&mut runtime, "the error to go", |runtime| {
            runtime.find("panel-error").is_none()
        });
    }

    #[test]
    fn the_focus_command_goes_through_the_panels_then_back_to_the_terminal() {
        let (_dir, mut runtime) = two_panels();
        press_key(&mut runtime, Key::Escape);
        for (title, focused) in [
            ("Changes", true),
            ("Log", true),
            ("Log", false),
            ("Changes", true),
        ] {
            press_command(&mut runtime, Command::FocusPanel);
            runtime.frame(1.0);
            let at = (shown_title(&runtime), runtime.state.dock_focused);
            assert_eq!(at, (Some(title), focused));
        }
    }

    #[test]
    fn the_focus_command_does_nothing_without_panels() {
        let mut runtime = workspace_runtime();
        press_command(&mut runtime, Command::FocusPanel);
        assert!(!runtime.state.dock_focused);
        assert_eq!(dock_width(&runtime), None);
    }

    #[test]
    fn several_panels_show_one_at_a_time_under_tabs() {
        let (dir, mut runtime) = open_runtime();
        assert!(runtime.find("panel-tab-0").is_none(), "one needs no tabs");
        runtime.update(|state, tx| toggle_panel(state, &toggle("log", "Log"), tx));
        wait_for_row(&mut runtime, "0");
        assert_eq!(shown_title(&runtime), Some("Log"));
        click(&mut runtime, "panel-tab-0");
        assert_eq!(shown_title(&runtime), Some("Changes"));
        runtime.update(|state, tx| toggle_panel(state, &toggle("log", "Log"), tx));
        assert_eq!(shown_title(&runtime), Some("Log"), "a hidden one shows");
        assert_eq!(requests(&dir, "opens").len(), 2, "without opening again");
        runtime.update(|state, tx| toggle_panel(state, &toggle("log", "Log"), tx));
        settle(&mut runtime);
        assert_eq!(shown_title(&runtime), Some("Changes"), "a shown one closes");
        assert!(runtime.find("panel-tab-0").is_none());
        click(&mut runtime, "panel-close");
        settle(&mut runtime);
        assert_eq!(dock_width(&runtime), None);
        assert!(!runtime.state.dock_focused);
        assert_eq!(wait_for_requests(&dir, "closes", 2).len(), 2);
    }

    #[test]
    fn a_long_list_builds_only_what_shows_and_scrolls_to_the_selection() {
        let (_dir, mut runtime) = two_panels();
        assert!(runtime.find(&row_key("499")).is_none());
        press_key(&mut runtime, Key::Up);
        settle(&mut runtime);
        assert_eq!(selected(&runtime), Some("499"), "↑ starts at the end");
        let (_, y) = runtime.find(&row_key("499")).unwrap();
        assert!((0.0..640.0).contains(&y), "{y}");
        assert!(runtime.find(&row_key("0")).is_none());
    }

    #[test]
    fn dragging_the_docks_edge_resizes_it_within_bounds() {
        let (_dir, mut runtime) = stub_in(runtime_sized(workspace_state(), (2000.0, 640.0)));
        toggle_changes(&mut runtime);
        settle(&mut runtime);
        assert_eq!(dock_width(&runtime), Some(DOCK_WIDTH));
        let mut drag = |by: f32| {
            let (x, y) = runtime.find("dock-resize").unwrap();
            runtime.pointer_down(x, y);
            runtime.pointer_move(x + by / 2.0, y);
            runtime.pointer_move(x + by, y);
            runtime.pointer_up(x + by, y);
            settle(&mut runtime);
            dock_width(&runtime).unwrap()
        };
        let wider = drag(-100.0);
        assert!((wider - DOCK_WIDTH - 100.0).abs() < 4.0, "{wider}");
        assert_eq!(drag(1000.0), 240.0);
        assert_eq!(drag(-1700.0), 1200.0);
    }

    #[test]
    fn a_narrow_window_narrows_the_dock_but_keeps_its_width() {
        let (_dir, mut runtime) = open_runtime();
        runtime.update(|state, _| state.dock_width = 600.0);
        settle(&mut runtime);
        let room = 960.0 - runtime.state.sidebar_width - TERMINALS_MIN_WIDTH;
        assert_eq!(dock_width(&runtime), Some(room));
        assert_eq!(runtime.state.dock_width, 600.0);
    }

    #[test]
    fn each_project_keeps_its_own_panels_and_selecting_one_gives_its_terminal_the_keys() {
        let (dir, mut runtime) = open_runtime();
        runtime.state.workspace.select_project(1);
        settle(&mut runtime);
        assert_eq!(dock_width(&runtime), None);
        toggle_changes(&mut runtime);
        wait_for_row(&mut runtime, "a");
        assert!(runtime.state.dock_focused);
        runtime.state.workspace.select_project(0);
        settle(&mut runtime);
        assert!(runtime.find(&row_key("a")).is_some());
        assert!(!runtime.state.dock_focused);
        let opens = requests(&dir, "opens");
        let roots: Vec<_> = (opens.iter())
            .map(|open| open.context.project.as_ref().unwrap().root.clone())
            .collect();
        let projects = &runtime.state.workspace.projects;
        assert_eq!(roots, [projects[0].root.clone(), projects[1].root.clone()]);
    }

    #[test]
    fn a_panel_opens_again_for_its_projects_new_folder() {
        let (dir, mut runtime) = open_runtime();
        runtime.state.workspace.change_root("/dev/moved".into());
        runtime.frame(1.0);
        let opens = wait_for_requests(&dir, "opens", 2);
        let project = opens[1].context.project.as_ref().unwrap();
        assert_eq!(project.root, Path::new("/dev/moved"));
        let closes = wait_for_requests(&dir, "closes", 1);
        assert_eq!(closes[0].panel, Some(opens[0].id));
    }

    #[test]
    fn panels_move_with_their_project_and_join_those_of_one_for_the_same_folder() {
        let (dir, mut runtime) = two_panels();
        let project = runtime.state.workspace.take_project(0).unwrap();
        let root = project.root.clone();
        let mut second = second_window(&runtime.state.fleet, 1);
        second
            .state
            .workspace
            .add_project(Project::new(root, Vec::new()));
        toggle_changes(&mut second);
        wait_for_requests(&dir, "opens", 3);
        runtime.state.fleet.send(1, project);
        frame_until(&mut second, "the tabs of both panels", |second| {
            second.find("panel-tab-1").is_some()
        });
        assert!(second.find("panel-tab-2").is_none());
        assert_eq!(wait_for_requests(&dir, "closes", 1).len(), 1);
        assert_eq!(requests(&dir, "opens").len(), 3, "none opened again");
    }

    #[test]
    fn a_panel_closed_before_it_opened_still_closes() {
        let (dir, mut runtime) = stub_runtime();
        std::fs::write(dir.path().join("stub/slow"), "").unwrap();
        toggle_changes(&mut runtime);
        toggle_changes(&mut runtime);
        assert_eq!(dock_width(&runtime), None);
        let closes = wait_for_requests(&dir, "closes", 1);
        assert_eq!(closes[0].panel, Some(requests(&dir, "opens")[0].id));
    }

    #[test]
    fn a_panel_says_its_plugin_stopped_and_reopens() {
        let (dir, mut runtime) = open_runtime();
        press_key(&mut runtime, Key::Down);
        runtime.state.fleet.plugins()[0].shutdown();
        frame_until(&mut runtime, "the stop notice", |runtime| {
            runtime.find("panel-reopen").is_some()
        });
        runtime.update(|state, _| shown_mut(state).unwrap().error = Some("stopped".to_owned()));
        runtime.frame(2.0);
        assert!(runtime.find("panel-error").is_none(), "it says why once");
        click(&mut runtime, "panel-reopen");
        frame_until(&mut runtime, "the panel's rows again", |runtime| {
            runtime.find(&row_key("a")).is_some() && runtime.find("panel-reopen").is_none()
        });
        assert_eq!(requests(&dir, "opens").len(), 2);
        assert_eq!(selected(&runtime), Some("a"));
        assert!(runtime.state.dock_focused);
    }

    #[test]
    fn a_reload_opens_panels_again_and_closes_those_no_longer_declared() {
        let (dir, mut runtime) = two_panels();
        let (only_changes, _) = MANIFEST.rsplit_once("[[panel]]").unwrap();
        std::fs::write(dir.path().join("stub/plugin.toml"), only_changes).unwrap();
        let (reloaded, _) = plugins::discover(&[dir.path().to_owned()], &[]);
        runtime.state.fleet.set_plugins(reloaded);
        frame_until(&mut runtime, "the panel to open again", |runtime| {
            requests(&dir, "opens").len() == 3 && runtime.find(&row_key("a")).is_some()
        });
        assert_eq!(shown_title(&runtime), Some("Changes"));
        assert!(runtime.find("panel-tab-0").is_none());
    }

    #[test]
    fn the_command_centre_offers_a_toggle_for_each_panel_that_applies() {
        let manifest =
            MANIFEST.replace("title = \"Log\"", "title = \"Log\"\nfiles = [\"nothing\"]");
        let dir = stub_plugin(&manifest, SCRIPT);
        let (plugins, _) = plugins::discover(&[dir.path().to_owned()], &[]);
        let state = workspace_state();
        let here = Here {
            workspace: &state.workspace,
            torn_off: false,
            files: &ProjectFiles::default(),
        };
        let labels: Vec<_> = (panel_actions(&plugins, here).iter())
            .map(|action| action.label(Path::new("/")))
            .collect();
        assert_eq!(labels, ["Toggle Changes"]);
    }
}
