//! Opening, showing and closing the panels in a project's dock.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use benches_core::LogErr;
use benches_core::plugins;
use benches_core::session::Retarget;
use benches_model::dock::{OpenPanel, PanelToggle, panels_of};
use benches_model::state::State;
use benches_model::work::spawn_waking;
use benches_plugin::{Context, Method, ProjectInfo, Request};
use rune::Tx;

use crate::plugins::context;

/// The dock's element key, which Rune focuses to give it the keys. Each project has its own, so
/// that selecting another gives the keys to its terminal.
pub(crate) fn dock_key(root: &Path) -> String {
    format!("dock-{}", root.display())
}

pub(crate) fn shown(state: &State) -> Option<&OpenPanel> {
    state.workspace.project()?.dock.shown()
}

pub(crate) fn shown_mut(state: &mut State) -> Option<&mut OpenPanel> {
    state.workspace.project_mut()?.dock.shown_mut()
}

fn focus(state: &State, tx: &mut Tx) {
    if let Some(project) = state.workspace.project() {
        tx.focus(dock_key(&project.root), false);
    }
}

/// Shows the panel at `index` of the active project's dock, with the keys.
pub(crate) fn show(state: &mut State, index: usize, tx: &mut Tx) {
    if let Some(project) = state.workspace.project_mut()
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
    let Some(project) = state.workspace.project() else {
        let error = anyhow!("No project to show {} for", toggle.title);
        return state.palette.show_error(&error);
    };
    let dock = &project.dock;
    match dock.position(toggle) {
        Some(index) if index == dock.shown => close_shown(state),
        Some(index) => show(state, index, tx),
        None => {
            let info = ProjectInfo {
                name: project.name.clone(),
                root: project.root.clone(),
            };
            let cwd = project.active_tab().and_then(|tab| tab.session.cwd());
            match open(state, toggle, info, cwd) {
                Ok(panel) => {
                    let index = state.workspace.project().map_or(0, |p| p.dock.panels.len());
                    if let Some(project) = state.workspace.project_mut() {
                        project.dock.panels.push(panel);
                    }
                    show(state, index, tx);
                }
                Err(error) => state.palette.show_error(&error),
            }
        }
    }
}

pub(crate) fn close_shown(state: &mut State) {
    if let Some(project) = state.workspace.project_mut() {
        project.dock.close(project.dock.shown);
    }
}

/// Opens the shown panel again, as after its plugin ended.
pub(crate) fn reopen_shown(state: &mut State, tx: &mut Tx) {
    let active = state.workspace.active;
    if let Some(project) = state.workspace.project() {
        reopen(state, active, project.dock.shown);
        focus(state, tx);
    }
}

/// Opens the panel at `index` of project `project`'s dock again, in its place, or closes it if
/// its plugin no longer has it.
fn reopen(state: &mut State, project: usize, index: usize) {
    let Some(owner) = state.workspace.projects.get(project) else {
        return;
    };
    let Some(old) = owner.dock.panels.get(index) else {
        return;
    };
    let info = ProjectInfo {
        name: owner.name.clone(),
        root: owner.root.clone(),
    };
    let cwd = owner.active_tab().and_then(|tab| tab.session.cwd());
    let opened = open(state, &old.toggle, info, cwd).log_err("reopen a plugin's panel");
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

/// Asks the plugin, off the UI thread, to open a panel for `project`, waking the window
/// with each view it pushes.
fn open(
    state: &State,
    toggle: &PanelToggle,
    info: ProjectInfo,
    cwd: Option<PathBuf>,
) -> Result<OpenPanel> {
    let plugins = state.fleet.plugins.plugins();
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
    let root = info.root.clone();
    let id = plugins::next_request_id();
    let request = Request {
        method: Method::Open,
        context: Context {
            project: Some(info),
            cwd,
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
        root,
        retarget,
        id,
        plugins,
        plugin,
        opening: Some(opening),
        feed: None,
        view: None,
        lines: Vec::new(),
        lines_version: 0,
        error: None,
        ended: None,
        selected: None,
        selected_at: 0,
        calls: Vec::new(),
    })
}

/// Opens again the panels of projects moved to another folder, and those kept by the plugins
/// from before a reload, whose processes end with them.
pub(crate) fn reopen_stale(state: &mut State) -> bool {
    let plugins = state.fleet.plugins.plugins();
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
