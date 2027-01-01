//! A project's plugin panels and what their plugins sent for them, which `panel` draws.

use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use anyhow::Result;
use benches_core::plugins::{PanelFeed, Plugin};
use benches_core::session::Retarget;
use benches_plugin::{Answer, Effect, PanelRow, PanelSection, PanelView, Response};
use rune::Waker;

use crate::work::try_answer;

pub const DOCK_WIDTH: f32 = 320.0;
pub const DOCK_WIDTHS: (f32, f32) = (240.0, 1200.0);

/// A panel a plugin declares, which its command toggles.
#[derive(Clone, Debug, PartialEq)]
pub struct PanelToggle {
    pub plugin: String,
    pub contribution: String,
    pub title: String,
}

impl PanelToggle {
    /// Whether `other` is the same panel, whose title a reload may have changed.
    pub fn is(&self, other: &Self) -> bool {
        (&self.plugin, &self.contribution) == (&other.plugin, &other.contribution)
    }
}

/// A project's open panels, one of which shows.
#[derive(Default)]
pub struct Dock {
    panels: Vec<OpenPanel>,
    /// Always a panel's index, unless there are none.
    shown: usize,
}

impl Dock {
    pub fn panels(&self) -> &[OpenPanel] {
        &self.panels
    }

    /// The shown panel's index, unless there are none.
    pub fn shown_index(&self) -> usize {
        self.shown
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.panels.is_empty()
    }

    pub fn shown(&self) -> Option<&OpenPanel> {
        self.panels.get(self.shown)
    }

    /// The element of the shown panel's tab, which only several panels have.
    pub fn shown_tab(&self) -> Option<String> {
        (self.panels.len() > 1).then(|| tab_key(self.shown))
    }

    pub fn shown_mut(&mut self) -> Option<&mut OpenPanel> {
        self.panels.get_mut(self.shown)
    }

    pub fn position(&self, toggle: &PanelToggle) -> Option<usize> {
        self.panels.iter().position(|panel| panel.toggle.is(toggle))
    }

    /// Shows the panel at `index`, and answers whether there is one.
    pub fn show(&mut self, index: usize) -> bool {
        let exists = index < self.panels.len();
        if exists {
            self.shown = index;
        }
        exists
    }

    /// Adds `panel` after the others and shows it.
    pub fn add(&mut self, panel: OpenPanel) {
        self.shown = self.panels.len();
        self.panels.push(panel);
    }

    /// Puts `panel` in place of the one at `index`, whose selected row it takes over.
    pub fn replace(&mut self, index: usize, mut panel: OpenPanel) {
        if let Some(old) = self.panels.get_mut(index) {
            panel.selected = old.selected.take();
            panel.selected_at = old.selected_at;
            *old = panel;
        }
    }

    /// Polls every panel, and answers whether the one that shows looks different.
    pub fn poll(&mut self, effects: &mut Vec<Effect>) -> bool {
        let mut changed = false;
        for (index, panel) in self.panels.iter_mut().enumerate() {
            changed |= panel.poll(effects) && index == self.shown;
        }
        changed
    }

    pub fn close(&mut self, index: usize) {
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

pub struct OpenPanel {
    pub toggle: PanelToggle,
    /// The folder the panel was opened for, so it opens again when its project moves.
    pub root: PathBuf,
    /// Wakes the window showing the panel, which changes when its project moves to another.
    pub retarget: Retarget,
    /// The `open` request's id, which names the panel to its plugin.
    pub id: u64,
    /// The plugins as loaded when the panel opened, which it is closed through.
    pub plugins: Arc<Vec<Plugin>>,
    /// The panel's plugin, by its index in `plugins`.
    pub plugin: usize,
    /// The plugin's answer to the `open`, until it comes.
    pub opening: Option<Opening>,
    pub feed: Option<PanelFeed>,
    pub view: Option<PanelView>,
    /// The view's section titles and rows in order, each with its element key, which the panel
    /// lays out only near the visible part of.
    pub lines: Vec<(Line, String)>,
    /// Changes with `lines`, so that Rune only compares every row's key when it does.
    pub lines_version: u64,
    /// Why the last update or call failed.
    pub error: Option<String>,
    /// Why the panel can't go on until it opens again.
    pub ended: Option<String>,
    pub selected: Option<RowName>,
    /// Where the selected row is in its section, or was before it went, which the arrows go on
    /// from.
    pub selected_at: usize,
    /// What each row's or button's invoke answers with, once it does.
    pub calls: Vec<mpsc::Receiver<Result<Response>>>,
}

/// What a row is known by, which holds across views as its place doesn't.
#[derive(Clone, Debug, PartialEq)]
pub struct RowName {
    /// The section's id.
    pub section: String,
    pub key: String,
}

impl RowName {
    pub fn of(section: &PanelSection, row: &PanelRow) -> Self {
        Self {
            section: section.id.clone(),
            key: row.key.clone(),
        }
    }

    /// The row's element key. The length keeps apart names that would join up the same.
    pub fn element(&self) -> String {
        let Self { section, key } = self;
        format!("panel-row-{}-{section}-{key}", section.len())
    }
}

/// A line of a panel's list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Line {
    /// The title of the section at this index.
    Title(usize),
    /// A section's row, by their indices.
    Row(usize, usize),
}

impl OpenPanel {
    /// The row `name` names, and where it is in its section.
    pub fn find(&self, name: &RowName) -> Option<(usize, &PanelRow)> {
        let mut sections = self.view.as_ref()?.sections.iter();
        let section = sections.find(|section| section.id == name.section)?;
        let mut rows = section.rows.iter().enumerate();
        rows.find(|(_, row)| row.key == name.key)
    }

    /// The row before or after the selected one, or after the place it went from, and the last or
    /// first without one.
    pub fn next(&self, back: bool) -> Option<RowName> {
        let sections = self.view.iter().flat_map(|view| &view.sections);
        let rows: Vec<_> = sections
            .flat_map(|section| section.rows.iter().map(move |row| (section, row)))
            .collect();
        let last = rows.len().checked_sub(1)?;
        let place = self.selected.as_ref().and_then(|name| {
            let is_in = |(section, _): &(&PanelSection, &PanelRow)| section.id == name.section;
            let start = rows.iter().position(is_in)?;
            let count = rows.iter().copied().filter(is_in).count();
            Some((name, start + self.selected_at.min(count)))
        });
        let next = match place {
            None if back => last,
            None => 0,
            Some((_, at)) if back => at.checked_sub(1)?,
            Some((name, at)) if self.find(name).is_some() => at + 1,
            // The row after one that went is in its place.
            Some((_, at)) => at.min(last),
        };
        rows.get(next)
            .map(|(section, row)| RowName::of(section, row))
    }

    /// Takes what the plugin answered and pushed, adding the effects it asked for to `effects`.
    /// Whether the panel looks different.
    fn poll(&mut self, effects: &mut Vec<Effect>) -> bool {
        let mut changed = false;
        if let Some(answer) = self.opening.as_ref().and_then(try_answer) {
            self.opening = None;
            changed = true;
            match answer {
                Ok((feed, response)) => {
                    self.feed = Some(feed);
                    self.answered(Ok(response), effects);
                }
                Err(error) => self.ended = Some(format!("It didn't open: {error:#}")),
            }
        }
        if let Some(feed) = &mut self.feed {
            let change = feed.update(&mut self.view);
            if change.changed {
                self.lines = lines(self.view.as_ref());
                self.lines_version += 1;
                let found = self.selected.as_ref().and_then(|name| self.find(name));
                if let Some((at, _)) = found {
                    self.selected_at = at;
                }
                self.error = None;
            }
            changed |= change.changed || change.error.is_some() || change.ended.is_some();
            self.error = change.error.or(self.error.take());
            if let Some(why) = change.ended {
                self.ended = Some(format!("It stopped: {why}"));
            }
        }
        for call in std::mem::take(&mut self.calls) {
            match try_answer(&call) {
                None => self.calls.push(call),
                Some(answer) => {
                    changed = true;
                    self.answered(answer, effects);
                }
            }
        }
        changed
    }

    fn answered(&mut self, response: Result<Response>, effects: &mut Vec<Effect>) {
        self.error = match response.map(|response| response.answer) {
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

pub fn tab_key(index: usize) -> String {
    format!("panel-tab-{index}")
}

/// The panels `plugin` declares.
pub fn panels_of(plugin: &Plugin) -> impl Iterator<Item = PanelToggle> {
    plugin.manifest.panels.iter().map(|panel| PanelToggle {
        plugin: plugin.name().to_owned(),
        contribution: panel.id.clone(),
        title: panel.title.clone(),
    })
}

pub fn clamp_dock(width: f32) -> f32 {
    width.clamp(DOCK_WIDTHS.0, DOCK_WIDTHS.1)
}
