//! What the command centre's rows do, and how what is typed matches them.

use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::time::Duration;

use benches_core::history;
use benches_core::plugins::Plugin;
use benches_plugin::{Effect, Filter, RowIcon, Subject};
use rune::Icon;
use serde_json::Value;

use crate::dock::PanelToggle;
use crate::jump;
use crate::keymap::Command;
use crate::row_icons::{command_icon, icon_of};

/// A call to a plugin, which a row makes on Enter.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PluginCall {
    pub(crate) plugin: String,
    /// The contribution the plugin is invoked with.
    pub(crate) contribution: String,
    pub(crate) label: String,
    /// The contribution's icon, which the rows it answers with take unless they set their own.
    pub(crate) icon: Option<RowIcon>,
    pub(crate) arg: Option<String>,
    pub(crate) subject: Option<Subject>,
    /// A page row's `data`, echoed back.
    pub(crate) data: Option<Value>,
    /// Shown while the call runs, which keeps the command centre busy. Without it, a page
    /// shows `loading` until the plugin answers.
    pub(crate) busy: Option<String>,
    pub(crate) loading: Option<String>,
    pub(crate) timeout: Duration,
}

impl PluginCall {
    /// Whether `self` and `other` invoke the same contribution of the same plugin.
    pub(crate) fn same_contribution(&self, other: &Self) -> bool {
        self.plugin == other.plugin && self.contribution == other.contribution
    }

    /// A call to `contribution`, run as a contribution with these settings asks.
    pub(crate) fn new(
        plugin: &Plugin,
        contribution: &str,
        label: String,
        busy: &Option<String>,
        loading: &Option<String>,
        timeout: Option<&str>,
    ) -> Self {
        Self {
            plugin: plugin.name().to_owned(),
            contribution: contribution.to_owned(),
            label,
            icon: None,
            arg: None,
            subject: None,
            data: None,
            busy: busy.clone(),
            loading: loading.clone(),
            timeout: plugin.timeout(timeout),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Action {
    Command(Command),
    Jump(PathBuf),
    /// Moves the selected tab to the project for the folder.
    MoveTab(PathBuf),
    MoveProject(PathBuf),
    SwitchProject(usize, String),
    SwitchTab(usize, usize, String),
    RestartTray(usize, String),
    StopTray(usize, String),
    Run(String),
    Tray(String),
    Plugin(PluginCall),
    /// Shows a plugin's panel, or closes it if it shows.
    Panel(PanelToggle),
    /// Runs a plugin's effects.
    Effects {
        label: String,
        icon: Option<RowIcon>,
        effects: Vec<Effect>,
    },
    /// Runs the effects of a plugin prefix's row without the plugin.
    Prefix {
        label: String,
        icon: Option<RowIcon>,
        effects: Vec<Effect>,
    },
    /// A row a dynamic prefix's plugin answered with, paired with the `{arg}` it matched.
    PrefixRow(Box<PageRow>, String),
}

impl Action {
    /// Whether ⌘↵ does something on this row, where `palette_rows` was asked for its rows.
    pub(crate) fn takes_command_enter(&self) -> bool {
        matches!(
            self,
            Action::Tray(_) | Action::Jump(_) | Action::MoveProject(_)
        ) || matches!(self, Action::PrefixRow(row, _) if row.alternative.is_some())
    }

    /// The byte length of the primary label before any dimmed detail.
    pub(crate) fn label_len(&self, shown: &str) -> usize {
        match self {
            Action::PrefixRow(row, _) => row.label.len(),
            _ => shown.len(),
        }
    }

    /// The characters of this row's `label` that `text` matched, for highlighting.
    pub(crate) fn matched(&self, label: &str, text: &str) -> Vec<usize> {
        match (self, Query::of(text)) {
            (Action::PrefixRow(_, arg), _) => {
                fuzzy_match(label, arg).map_or_else(Vec::new, |found| found.positions)
            }
            // These repeat the query, so a match says nothing.
            (
                Action::Run(_)
                | Action::Tray(_)
                | Action::Plugin(PluginCall { arg: Some(_), .. })
                | Action::Prefix { .. },
                _,
            )
            | (_, Query::Shell(_)) => Vec::new(),
            (_, Query::Open(query) | Query::Move(query) | Query::Search(query)) => {
                fuzzy_match(label, query.trim()).map_or_else(Vec::new, |found| found.positions)
            }
        }
    }

    pub(crate) fn label(&self, working_directory: &Path) -> String {
        match self {
            Action::Command(command) => command.label().to_owned(),
            Action::Jump(root) => format!(
                "Open project {}",
                jump::relative_to(root, working_directory)
            ),
            Action::MoveTab(root) => {
                format!("Move tab to {}", jump::relative_to(root, working_directory))
            }
            Action::MoveProject(root) => format!(
                "Move project to {}",
                jump::relative_to(root, working_directory)
            ),
            Action::SwitchProject(_, name) => format!("Switch to project {name}"),
            Action::SwitchTab(_, _, name) => format!("Switch to tab {name}"),
            Action::RestartTray(_, title) => format!("Restart {title}"),
            Action::StopTray(_, title) => format!("Stop {title}"),
            Action::Run(command) => format!("Run “{}” in a new tab", history::flattened(command)),
            Action::Tray(command) => {
                format!("Run “{}” in the tray", history::flattened(command))
            }
            Action::Plugin(call) => call.label.clone(),
            Action::Panel(toggle) => format!("Toggle {}", toggle.title),
            Action::Effects { label, .. } | Action::Prefix { label, .. } => label.clone(),
            Action::PrefixRow(row, _) => row.shown(),
        }
    }

    pub(crate) fn icon(&self) -> &'static Icon {
        icon_of(match self {
            Action::Command(command) => return command_icon(*command),
            Action::MoveTab(_) | Action::MoveProject(_) => {
                return command_icon(Command::ChangeFolder);
            }
            Action::Jump(_) => RowIcon::Folder,
            Action::SwitchProject(..) => RowIcon::Project,
            Action::SwitchTab(..) => RowIcon::Tab,
            Action::RestartTray(..) | Action::StopTray(..) | Action::Tray(_) => RowIcon::Drawer,
            Action::Run(_) => RowIcon::Terminal,
            Action::Plugin(PluginCall { icon, .. })
            | Action::Effects { icon, .. }
            | Action::Prefix { icon, .. } => icon.unwrap_or(RowIcon::Plugin),
            Action::Panel(_) => RowIcon::Plugin,
            Action::PrefixRow(row, _) => return row.action.icon(),
        })
    }
}

/// What ⌘↵ does on a row, offered beside Enter.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RowAction {
    /// Shown after ⌘↵ below the selected row.
    pub(crate) hint: String,
    pub(crate) action: Action,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PageRow {
    pub(crate) label: String,
    /// Shown dimmed after `label`.
    pub(crate) detail: Option<String>,
    /// Words that match typing without being shown, such as a full path. A row matching only
    /// these ranks below every row matching what it shows.
    pub(crate) keywords: Vec<String>,
    pub(crate) action: Action,
    pub(crate) alternative: Option<RowAction>,
}

impl PageRow {
    pub(crate) fn shown(&self) -> String {
        match &self.detail {
            Some(detail) => format!("{}  {detail}", self.label),
            None => self.label.clone(),
        }
    }
}

/// A page row the query matches.
pub(crate) struct VisibleRow<'a> {
    pub(crate) row: &'a PageRow,
    pub(crate) shown: String,
    /// The matched characters' indices in the lowercased `shown`, for highlighting.
    pub(crate) positions: Vec<usize>,
}

/// The rows matching `query` on what they show, best first, then those matching only a keyword.
/// An empty query keeps every row in order.
pub(crate) fn rank_page<'a>(rows: &'a [PageRow], query: &str) -> Vec<VisibleRow<'a>> {
    let mut ranked: Vec<(bool, u32, VisibleRow)> = rows
        .iter()
        .filter_map(|row| {
            let shown = row.shown();
            let (keyword_only, score, positions) = match fuzzy_match(&shown, query) {
                Some(found) => (false, found.score, found.positions),
                None => {
                    let keywords = row.keywords.iter();
                    let matches = keywords.filter_map(|keyword| fuzzy_match(keyword, query));
                    (true, matches.map(|found| found.score).max()?, Vec::new())
                }
            };
            let visible = VisibleRow {
                row,
                shown,
                positions,
            };
            Some((keyword_only, score, visible))
        })
        .collect();
    ranked.sort_by_key(|(keyword_only, score, _)| (*keyword_only, Reverse(*score)));
    ranked.into_iter().map(|(_, _, visible)| visible).collect()
}

/// The rows a plugin's `query` answered with, and who filters them.
pub(crate) struct QueryRows {
    pub(crate) rows: Vec<PageRow>,
    pub(crate) filter: Filter,
}

/// What the command centre's query asks for.
pub(crate) enum Query<'a> {
    /// The command after a leading `!`, which every row runs. A trailing space stays, as it
    /// narrows the suggestions.
    Shell(&'a str),
    /// The folder after a leading `j `, which every row opens as a project.
    Open(&'a str),
    /// The folder after a leading `m `, which every row moves the tab or project to.
    Move(&'a str),
    Search(&'a str),
}

impl<'a> Query<'a> {
    pub(crate) fn of(text: &'a str) -> Self {
        let text = text.trim_start();
        if let Some(command) = text.strip_prefix('!') {
            Query::Shell(command.trim_start())
        } else if let Some(folder) = text.strip_prefix("j ") {
            Query::Open(folder.trim())
        } else if let Some(folder) = text.strip_prefix("m ") {
            Query::Move(folder.trim())
        } else {
            Query::Search(text)
        }
    }

    /// What to find folders for.
    pub(crate) fn folder(&self) -> Option<&'a str> {
        match self {
            Query::Shell(_) => None,
            Query::Open(query) | Query::Move(query) | Query::Search(query) => {
                Some(query.trim()).filter(|query| !query.is_empty())
            }
        }
    }
}

/// How well a command label matches a query. Only the query's letters in order are required.
pub(crate) struct Match {
    pub(crate) score: u32,
    /// A contiguous substring starting a word, so safe to rank above `Run`.
    pub(crate) strong: bool,
    /// The matched characters' indices in the label, for highlighting.
    pub(crate) positions: Vec<usize>,
}

pub(crate) fn fuzzy_match(label: &str, query: &str) -> Option<Match> {
    let label: Vec<char> = label.to_lowercase().chars().collect();
    let query: Vec<char> = query.to_lowercase().chars().collect();
    let starts_word = |index: usize| index == 0 || !label[index - 1].is_alphanumeric();
    let found: Vec<usize> = (0..label.len())
        .filter(|&start| label[start..].starts_with(&query))
        .collect();
    if let Some(&start) = found
        .iter()
        .find(|&&start| starts_word(start))
        .or(found.first())
    {
        let prefix = if start == 0 { 200 } else { 0 };
        let word = if starts_word(start) { 100 } else { 0 };
        return Some(Match {
            score: (1000_u32 + prefix + word).saturating_sub(start as u32),
            strong: starts_word(start),
            positions: (start..start + query.len()).collect(),
        });
    }
    let mut starts = (0..label.len()).filter(|&index| starts_word(index));
    let initials: Option<Vec<usize>> = query
        .iter()
        .map(|wanted| starts.find(|&index| label[index] == *wanted))
        .collect();
    if let Some(positions) = initials {
        return Some(Match {
            score: 500,
            strong: false,
            positions,
        });
    }
    let mut score = 0;
    let mut next = 0;
    let mut positions = Vec::with_capacity(query.len());
    for wanted in &query {
        let index = (next..label.len()).find(|&index| label[index] == *wanted)?;
        score += 1;
        if positions
            .last()
            .is_some_and(|&previous| previous + 1 == index)
        {
            score += 3;
        }
        if starts_word(index) {
            score += 2;
        }
        positions.push(index);
        next = index + 1;
    }
    Some(Match {
        score,
        strong: false,
        positions,
    })
}
