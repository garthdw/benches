use std::cmp::Reverse;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, TryRecvError};
use std::time::Duration;

use anyhow::anyhow;
use rune::color::Color;
use rune::tok;
use rune::{
    El, Icon, Key, KeyEvent, Mods, PointerPress, Span, TextEdit, Tx, WakeKey, Waker, col, el, icon,
    row, spacer, text, text_input,
};

use crate::app::{
    State, merge_project, move_active_tab, open_project, open_tab, open_tray, run_command,
    tray_action,
};
use crate::jump;
use crate::keymap::{
    COMMANDS, Command, chord_hint, field_shortcut, is_plugin_command, plugin_command_hint,
};
use crate::panel::{PanelToggle, toggle_panel};
use crate::plugins::{self, Here, PluginCall, ProjectFiles, QueryRows};
use crate::row_icons::{command_icon, icon_of};
use crate::view::{danger, keycap, pill_spans};
use crate::workspace::{Status, Workspace};
use benches_core::LogErr;
use benches_core::config::Config;
use benches_core::history;
use benches_core::plugins::Plugin;
use benches_core::process::Cancel;
use benches_plugin::{Effect, Filter, RowIcon, Subject};

const PALETTE_WIDTH: f32 = 520.0;
const ROW_ICON_SIZE: f32 = 16.0;
const PALETTE_TOP: f32 = 96.0;
/// Waits for typing to pause, as a lookup starts a login shell.
const LOOKUP_DEBOUNCE: Duration = Duration::from_millis(250);
const FOLDER_LOOKUP: WakeKey = WakeKey::new(1);
const PREFIX_LOOKUP: WakeKey = WakeKey::new(2);
const PAGE_LOOKUP: WakeKey = WakeKey::new(3);
const LOADING_ANIMATION: WakeKey = WakeKey::new(5);
const LOADING_FRAME: Duration = Duration::from_millis(16);
const LOADING_PERIOD_SECS: f64 = 1.4;
const LOADING_BAR_WIDTH: f32 = 140.0;
const LOADING_BAR_HEIGHT: f32 = 2.0;
/// What a page that loads no rows says.
const NOTHING_FOUND: &str = "Nothing found";
const HISTORY_ROWS: usize = 8;
const PALETTE_PADDING: f32 = 8.0;
const INPUT_PADDING_X: f32 = 10.0;
const INPUT_PADDING_Y: f32 = 6.0;
const INPUT_WIDTH: f32 = PALETTE_WIDTH - 2.0 * PALETTE_PADDING;
const INPUT_TEXT_WIDTH: f32 = INPUT_WIDTH - 2.0 * INPUT_PADDING_X;

#[derive(Default)]
pub(crate) struct Palette {
    pub(crate) edit: TextEdit,
    pub(crate) open: bool,
    pub(crate) selected: usize,
    /// The query `selected` was chosen for.
    selected_query: String,
    /// The folders the jump command and providers found for the query.
    pub(crate) folders: Lookup<String, Vec<PathBuf>>,
    /// The rows a dynamic prefix's plugin answered with, for its call.
    pub(crate) prefix: Lookup<PluginCall, QueryRows>,
    files: ProjectFiles,
    pub(crate) page: Option<Page>,
    pub(crate) busy: Option<Busy>,
    /// Why the last action failed, shown in the command centre until the next edit.
    pub(crate) error: Option<String>,
    /// The login shell's history, newest first, suggested for `!` commands.
    pub(crate) history: Vec<String>,
    history_stamp: history::Stamp,
    history_pending: Option<mpsc::Receiver<Option<history::Loaded>>>,
    /// When the current in-flight palette lookup started, and the latest frame timestamp, for the
    /// phasing bottom border.
    loading_since: Option<f64>,
    loading_now: f64,
}

impl Palette {
    /// Ends the action that keeps it busy, whose answer would otherwise still run.
    pub(crate) fn close(&mut self) {
        self.open = false;
        self.busy = None;
    }

    pub(crate) fn is_loading(&self) -> bool {
        self.open
            && (self.folders.pending.is_some()
                || self.prefix.due.is_some()
                || self.prefix.pending.is_some()
                || self.busy.is_some()
                || self.page.as_ref().is_some_and(|page| {
                    page.pending.is_some()
                        || page.lookup.due.is_some()
                        || page.lookup.pending.is_some()
                }))
    }

    fn loading_offset(&self) -> Option<f32> {
        let since = self.loading_since?;
        let elapsed = (self.loading_now - since).max(0.0);
        let phase = 0.5 - 0.5 * (elapsed * std::f64::consts::TAU / LOADING_PERIOD_SECS).cos();
        Some((phase as f32) * (INPUT_WIDTH - LOADING_BAR_WIDTH))
    }
}

/// What the command centre's query asks for.
enum Query<'a> {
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
    fn of(text: &'a str) -> Self {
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
    fn folder(&self) -> Option<&'a str> {
        match self {
            Query::Shell(_) => None,
            Query::Open(query) | Query::Move(query) | Query::Search(query) => {
                Some(query.trim()).filter(|query| !query.is_empty())
            }
        }
    }
}

pub(crate) struct Rows {
    pub(crate) actions: Vec<Action>,
    /// For a `!` command, the input's text completed with the newest history entry it starts,
    /// as fish suggests it.
    ghost: Option<String>,
}

/// Something found for a query off the UI thread, such as the jump command's folder for the
/// command centre's text.
pub(crate) struct Lookup<K, T> {
    /// What is looked up, if anything.
    pub(crate) query: Option<K>,
    /// When to start the lookup, once typing pauses.
    due: Option<f64>,
    pending: Option<mpsc::Receiver<Option<T>>>,
    cancel: Cancel,
    pub(crate) found: Option<T>,
}

impl<K, T> Default for Lookup<K, T> {
    fn default() -> Self {
        Self {
            query: None,
            due: None,
            pending: None,
            cancel: Cancel::default(),
            found: None,
        }
    }
}

impl<K: PartialEq + Clone, T> Lookup<K, T> {
    /// Follows `query`, cancelling the lookup a change supersedes, and calls `start` once typing
    /// pauses to begin looking it up off the UI thread. `wake` is this lookup's own, so each
    /// keystroke moves the pause's wake instead of adding one. The lookup may answer more than
    /// once, as it learns more, until it drops its sender, and the latest answer is `found`.
    /// Returns whether `found` changed.
    fn poll(
        &mut self,
        query: Option<K>,
        now: f64,
        wake: WakeKey,
        tx: &mut Tx,
        start: impl FnOnce(K, Cancel) -> mpsc::Receiver<Option<T>>,
    ) -> bool {
        let mut changed = false;
        if query != self.query {
            changed = self.found.take().is_some();
            self.pending = None;
            self.cancel.cancel().log_err("cancel lookup");
            self.due = if query.is_some() {
                tx.wake_after_key(wake, LOOKUP_DEBOUNCE);
                Some(now + LOOKUP_DEBOUNCE.as_secs_f64())
            } else {
                tx.cancel_wake(wake);
                None
            };
            self.query = query;
        }
        if self.due.is_some_and(|due| now >= due)
            && let Some(query) = self.query.clone()
        {
            self.due = None;
            self.cancel = Cancel::default();
            self.pending = Some(start(query, self.cancel.clone()));
        }
        while let Some(pending) = &self.pending {
            match pending.try_recv() {
                Ok(found) => {
                    self.found = found;
                    changed = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => self.pending = None,
            }
        }
        changed
    }

    /// Takes `query` as looked up already, by what holds its answer.
    fn looked_up(&mut self, query: K) {
        self.query = Some(query);
    }

    fn clear(&mut self) {
        self.query = None;
        self.due = None;
        self.pending = None;
        self.cancel.cancel().log_err("cancel lookup");
        self.found = None;
    }
}

/// What work off the UI thread answers the command centre with.
pub(crate) enum Outcome {
    /// Closes the command centre and runs this.
    Run(Action),
    /// Shows these as a page, which, with `requery`, asks that call's plugin for the rows
    /// matching what is typed instead of filtering them itself.
    Rows {
        rows: Vec<PageRow>,
        requery: Option<PluginCall>,
    },
}

pub(crate) type Answer = mpsc::Receiver<anyhow::Result<Outcome>>;

/// Ends the work it was handed to once whatever holds it goes, as the answer then has nowhere
/// to go.
#[derive(Default)]
pub(crate) struct CancelOnDrop(pub(crate) Cancel);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel().log_err("cancel running action");
    }
}

/// A long-running action off the UI thread, which keeps the command centre open until it
/// answers.
pub(crate) struct Busy {
    pub(crate) label: String,
    /// Typed into a page should the action answer with rows.
    filter: String,
    result: Answer,
    _cancel: CancelOnDrop,
}

/// A list the command centre shows in place of its rows, filtered by the input, such as the
/// rows a plugin answers with.
pub(crate) struct Page {
    /// Shown until `pending` answers.
    pub(crate) loading: String,
    pub(crate) pending: Option<Answer>,
    pub(crate) rows: Vec<PageRow>,
    /// The call whose plugin filters the rows, asked again with what is typed.
    pub(crate) requery: Option<PluginCall>,
    /// The rows the plugin answers for the text typed.
    pub(crate) lookup: Lookup<String, QueryRows>,
    pub(crate) _cancel: CancelOnDrop,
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
    fn shown(&self) -> String {
        match &self.detail {
            Some(detail) => format!("{}  {detail}", self.label),
            None => self.label.clone(),
        }
    }
}

/// A page row the query matches.
pub(crate) struct VisibleRow<'a> {
    pub(crate) row: &'a PageRow,
    shown: String,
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

impl Page {
    /// A page with its rows already, unless `pending` is set.
    pub(crate) fn loaded(rows: Vec<PageRow>) -> Self {
        Self {
            loading: String::new(),
            pending: None,
            rows,
            requery: None,
            lookup: Lookup::default(),
            _cancel: CancelOnDrop::default(),
        }
    }

    /// The rows to show for `query`: those it matches, best first, unless the plugin filters
    /// them, which keeps its order.
    fn visible(&self, query: &str) -> Vec<VisibleRow<'_>> {
        if self.requery.is_none() {
            return rank_page(&self.rows, query);
        }
        let visible = self.rows.iter().map(|row| {
            let shown = row.shown();
            let positions =
                fuzzy_match(&shown, query).map_or_else(Vec::new, |found| found.positions);
            VisibleRow {
                row,
                shown,
                positions,
            }
        });
        visible.collect()
    }
}

/// What ⌘↵ does on a row, offered beside Enter.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RowAction {
    /// Shown after ⌘↵ below the selected row.
    pub(crate) hint: String,
    pub(crate) action: Action,
}

impl State {
    pub(crate) fn visible_rows(&self) -> Vec<VisibleRow<'_>> {
        self.palette
            .page
            .as_ref()
            .map_or_else(Vec::new, |page| page.visible(self.palette.edit.text.trim()))
    }

    /// The folders found for what is typed.
    pub(crate) fn found_folders(&self) -> Vec<&Path> {
        let folders = &self.palette.folders;
        let query = Query::of(&self.palette.edit.text).folder();
        (folders.found.iter().flatten())
            .filter(|_| query.is_some() && folders.query.as_deref() == query)
            .map(PathBuf::as_path)
            .collect()
    }

    pub(crate) fn here(&self) -> Here<'_> {
        Here {
            workspace: &self.workspace,
            torn_off: self.is_torn_off(),
            files: &self.palette.files,
        }
    }

    /// `command` makes rows do what ⌘↵ would: run rows run in the tray, and rows that move the
    /// tab move the project.
    pub(crate) fn palette_rows(&self, command: bool) -> Rows {
        let Rows { actions, ghost } = match Query::of(&self.palette.edit.text) {
            Query::Shell(typed) => self.shell_rows(typed),
            Query::Open(_) => Rows {
                actions: (self.found_folders().into_iter())
                    .map(|folder| Action::Jump(folder.to_owned()))
                    .collect(),
                ghost: None,
            },
            Query::Move(_) => Rows {
                actions: self.move_rows(),
                ghost: None,
            },
            Query::Search(query) => Rows {
                actions: palette_actions(
                    query,
                    (self.palette.prefix.query.as_ref()).zip(self.palette.prefix.found.as_ref()),
                    &self.found_folders(),
                    self.here(),
                    &self.config,
                    &self.fleet.plugins(),
                ),
                ghost: None,
            },
        };
        let actions = actions
            .into_iter()
            .map(|action| match action {
                Action::Run(line) if command => Action::Tray(line),
                Action::MoveTab(root) if command => Action::MoveProject(root),
                action => action,
            })
            .collect();
        Rows { actions, ghost }
    }

    /// The found folders that the tab can move to, or the project where it's the only one.
    fn move_rows(&self) -> Vec<Action> {
        let Some(project) = self.workspace.project() else {
            return Vec::new();
        };
        (self.found_folders().into_iter())
            .filter(|folder| *folder != project.root)
            .map(|folder| match project.tabs.len() {
                0 | 1 => Action::MoveProject(folder.to_owned()),
                _ => Action::MoveTab(folder.to_owned()),
            })
            .collect()
    }

    /// Why a `j ` or `m ` query has no rows, once that is known.
    fn folder_note(&self) -> Option<&'static str> {
        let query = Query::of(&self.palette.edit.text);
        let (Query::Open(folder) | Query::Move(folder)) = query else {
            return None;
        };
        let moves = matches!(query, Query::Move(_));
        let folders = &self.palette.folders;
        if moves && self.workspace.project().is_none() {
            Some("No project is open to move")
        } else if folder.is_empty() {
            Some(if moves {
                "Type the name of a folder to move to"
            } else {
                "Type the name of a folder to open"
            })
        } else if folders.query.as_deref() == Some(folder)
            && folders.found.is_some()
            && folders.pending.is_none()
            && self.palette_rows(false).actions.is_empty()
        {
            Some(if moves {
                "No other folder found"
            } else {
                "No folder found"
            })
        } else {
            None
        }
    }

    /// The typed `!` command, then the history entries containing it, as run rows.
    fn shell_rows(&self, typed: &str) -> Rows {
        let command = typed.trim_end();
        let history = &self.palette.history;
        let prefixed = history.iter().filter(|entry| entry.starts_with(typed));
        let contained = history
            .iter()
            .filter(|entry| !entry.starts_with(typed) && entry.contains(typed));
        let mut suggested = prefixed
            .chain(contained)
            .map(String::as_str)
            .filter(|entry| *entry != command)
            .peekable();
        let edit = &self.palette.edit;
        // The suggestion follows neither a composition nor the input scrolling sideways.
        let ghost = suggested
            .peek()
            .filter(|_| !typed.is_empty() && !edit.is_composing())
            .and_then(|entry| history::single_line(entry))
            .and_then(|line| Some(format!("{}{}", edit.text, line.strip_prefix(typed)?)))
            .filter(|line| {
                line.len() > edit.text.len()
                    && rune::text::advance(line, tok::type_::BODY) <= INPUT_TEXT_WIDTH
            });
        let actions = (!command.is_empty())
            .then_some(command)
            .into_iter()
            .chain(suggested.take(HISTORY_ROWS))
            .map(|command| Action::Run(command.to_owned()))
            .collect();
        Rows { actions, ghost }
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
    fn takes_command_enter(&self) -> bool {
        matches!(
            self,
            Action::Tray(_) | Action::Jump(_) | Action::MoveProject(_)
        ) || matches!(self, Action::PrefixRow(row, _) if row.alternative.is_some())
    }

    /// The byte length of the primary label before any dimmed detail.
    fn label_len(&self, shown: &str) -> usize {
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

    /// A plugin's row action on this row's subject, or a dynamic prefix row's `alt`.
    fn row_action(&self, plugins: &[Plugin]) -> Option<RowAction> {
        match self {
            Action::Jump(root) => {
                plugins::row_action(plugins, &Subject::Folder { path: root.clone() })
            }
            Action::PrefixRow(row, _) => row.alternative.clone(),
            _ => None,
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

fn letters_in_order(label: &str, query: &str) -> bool {
    let label = label.to_lowercase();
    let mut letters = label.chars();
    query
        .to_lowercase()
        .chars()
        .all(|wanted| letters.any(|letter| letter == wanted))
}

/// How well a command label matches a query. Only the query's letters in order are required.
struct Match {
    score: u32,
    /// A contiguous substring starting a word, so safe to rank above `Run`.
    strong: bool,
    /// The matched characters' indices in the label, for highlighting.
    positions: Vec<usize>,
}

fn fuzzy_match(label: &str, query: &str) -> Option<Match> {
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

/// Open projects and tabs whose names contain the query's letters in order, as switch actions
/// paired with their names. A found folder's project is left out, as that folder's action opens
/// it.
fn switch_actions(query: &str, folders: &[&Path], workspace: &Workspace) -> Vec<(String, Action)> {
    let mut found = Vec::new();
    for (index, project) in workspace.projects.iter().enumerate() {
        if !folders.contains(&project.root.as_path()) {
            found.push((
                project.name.clone(),
                Action::SwitchProject(index, project.name.clone()),
            ));
        }
        for (tab_index, tab) in project.tabs.iter().enumerate() {
            let name = format!("{} ({})", tab.label(), project.name);
            found.push((
                tab.label().to_owned(),
                Action::SwitchTab(index, tab_index, name),
            ));
        }
    }
    found.retain(|(name, _)| letters_in_order(name, query));
    found
}

/// The folders found for the query first, such as the jump command's, unless a command label or
/// project or tab name equals the query, which goes just above them. Then the commands strongly
/// matching the query, best first, then running the query, so Enter on a typed command always
/// runs it. Below those come the commands matching only loosely, then the open projects and tabs
/// matching the query, exact names first, then the active project's tray restarts and stops.
/// Plugin prefixes the query starts with, such as worktrunk's `wt`, put their rows first, or for
/// a dynamic prefix, the rows its plugin `answered` its call with.
/// Everything but the fixed actions appears only once something is typed.
pub(crate) fn palette_actions(
    query: &str,
    answered: Option<(&PluginCall, &QueryRows)>,
    folders: &[&Path],
    here: Here,
    config: &Config,
    plugins: &[Plugin],
) -> Vec<Action> {
    let Here {
        workspace,
        torn_off,
        ..
    } = here;
    let mut actions = plugins::prefix_actions(query.trim_start(), answered, plugins, here);
    let query = query.trim();
    let needle = query.to_lowercase();
    let folder_actions = || folders.iter().map(|root| Action::Jump(root.to_path_buf()));
    if query.is_empty() {
        actions.extend(
            COMMANDS
                .iter()
                .filter(|spec| spec.default && (spec.enabled)(workspace, config, torn_off))
                .map(|spec| Action::Command(spec.command)),
        );
        actions.extend(folder_actions());
        return actions;
    }
    let built_in = COMMANDS
        .iter()
        .filter(|spec| (spec.enabled)(workspace, config, torn_off))
        .map(|spec| (spec.label.to_owned(), Action::Command(spec.command)));
    let from_plugins = plugins::command_actions(plugins, here)
        .into_iter()
        .map(|(_, action)| action)
        .chain(plugins::panel_actions(plugins, here))
        .map(|action| (action.label(&config.working_directory), action));
    let mut matched: Vec<(String, Action, Match)> = built_in
        .chain(from_plugins)
        .filter_map(|(label, action)| {
            let found = fuzzy_match(&label, query)?;
            Some((label, action, found))
        })
        .collect();
    matched.sort_by_key(|(_, _, found)| Reverse(found.score));
    let (strong, weak): (Vec<_>, Vec<_>) =
        matched.into_iter().partition(|(_, _, found)| found.strong);
    let command = |(_, action, _): (String, Action, Match)| action;
    let (exact_switches, partial_switches): (Vec<_>, Vec<_>) =
        switch_actions(&needle, folders, workspace)
            .into_iter()
            .partition(|(name, _)| name.to_lowercase() == needle);
    // With folders found, exact matches go just above them and everything else below.
    let (exact_commands, strong) = if folders.is_empty() {
        (Vec::new(), strong)
    } else {
        strong
            .into_iter()
            .partition(|(label, _, _)| label.to_lowercase() == needle)
    };
    let (leading_switches, exact_switches) = if folders.is_empty() {
        (Vec::new(), exact_switches)
    } else {
        (exact_switches, Vec::new())
    };
    actions.extend(exact_commands.into_iter().map(command));
    actions.extend(leading_switches.into_iter().map(|(_, action)| action));
    actions.extend(folder_actions());
    actions.extend(strong.into_iter().map(command));
    actions.push(Action::Run(query.to_owned()));
    actions.extend(weak.into_iter().map(command));
    actions.extend(
        exact_switches
            .into_iter()
            .chain(partial_switches)
            .map(|(_, action)| action),
    );
    let tray = workspace.project().map_or(&[][..], |project| &project.tray);
    for (index, tab) in tray.iter().enumerate() {
        let restart = Action::RestartTray(index, tab.label().to_owned());
        let stop = Action::StopTray(index, tab.label().to_owned());
        let stoppable = tab.status == Status::Running;
        actions.extend(
            [Some(restart), stoppable.then_some(stop)]
                .into_iter()
                .flatten()
                .filter(|action| {
                    letters_in_order(&action.label(&config.working_directory), &needle)
                }),
        );
    }
    actions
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

/// Runs `work` off the UI thread, then wakes the window to take its answer, or to find the
/// channel closed should `work` panic.
pub(crate) fn spawn_waking<T: Send + 'static>(
    waker: Option<Waker>,
    work: impl FnOnce() -> T + Send + 'static,
) -> mpsc::Receiver<T> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        // Nothing `work` held is used after a panic, which the panic hook has already logged.
        let wanted = match catch_unwind(AssertUnwindSafe(work)) {
            Ok(answer) => sender.send(answer).is_ok(),
            Err(_) => {
                drop(sender);
                true
            }
        };
        if wanted && let Some(waker) = waker {
            waker();
        }
    });
    receiver
}

/// The answer of a `spawn_waking` worker, once it has come, or an error if the worker died
/// without one.
pub(crate) fn try_answer<T>(
    pending: &mpsc::Receiver<anyhow::Result<T>>,
) -> Option<anyhow::Result<T>> {
    match pending.try_recv() {
        Ok(answer) => Some(answer),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(Err(anyhow!("Benches hit an internal error"))),
    }
}

pub(crate) fn poll_history(state: &mut State) -> bool {
    let palette = &mut state.palette;
    let Some(pending) = &palette.history_pending else {
        return false;
    };
    let found = match pending.try_recv() {
        Err(TryRecvError::Empty) => return false,
        found => found.ok().flatten(),
    };
    palette.history_pending = None;
    let Some((stamp, found)) = found else {
        return false;
    };
    palette.history_stamp = stamp;
    palette.history = found;
    // The rows change under the selection, so it goes back to the top one rather than pointing
    // at a different command.
    palette.selected = 0;
    true
}

/// Keeps the command centre busy with `label` until `result` answers, which closing it cancels.
/// Rows it answers with open as a page filtered by `filter`.
pub(crate) fn start_busy(
    state: &mut State,
    label: String,
    filter: &str,
    result: Answer,
    cancel: Cancel,
) {
    state.palette.busy = Some(Busy {
        label,
        filter: filter.to_owned(),
        result,
        _cancel: CancelOnDrop(cancel),
    });
    state.palette.open = true;
    state.palette.error = None;
}

pub(crate) fn poll_busy(state: &mut State, tx: &mut Tx) -> bool {
    let Some(result) = state
        .palette
        .busy
        .as_ref()
        .and_then(|busy| try_answer(&busy.result))
    else {
        return false;
    };
    let busy = state.palette.busy.take();
    if let (Some(busy), Ok(Outcome::Rows { .. })) = (busy, &result) {
        let page = Page::loaded(Vec::new());
        open_page(state, page, &busy.filter, tx);
    }
    take_outcome(state, result, tx);
    true
}

/// Runs what work off the UI thread answered, or shows its rows or why it failed.
fn take_outcome(state: &mut State, result: anyhow::Result<Outcome>, tx: &mut Tx) {
    match result {
        Ok(Outcome::Run(action)) => close_and_run(state, &action, tx),
        Ok(Outcome::Rows { rows, requery }) => fill_page(state, rows, requery),
        Err(error) => show_error(state, &error),
    }
}

pub(crate) fn show_error(state: &mut State, error: &anyhow::Error) {
    state.palette.open = true;
    state.palette.error = Some(format!("{error:#}"));
}

/// Shows `page` in place of the command centre's rows, with `filter` typed.
pub(crate) fn open_page(state: &mut State, page: Page, filter: &str, tx: &mut Tx) {
    state.palette.page = Some(page);
    state.palette.open = true;
    state.palette.edit = TextEdit::new(filter);
    state.palette.selected = 0;
    state.palette.selected_query = filter.to_owned();
    state.palette.error = None;
    tx.focus("palette-input", false);
}

fn run_palette(state: &mut State, index: usize, tray: bool, tx: &mut Tx) {
    let actions = state.palette_rows(tray).actions;
    let Some(action) = actions.get(index.min(actions.len().saturating_sub(1))) else {
        return;
    };
    match action.row_action(&state.fleet.plugins()) {
        Some(row_action) if tray => close_and_run(state, &row_action.action, tx),
        _ if tray && !action.takes_command_enter() => {}
        _ => close_and_run(state, action, tx),
    }
}

fn close_and_run(state: &mut State, action: &Action, tx: &mut Tx) {
    state.palette.close();
    run_action(state, action, tx);
}

/// Runs the plugin command that `[keys]` names `id`, or answers that it isn't offered here.
pub(crate) fn run_plugin_command(state: &mut State, id: &str, tx: &mut Tx) -> bool {
    state.palette.files.forget();
    let plugins = state.fleet.plugins();
    let offered = plugins::command_actions(&plugins, state.here());
    let Some((_, action)) = offered.into_iter().find(|(offered, _)| offered == id) else {
        return false;
    };
    run_action(state, &action, tx);
    true
}

/// The plugin commands offered here that `[keys]` gives a shortcut, each with it.
fn plugin_hints(state: &State, plugins: &[Plugin]) -> Vec<(Action, String)> {
    if !state.config.keys.keys().any(|id| is_plugin_command(id)) {
        return Vec::new();
    }
    (plugins::command_actions(plugins, state.here()).into_iter())
        .filter_map(|(id, action)| Some((action, plugin_command_hint(&state.config, &id)?)))
        .collect()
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
            plugins::run_effects(state, effects, tx)
        }
        Action::PrefixRow(row, _) => run_action(state, &row.action, tx),
    }
}

pub(crate) fn poll_page(state: &mut State, tx: &mut Tx) -> bool {
    if !state.palette.open {
        state.palette.page = None;
        return false;
    }
    let Some(page) = &mut state.palette.page else {
        return false;
    };
    let Some(answer) = page.pending.as_ref().and_then(try_answer) else {
        return false;
    };
    page.pending = None;
    take_outcome(state, answer, tx);
    true
}

/// Gives the page its rows, or says it found none, and with `requery`, has that call's plugin
/// filter them from now on.
fn fill_page(state: &mut State, rows: Vec<PageRow>, requery: Option<PluginCall>) {
    let typed = state.palette.edit.text.trim().to_owned();
    let Some(page) = &mut state.palette.page else {
        return;
    };
    if requery.is_some() {
        // These rows already answer what is typed.
        page.lookup.looked_up(typed);
    }
    page.requery = requery;
    state.palette.set_page_rows(rows);
}

impl Palette {
    fn set_page_rows(&mut self, rows: Vec<PageRow>) {
        let Some(page) = &mut self.page else { return };
        if rows.is_empty() {
            self.error = Some(NOTHING_FOUND.to_owned());
        }
        page.rows = rows;
    }
}

/// Asks the plugin filtering a page for the rows matching what is typed, once typing pauses.
pub(crate) fn poll_page_query(state: &mut State, now: f64, tx: &mut Tx) -> bool {
    let Some(page) = &mut state.palette.page else {
        return false;
    };
    let Some(call) = page.requery.clone() else {
        return false;
    };
    let mut lookup = std::mem::take(&mut page.lookup);
    let query = Some(state.palette.edit.text.trim().to_owned());
    let changed = lookup.poll(query, now, PAGE_LOOKUP, tx, |query, cancel| {
        plugins::query_rows(state, &call, query, &cancel)
    });
    let found = lookup.found.take();
    let Some(page) = &mut state.palette.page else {
        return changed;
    };
    page.lookup = lookup;
    if let Some(found) = found {
        state.palette.set_page_rows(found.rows);
        state.palette.selected = 0;
    }
    changed
}

/// Asks the plugin of a dynamic prefix the command centre's query starts with for rows, once
/// typing pauses.
pub(crate) fn poll_prefix(state: &mut State, now: f64, tx: &mut Tx) -> bool {
    let call = match Query::of(&state.palette.edit.text) {
        Query::Search(query) if state.palette.open && state.palette.page.is_none() => {
            let plugins = state.fleet.plugins();
            plugins::dynamic_prefix(query, &plugins, state.here())
        }
        _ => None,
    };
    let mut lookup = std::mem::take(&mut state.palette.prefix);
    // Once a dynamic prefix answers with host-side filtering, further typing filters its rows
    // locally without asking the plugin again.
    let call = match (&call, &lookup.query, &lookup.found) {
        (Some(next), Some(cached), Some(found))
            if found.filter == Filter::Host && next.same_contribution(cached) =>
        {
            Some(cached.clone())
        }
        _ => call,
    };
    let changed = lookup.poll(call, now, PREFIX_LOOKUP, tx, |call, cancel| {
        let arg = call.arg.clone().unwrap_or_default();
        plugins::query_rows(state, &call, arg, &cancel)
    });
    state.palette.prefix = lookup;
    changed
}

/// Whether the key was one of the list's; typing edits the palette's input, which filters it.
fn page_key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    let last = state.visible_rows().len().saturating_sub(1);
    match event.key {
        Key::Escape => state.palette.close(),
        Key::Up => state.palette.selected = state.palette.selected.min(last).saturating_sub(1),
        Key::Down => state.palette.selected = (state.palette.selected + 1).min(last),
        Key::Enter => {
            open_page_row(state, state.palette.selected.min(last), event.mods.cmd, tx);
        }
        _ => return false,
    }
    true
}

fn open_page_row(state: &mut State, index: usize, alternative: bool, tx: &mut Tx) {
    let rows = state.visible_rows();
    let Some(row) = rows.get(index).map(|visible| visible.row) else {
        return;
    };
    let action = match &row.alternative {
        Some(row_action) if alternative => row_action.action.clone(),
        _ => row.action.clone(),
    };
    close_and_run(state, &action, tx);
}

fn palette_key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    // A key's own modifiers win should `on_modifiers` miss a change, which would leave every
    // run row in the tray.
    state.command_held = event.mods.cmd;
    if matches!(event.key, Key::Modifier { .. }) {
        return false;
    }
    if state.palette.busy.is_some() {
        if event.key == Key::Escape {
            state.palette.close();
        }
        return true;
    }
    if field_shortcut(state, event, tx) {
        return true;
    }
    if state.palette.page.is_some() {
        return page_key(state, event, tx);
    }
    let rows = state.palette_rows(event.mods.cmd);
    let last = rows.actions.len().saturating_sub(1);
    match (&event.key, Query::of(&state.palette.edit.text)) {
        (Key::Escape, _) => state.palette.close(),
        (Key::Up, _) => state.palette.selected = state.palette.selected.min(last).saturating_sub(1),
        (Key::Down, _) => state.palette.selected = (state.palette.selected + 1).min(last),
        (Key::Tab | Key::Right, Query::Shell(_))
            if event.mods == Mods::default()
                && state.palette.edit.range()
                    == (state.palette.edit.text.len(), state.palette.edit.text.len())
                && let Some(line) = rows.ghost.as_deref() =>
        {
            state
                .palette
                .edit
                .insert(&line[state.palette.edit.text.len()..]);
            state.palette.error = None;
        }
        (Key::Enter, _) => run_palette(state, state.palette.selected, event.mods.cmd, tx),
        _ => {
            // A poll after the edit lands starts the jump lookup's debounce.
            tx.wake_after(Duration::ZERO);
            state.palette.error = None;
            return false;
        }
    }
    true
}

/// An edit reorders the rows, so the selection goes back to the top one, except on a page while
/// the selected row still matches. Checked after the edit lands, as the input applies it only
/// after `palette_key` passes the key on.
pub(crate) fn poll_selection(state: &mut State) -> bool {
    let palette = &mut state.palette;
    if palette.edit.text == palette.selected_query {
        return false;
    }
    let before = std::mem::replace(&mut palette.selected_query, palette.edit.text.clone());
    palette.selected = palette
        .page
        .as_ref()
        .and_then(|page| {
            let before = page.visible(before.trim());
            let selected = before.get(palette.selected.min(before.len().saturating_sub(1)))?;
            page.visible(palette.edit.text.trim())
                .iter()
                .position(|visible| std::ptr::eq(visible.row, selected.row))
        })
        .unwrap_or(0);
    true
}

/// Advances the command centre's loading indicator while any async lookup or invoke is in flight.
pub(crate) fn poll_loading(state: &mut State, now: f64, tx: &mut Tx) -> bool {
    if state.palette.is_loading() {
        state.palette.loading_since.get_or_insert(now);
        state.palette.loading_now = now;
        tx.wake_after_key(LOADING_ANIMATION, LOADING_FRAME);
        true
    } else if state.palette.loading_since.take().is_some() {
        tx.cancel_wake(LOADING_ANIMATION);
        true
    } else {
        false
    }
}

/// Asks the jump command and the plugins' providers for folders matching the command centre's
/// query once typing pauses.
pub(crate) fn poll_folders(state: &mut State, now: f64, tx: &mut Tx) -> bool {
    let query = Query::of(&state.palette.edit.text)
        .folder()
        .filter(|_| state.palette.open)
        .map(str::to_owned);
    let mut lookup = std::mem::take(&mut state.palette.folders);
    let changed = lookup.poll(query, now, FOLDER_LOOKUP, tx, |query, cancel| {
        plugins::find_folders(state, query, &cancel)
    });
    state.palette.folders = lookup;
    changed
}

/// Accents the matched characters of `shown` and dims what follows its label. `positions`
/// count the lowercased text's characters, so text whose lowercase has another length goes
/// without emphasis.
fn highlight(
    theme: &tok::Theme,
    accent: Color,
    shown: &str,
    label_len: usize,
    positions: &[usize],
) -> Vec<Span> {
    let same_length = shown.to_lowercase().chars().count() == shown.chars().count();
    shown
        .char_indices()
        .enumerate()
        .filter_map(|(index, (byte, char))| {
            let matched = same_length && positions.contains(&index);
            let detail = byte >= label_len;
            (matched || detail).then(|| {
                let span = Span::new(byte, byte + char.len_utf8());
                if matched {
                    span.bold().color(accent)
                } else {
                    span.color(theme.text_secondary)
                }
            })
        })
        .collect()
}

fn enter_hint(theme: &tok::Theme, hint: Option<&str>) -> Option<El> {
    hint.map(|hint| keycap(theme, hint).key("palette-enter"))
}

/// Selects on moving, not on entering, so rows that arrive under a still pointer don't take it.
fn select_on_pointer_move(index: usize) -> impl Fn(&mut State, PointerPress) {
    move |state, _| state.palette.selected = index
}

/// A row of the list, with what ⌘↵ does below its label.
fn palette_row(
    theme: &tok::Theme,
    index: usize,
    selected: bool,
    label: El,
    alternative: Option<String>,
) -> El {
    col()
        .key(format!("palette-{index}"))
        .w_full()
        .radius(6.0)
        .fill(if selected {
            theme.control_off
        } else {
            Color::TRANSPARENT
        })
        .child(label.w_full())
        .children(alternative.map(|alternative| {
            text(alternative)
                .key("palette-alternative")
                .font(tok::type_::LABEL)
                .color(theme.text_secondary)
                .px(10.0)
                .pb(4.0)
        }))
        .on_pointer_move(select_on_pointer_move(index))
}

pub(crate) fn view(state: &State, theme: &tok::Theme, accent: Color) -> Option<El> {
    let row_label = |key, label: &str, row_icon: Option<&'static Icon>, spans| {
        let marker =
            row_icon.map(|row_icon| icon(row_icon, ROW_ICON_SIZE).color(theme.text_secondary));
        // Keeps the label beside its icon, and whatever follows at the right edge.
        pill_spans(theme, key, label, false, marker, spans).child(spacer())
    };
    state.palette.open.then(|| {
        let rows = state.palette_rows(state.command_held);
        let plugins = state.fleet.plugins();
        let (return_key, command_return) = (chord_hint("enter"), chord_hint("mod+enter"));
        let elements: Vec<El> = if let Some(busy) = &state.palette.busy {
            vec![row_label("palette-0".to_owned(), &busy.label, None, Vec::new()).w_full()]
        } else if let Some(page) = &state.palette.page {
            let visible = state.visible_rows();
            let selected = state.palette.selected.min(visible.len().saturating_sub(1));
            let placeholder = page.pending.is_some().then(|| {
                row_label("palette-0".to_owned(), &page.loading, None, Vec::new()).w_full()
            });
            let page_rows = visible.iter().enumerate().map(|(index, visible)| {
                let is_selected = index == selected;
                let label_len = visible.row.label.len();
                let spans = highlight(theme, accent, &visible.shown, label_len, &visible.positions);
                let alternative = visible.row.alternative.as_ref();
                let enter = if state.command_held && alternative.is_some() {
                    &command_return
                } else {
                    &return_key
                };
                let row_icon = Some(visible.row.action.icon());
                let label = row_label(
                    format!("palette-{index}-label"),
                    &visible.shown,
                    row_icon,
                    spans,
                )
                .children(enter_hint(theme, is_selected.then_some(enter.as_str())));
                let hint = alternative
                    .filter(|_| is_selected && !state.command_held)
                    .map(|row_action| format!("{command_return} {}", row_action.hint));
                palette_row(theme, index, is_selected, label, hint).on_press(
                    move |state: &mut State, tx: &mut Tx| {
                        open_page_row(state, index, tx.mods().cmd, tx);
                    },
                )
            });
            placeholder.into_iter().chain(page_rows).collect()
        } else {
            let selected = state
                .palette
                .selected
                .min(rows.actions.len().saturating_sub(1));
            let plugin_hints = plugin_hints(state, &plugins);
            rows.actions
                .iter()
                .enumerate()
                .map(|(index, action)| {
                    let is_selected = index == selected;
                    let hint = match action {
                        Action::Command(command) => command.hint(&state.config),
                        action => (plugin_hints.iter())
                            .find(|(offered, _)| offered == action)
                            .map(|(_, hint)| hint.clone()),
                    };
                    let alternative = (is_selected && !state.command_held)
                        .then(|| match action {
                            Action::Run(_) => Some("in the tray".to_owned()),
                            Action::MoveTab(_) => Some("move the whole project".to_owned()),
                            _ => action
                                .row_action(&plugins)
                                .map(|row_action| row_action.hint),
                        })
                        .flatten()
                        .map(|hint| format!("{command_return} {hint}"));
                    let enter = match (is_selected, state.command_held) {
                        (false, _) => None,
                        (true, false) => Some(return_key.as_str()),
                        (true, true) => action
                            .takes_command_enter()
                            .then_some(command_return.as_str()),
                    };
                    let shortcuts = row()
                        .gap(8.0)
                        .children(hint.map(|hint| keycap(theme, hint).key("palette-shortcut")))
                        .children(enter_hint(theme, enter));
                    let label = action.label(&state.config.working_directory);
                    let label_len = action.label_len(&label);
                    let positions = action.matched(&label, &state.palette.edit.text);
                    let spans = highlight(theme, accent, &label, label_len, &positions);
                    let label = row_label(
                        format!("palette-{index}-label"),
                        &label,
                        Some(action.icon()),
                        spans,
                    )
                    .child(shortcuts);
                    palette_row(theme, index, is_selected, label, alternative).on_press(
                        move |state: &mut State, tx: &mut Tx| {
                            run_palette(state, index, tx.mods().cmd, tx)
                        },
                    )
                })
                .collect()
        };
        col()
            .key("palette-layer")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .items_center()
            .pt(PALETTE_TOP)
            .on_press(|state: &mut State| state.palette.close())
            .child(
                col()
                    .key("palette")
                    .w(PALETTE_WIDTH)
                    .padding(PALETTE_PADDING)
                    .gap(4.0)
                    .radius(10.0)
                    .fill(theme.card)
                    .border(1.0, theme.card_border)
                    .shadow(12.0, 40.0, theme.shadow)
                    // Keeps clicks between rows from reaching the layer, which closes it.
                    .on_press(|_: &mut State| {})
                    .child(
                        el().w_full()
                            .radius(6.0)
                            .clip_rounded(6.0)
                            .child(
                                text_input(&state.palette.edit, tok::type_::BODY)
                                    .key("palette-input")
                                    .label("Command")
                                    .single_line()
                                    .w_full()
                                    .px(INPUT_PADDING_X)
                                    .py(INPUT_PADDING_Y)
                                    .radius(6.0)
                                    .fill(theme.control_track)
                                    .color(theme.text)
                                    .on_edit(|state: &mut State| &mut state.palette.edit)
                                    .on_input_key(palette_key),
                            )
                            .children(rows.ghost.map(|line| {
                                // The typed text is drawn clear, so the rest lines up after it.
                                let span = Span::new(state.palette.edit.text.len(), line.len())
                                    .color(theme.text_secondary);
                                text(line)
                                    .key("palette-ghost")
                                    .font(tok::type_::BODY)
                                    .color(Color::TRANSPARENT)
                                    .spans([span])
                                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                                    .px(INPUT_PADDING_X)
                                    .py(INPUT_PADDING_Y)
                                    .inert()
                            }))
                            .children(state.palette.loading_offset().map(|left| {
                                el().key("palette-loading")
                                    .pin(Some(0.0), None, Some(0.0), Some(0.0))
                                    .h(LOADING_BAR_HEIGHT)
                                    .inert()
                                    .child(
                                        el().key("palette-loading-bar")
                                            .pin(Some(left), Some(0.0), None, Some(0.0))
                                            .w(LOADING_BAR_WIDTH)
                                            .radius(LOADING_BAR_HEIGHT / 2.0)
                                            .fill(accent),
                                    )
                            })),
                    )
                    .children(state.palette.error.as_deref().map(|error| {
                        text(error)
                            .key("palette-error")
                            .color(danger())
                            .px(10.0)
                            .py(4.0)
                    }))
                    .children(state.folder_note().map(|note| {
                        text(note)
                            .key("palette-note")
                            .color(theme.text_secondary)
                            .px(10.0)
                            .py(4.0)
                    }))
                    .children(elements),
            )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenes::*;
    use crate::test_support::*;
    use rune::{Mods, Runtime};

    /// The main window's actions, which most tests want.
    fn main_window_actions(
        query: &str,
        jump: Option<&Path>,
        workspace: &Workspace,
        config: &Config,
    ) -> Vec<Action> {
        palette_actions(
            query,
            None,
            &Vec::from_iter(jump),
            Here {
                workspace,
                torn_off: false,
                files: &ProjectFiles::default(),
            },
            config,
            &[],
        )
    }

    #[test]
    fn command_p_opens_the_command_centre_and_escape_closes_it() {
        let mut runtime = palette_runtime();
        assert!(runtime.find("palette").is_some());
        press(&mut runtime, Key::Escape, Mods::default());
        runtime.frame(3.0 / 60.0);
        assert!(runtime.find("palette").is_none());
    }

    #[test]
    fn a_tab_digit_switches_tabs_rather_than_typing() {
        let mut runtime = palette_runtime();
        press_chord(
            &mut runtime,
            &format!("{}2", crate::keymap::TAB_DIGIT.here()),
        );
        assert_eq!(runtime.state.workspace.projects[0].active_tab, 1);
        assert_eq!(runtime.state.palette.edit.text, "");
    }

    #[test]
    fn the_next_prompt_chord_moves_the_selection_rather_than_the_terminal() {
        let mut runtime = palette_runtime();
        press_command(&mut runtime, Command::NextPrompt);
        assert_eq!(runtime.state.palette.selected, 1);
    }

    #[test]
    fn clicking_outside_the_command_centre_closes_it() {
        let mut runtime = palette_runtime();
        click_outside_palette(&mut runtime);
        assert!(!runtime.state.palette.open);
    }

    #[test]
    fn command_enter_runs_the_query_in_the_tray() {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Text("x".into()), Mods::default());
        press(&mut runtime, Key::Enter, command());
        let project = &runtime.state.workspace.projects[0];
        let tray: Vec<_> = project.tray.iter().map(|tab| tab.title.as_str()).collect();
        assert_eq!(tray, ["x"]);
        assert_eq!(project.tabs.len(), 3);
        assert!(!runtime.state.palette.open);
    }

    #[test]
    fn the_run_row_hints_at_the_tray_until_command_is_held() {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Text("x".into()), Mods::default());
        runtime.frame(0.0);
        assert!(runtime.find("palette-alternative").is_some());
        runtime.state.command_held = true;
        runtime.invalidate();
        runtime.frame(1.0 / 60.0);
        assert!(runtime.find("palette-alternative").is_none());
    }

    #[test]
    fn only_the_selected_row_shows_enter() {
        let mut runtime = palette_runtime();
        runtime.frame(0.0);
        let row_y = |runtime: &Runtime<State>, key: &str| runtime.find(key).map(|(_, y)| y);
        assert_eq!(
            row_y(&runtime, "palette-enter"),
            row_y(&runtime, "palette-0")
        );
        press(&mut runtime, Key::Down, Mods::default());
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            row_y(&runtime, "palette-enter"),
            row_y(&runtime, "palette-1")
        );
    }

    #[test]
    fn hovering_a_row_selects_it() {
        let mut runtime = palette_runtime();
        runtime.frame(0.0);
        hover(&mut runtime, "palette-2");
        assert_eq!(runtime.state.palette.selected, 2);
    }

    #[test]
    fn command_enter_on_a_command_row_does_nothing() {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Text("sidebar".into()), Mods::default());
        press(&mut runtime, Key::Enter, command());
        assert!(!runtime.state.sidebar_hidden);
        assert!(runtime.state.workspace.projects[0].tray.is_empty());
        assert!(runtime.state.palette.open);
    }

    #[test]
    fn holding_command_hints_enter_only_where_command_enter_applies() {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Text("sidebar".into()), Mods::default());
        runtime.state.command_held = true;
        runtime.invalidate();
        runtime.frame(2.0 / 60.0);
        assert!(runtime.find("palette-enter").is_none());
        runtime.state.palette.edit = TextEdit::new("x");
        runtime.invalidate();
        runtime.frame(3.0 / 60.0);
        assert!(runtime.find("palette-enter").is_some());
    }

    #[test]
    fn rows_arriving_under_a_still_pointer_keep_the_selection() {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Text("x".into()), Mods::default());
        assert!(rows(&runtime).len() < 4);
        let (x, y) = runtime.find("palette-0").unwrap();
        runtime.pointer_move(x, y + 85.0);
        runtime.frame(3.0 / 60.0);
        press(&mut runtime, Key::Backspace, Mods::default());
        settle(&mut runtime);
        assert!(rows(&runtime).len() > 4);
        assert_eq!(runtime.state.palette.selected, 0);
    }

    #[test]
    fn a_key_without_command_clears_a_command_release_that_went_unheard() {
        let mut runtime = history_runtime();
        runtime.state.command_held = true;
        press(&mut runtime, Key::Text("!ls".into()), Mods::default());
        assert!(!runtime.state.command_held);
    }

    #[test]
    fn a_click_without_command_runs_the_row_despite_an_unheard_command_release() {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Text("sidebar".into()), Mods::default());
        runtime.state.command_held = true;
        runtime.invalidate();
        runtime.frame(2.0 / 60.0);
        click(&mut runtime, "palette-0");
        assert!(runtime.state.sidebar_hidden);
    }

    #[test]
    fn holding_command_alone_swaps_the_run_row_for_the_tray() {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Text("x".into()), Mods::default());
        runtime.update_if(|state, _| crate::app::modifiers_changed(state, command()));
        runtime.frame(3.0 / 60.0);
        assert!(runtime.state.command_held);
        assert!(runtime.find("palette-alternative").is_none());
        runtime.update_if(|state, _| crate::app::modifiers_changed(state, Mods::default()));
        runtime.frame(4.0 / 60.0);
        assert!(!runtime.state.command_held);
        assert!(runtime.find("palette-alternative").is_some());
    }

    #[test]
    fn leaving_the_window_lets_go_of_command() {
        let mut runtime = palette_runtime();
        runtime.state.command_held = true;
        runtime.update(|state, tx| crate::app::on_window_focus(state, false, tx));
        assert!(!runtime.state.command_held);
    }

    #[test]
    fn command_enter_with_no_query_does_nothing() {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Enter, command());
        let project = &runtime.state.workspace.projects[0];
        assert!(project.tray.is_empty());
        assert_eq!(project.tabs.len(), 3);
    }

    #[test]
    fn typing_in_the_command_centre_stays_out_of_the_terminal() {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Text("x".into()), Mods::default());
        assert_eq!(runtime.state.palette.edit.text, "x");
    }

    #[test]
    fn the_command_centre_filters_by_letters_in_order() {
        assert_eq!(
            main_window_actions("tlgt", None, &one_project(), &Config::default()),
            [
                Action::Run("tlgt".to_owned()),
                Action::Command(Command::ToggleGit),
            ]
        );
        assert_eq!(
            main_window_actions("", None, &one_project(), &Config::default()),
            [
                Action::Command(Command::NewShell),
                Action::Command(Command::ToggleGit),
                Action::Command(Command::OpenProject),
                Action::Command(Command::ChangeFolder)
            ]
        );
        assert!(
            !main_window_actions("", None, &Workspace::default(), &Config::default())
                .contains(&Action::Command(Command::ChangeFolder))
        );
    }

    #[test]
    fn a_blank_git_command_hides_toggle_git() {
        let config = Config {
            git_command: Some(" ".to_owned()),
            ..Config::default()
        };
        for query in ["", "git"] {
            assert!(
                !main_window_actions(query, None, &one_project(), &config)
                    .contains(&Action::Command(Command::ToggleGit))
            );
        }
    }

    fn first_action(query: &str) -> Action {
        main_window_actions(query, None, &one_project(), &Config::default()).remove(0)
    }

    #[test]
    fn typed_shell_commands_stay_first_despite_loose_matches() {
        for query in [
            "ls",
            "htop",
            "cat",
            "git status",
            "make",
            "ct",
            "nt",
            "cp",
            "zi",
        ] {
            assert_eq!(
                first_action(query),
                Action::Run(query.to_owned()),
                "{query}"
            );
        }
    }

    #[test]
    fn strong_matches_lead_the_commands() {
        let zoom_in = Action::Command(Command::ZoomIn);
        assert_eq!(first_action("zoom"), zoom_in);
        assert_eq!(
            first_action("sidebar"),
            Action::Command(Command::ToggleSidebar)
        );
    }

    #[test]
    fn loose_matches_follow_the_run_row() {
        let actions = main_window_actions("ls", None, &one_project(), &Config::default());
        assert_eq!(actions[1], Action::Command(Command::ToggleSidebar));
        let actions = main_window_actions("zi", None, &one_project(), &Config::default());
        assert_eq!(actions[1], Action::Command(Command::ZoomIn));
    }

    #[test]
    fn every_command_is_searchable_but_the_palette_itself() {
        let actions = main_window_actions("tab", None, &one_project(), &Config::default());
        assert!(actions.contains(&Action::Command(Command::CloseTab)));
        assert!(actions.contains(&Action::Command(Command::NextTab)));
        assert!(
            !main_window_actions("palette", None, &one_project(), &Config::default())
                .contains(&Action::Command(Command::Palette))
        );
    }

    #[test]
    fn command_rows_show_their_chord() {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Text("zoom".into()), Mods::default());
        runtime.frame(0.0);
        assert!(runtime.find("palette-shortcut").is_some());
    }

    #[test]
    fn the_jump_commands_folder_follows_the_fixed_actions() {
        let root = Path::new("/dev/site");
        assert_eq!(
            main_window_actions("site", Some(root), &one_project(), &Config::default()),
            [
                Action::Jump(root.to_owned()),
                Action::Run("site".to_owned()),
            ]
        );
    }

    #[test]
    fn enter_on_the_jump_commands_folder_opens_it_as_a_project() {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Text("site".into()), Mods::default());
        runtime.state.palette.folders.query = Some("site".to_owned());
        runtime.state.palette.folders.found = Some(vec![PathBuf::from("/dev/site")]);
        press(&mut runtime, Key::Enter, Mods::default());
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.projects.len(), 2);
        assert_eq!(workspace.projects[1].root, Path::new("/dev/site"));
        assert!(!runtime.state.palette.open);
    }

    /// The command centre with `query` typed and `folder` found for it.
    fn folder_runtime(query: &str, folder: &str) -> Runtime<State> {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Text(query.into()), Mods::default());
        let folders = &mut runtime.state.palette.folders;
        folders.query = Query::of(query).folder().map(str::to_owned);
        folders.found = Some(vec![PathBuf::from(folder)]);
        folders.due = None;
        runtime
    }

    #[test]
    fn j_opens_the_folder_found_and_offers_nothing_else() {
        let mut runtime = folder_runtime("j other", "/dev/other");
        let rows = runtime.state.palette_rows(false).actions;
        assert_eq!(rows, [Action::Jump(PathBuf::from("/dev/other"))]);
        press(&mut runtime, Key::Enter, Mods::default());
        let project = runtime.state.workspace.project().unwrap();
        assert_eq!(project.root, Path::new("/dev/other"));

        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Text("j site".into()), Mods::default());
        assert!(runtime.state.palette_rows(false).actions.is_empty());
        press(&mut runtime, Key::Enter, Mods::default());
        assert!(runtime.state.palette.open);
    }

    #[test]
    fn m_moves_the_tab_to_the_folder_found() {
        let mut runtime = folder_runtime("m other", "/dev/other");
        let rows = runtime.state.palette_rows(false).actions;
        assert_eq!(rows, [Action::MoveTab(PathBuf::from("/dev/other"))]);
        let session = runtime.state.session().unwrap().id();
        press(&mut runtime, Key::Enter, Mods::default());
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.projects.len(), 3);
        assert_eq!(workspace.projects[0].tabs.len(), 2);
        let project = workspace.project().unwrap();
        assert_eq!(project.root, Path::new("/dev/other"));
        assert_eq!((project.name.as_str(), project.tabs.len()), ("other", 1));
        assert_eq!(runtime.state.session().unwrap().id(), session);
        assert!(!runtime.state.palette.open);
    }

    #[test]
    fn m_moves_the_tab_to_a_project_already_open_there() {
        let mut runtime = folder_runtime("m site", "/dev/site");
        let session = runtime.state.session().unwrap().id();
        press(&mut runtime, Key::Enter, Mods::default());
        let tabs = |index: usize| runtime.state.workspace.projects[index].tabs.len();
        assert_eq!((tabs(0), tabs(1)), (2, 3));
        assert_eq!(runtime.state.session().unwrap().id(), session);
    }

    #[test]
    fn m_with_command_enter_moves_the_whole_project() {
        let mut runtime = folder_runtime("m other", "/dev/other");
        press(&mut runtime, Key::Enter, command());
        let workspace = &runtime.state.workspace;
        assert_eq!((workspace.projects.len(), workspace.active), (2, 0));
        assert_eq!(workspace.projects[0].root, Path::new("/dev/other"));
        assert_eq!(workspace.projects[0].tabs.len(), 3);

        let mut runtime = folder_runtime("m site", "/dev/site");
        let session = runtime.state.session().unwrap().id();
        press(&mut runtime, Key::Enter, command());
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.projects.len(), 1);
        assert_eq!(workspace.projects[0].root, Path::new("/dev/site"));
        assert_eq!(workspace.projects[0].tabs.len(), 5);
        assert_eq!(runtime.state.session().unwrap().id(), session);
    }

    #[test]
    fn m_moves_the_project_with_its_only_tab() {
        for mods in [Mods::default(), command()] {
            let mut runtime = folder_runtime("m other", "/dev/other");
            runtime.state.workspace.projects[0].tabs.truncate(1);
            let rows = runtime.state.palette_rows(false).actions;
            assert_eq!(rows, [Action::MoveProject(PathBuf::from("/dev/other"))]);
            press(&mut runtime, Key::Enter, mods);
            let workspace = &runtime.state.workspace;
            assert_eq!((workspace.projects.len(), workspace.active), (2, 0));
            assert_eq!(workspace.projects[0].root, Path::new("/dev/other"));
        }
    }

    #[test]
    fn m_offers_nothing_else_while_no_folder_is_found() {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Text("m ".into()), Mods::default());
        assert!(runtime.find("palette-note").is_some());
        press(&mut runtime, Key::Text("site".into()), Mods::default());
        assert!(runtime.state.palette_rows(false).actions.is_empty());
        press(&mut runtime, Key::Enter, Mods::default());
        assert!(runtime.state.palette.open);
        assert_eq!(runtime.state.workspace.projects[0].tabs.len(), 3);
        // The project's own folder is nowhere to move to.
        let runtime = folder_runtime("m benches", "/dev/benches");
        assert!(runtime.state.palette_rows(false).actions.is_empty());
    }

    #[test]
    fn typing_a_project_or_tab_name_offers_switching_to_it() {
        let state = workspace_state();
        let actions = main_window_actions("sit", None, &state.workspace, &Config::default());
        assert_eq!(
            actions[..2],
            [
                Action::Run("sit".to_owned()),
                Action::SwitchProject(1, "site".to_owned()),
            ]
        );
        let actions = main_window_actions("lazy", None, &state.workspace, &Config::default());
        assert!(actions.contains(&Action::SwitchTab(0, 2, "lazygit (benches)".to_owned())));
        assert!(
            !main_window_actions("", None, &state.workspace, &Config::default())
                .iter()
                .any(|action| matches!(action, Action::SwitchProject(..) | Action::SwitchTab(..)))
        );
    }

    #[test]
    fn switching_comes_after_running_the_query_and_exact_names_lead_the_switches() {
        let state = workspace_state();
        let actions = main_window_actions("shell", None, &state.workspace, &Config::default());
        assert_eq!(actions[0], Action::Command(Command::NewShell));
        assert_eq!(actions[1], Action::Run("shell".to_owned()));
        assert_eq!(
            actions[2],
            Action::SwitchTab(1, 1, "shell (site)".to_owned())
        );
    }

    #[test]
    fn the_jump_folder_replaces_the_switch_to_its_open_project() {
        let state = workspace_state();
        let root = Path::new("/dev/site");
        let actions = main_window_actions("site", Some(root), &state.workspace, &Config::default());
        assert_eq!(actions[0], Action::Jump(root.to_owned()));
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, Action::SwitchProject(..)))
        );
    }

    #[test]
    fn the_jump_folder_is_named_relative_to_the_working_directory() {
        let jump = Action::Jump(PathBuf::from("/dev/own/site"));
        assert_eq!(jump.label(Path::new("/dev")), "Open project own/site");
        assert_eq!(jump.label(Path::new("/srv")), "Open project /dev/own/site");
    }

    #[test]
    fn the_jump_folder_leads_the_strong_command_matches() {
        let root = Path::new("/dev/pr");
        let actions = main_window_actions("pr", Some(root), &one_project(), &Config::default());
        assert_eq!(actions[0], Action::Jump(root.to_owned()));
        assert!(actions.contains(&Action::Command(Command::PrevTab)));
    }

    #[test]
    fn an_exact_command_label_leads_the_jump_folder() {
        let root = Path::new("/dev/find");
        let actions = main_window_actions(
            " Find In Scrollback ",
            Some(root),
            &one_project(),
            &Config::default(),
        );
        assert_eq!(actions[0], Action::Command(Command::Find));
        assert_eq!(actions[1], Action::Jump(root.to_owned()));
    }

    #[test]
    fn an_exact_switch_name_leads_the_jump_folder_once() {
        let state = workspace_state();
        let root = Path::new("/dev/else");
        let actions =
            main_window_actions("Shell", Some(root), &state.workspace, &Config::default());
        let tab = Action::SwitchTab(1, 1, "shell (site)".to_owned());
        assert_eq!(actions[..2], [tab.clone(), Action::Jump(root.to_owned())]);
        assert_eq!(actions[2], Action::Command(Command::NewShell));
        assert_eq!(actions.iter().filter(|action| **action == tab).count(), 1);
        let actions = main_window_actions("site", Some(root), &state.workspace, &Config::default());
        let project = Action::SwitchProject(1, "site".to_owned());
        assert_eq!(
            actions[..2],
            [project.clone(), Action::Jump(root.to_owned())]
        );
        assert_eq!(
            actions.iter().filter(|action| **action == project).count(),
            1
        );
    }

    fn enter_on_switch_row(runtime: &mut Runtime<State>, query: &str, row: Action) {
        press(runtime, Key::Text(query.into()), Mods::default());
        runtime.frame(0.0);
        let actions =
            main_window_actions(query, None, &runtime.state.workspace, &Config::default());
        runtime.state.palette.selected = actions.iter().position(|action| *action == row).unwrap();
        press(runtime, Key::Enter, Mods::default());
    }

    #[test]
    fn enter_on_a_project_row_makes_it_active() {
        let mut runtime = palette_runtime();
        enter_on_switch_row(
            &mut runtime,
            "site",
            Action::SwitchProject(1, "site".to_owned()),
        );
        assert_eq!(runtime.state.workspace.active, 1);
        assert!(!runtime.state.palette.open);
    }

    #[test]
    fn enter_on_a_tab_row_activates_its_project_and_tab() {
        let mut runtime = palette_runtime();
        enter_on_switch_row(
            &mut runtime,
            "lazygit",
            Action::SwitchTab(0, 2, "lazygit (benches)".to_owned()),
        );
        assert_eq!(runtime.state.workspace.active, 0);
        assert_eq!(runtime.state.workspace.projects[0].active_tab, 2);
        let mut runtime = palette_runtime();
        enter_on_switch_row(
            &mut runtime,
            "shell",
            Action::SwitchTab(1, 1, "shell (site)".to_owned()),
        );
        assert_eq!(runtime.state.workspace.active, 1);
        assert_eq!(runtime.state.workspace.projects[1].active_tab, 1);
    }

    #[test]
    fn enter_on_a_name_that_matches_a_project_still_runs_the_command() {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Text("site".into()), Mods::default());
        press(&mut runtime, Key::Enter, Mods::default());
        assert_eq!(runtime.state.workspace.active, 0);
        assert_eq!(runtime.state.workspace.projects[0].tabs.len(), 4);
    }

    /// A row opening the folder at `path`, as the worktrunk plugin answers.
    fn folder_row(name: &str, path: &str) -> PageRow {
        let path = PathBuf::from(path);
        let label = format!("{name}  {}", benches_plugin::abbreviate_home(&path));
        PageRow {
            label: label.clone(),
            detail: None,
            keywords: Vec::new(),
            action: Action::Effects {
                label,
                icon: None,
                effects: vec![Effect::OpenProject { path }],
            },
            alternative: None,
        }
    }

    /// The names the visible folder rows show.
    fn names(runtime: &Runtime<State>) -> Vec<String> {
        runtime
            .state
            .visible_rows()
            .iter()
            .map(|visible| visible.row.label.split_once("  ").unwrap().0.to_owned())
            .collect()
    }

    fn jump_runtime() -> Runtime<State> {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Text("site".into()), Mods::default());
        runtime.state.palette.folders.query = Some("site".to_owned());
        runtime.state.palette.folders.found = Some(vec![PathBuf::from("/dev/site")]);
        runtime
    }

    #[test]
    fn typing_on_leaves_one_folder_lookup_wake() {
        let mut runtime = palette_runtime();
        runtime.state.config.jump_command = Some("false".to_owned());
        for letter in ["s", "i"] {
            runtime.key(KeyEvent {
                key: Key::Text(letter.into()),
                mods: Mods::default(),
            });
            runtime.frame(1.0 / 60.0);
            runtime.frame(1.0 / 60.0);
        }
        assert_eq!(runtime.state.palette.folders.query.as_deref(), Some("si"));
        assert_eq!(runtime.wake_deadline(), runtime.state.palette.folders.due);
    }

    #[test]
    fn the_jump_row_offers_command_enter_only_with_a_plugin_row_action() {
        let mut runtime = jump_runtime();
        runtime.invalidate();
        runtime.frame(0.0);
        assert_eq!(
            runtime.state.palette_rows(false).actions[0],
            Action::Jump(PathBuf::from("/dev/site"))
        );
        assert!(runtime.find("palette-alternative").is_none());
        press(&mut runtime, Key::Enter, command());
        assert!(runtime.state.palette.page.is_none());
    }

    #[test]
    fn enter_on_a_page_row_opens_its_folder_or_selects_it_if_open() {
        let mut runtime = jump_runtime();
        runtime.state.palette.page = Some(Page::loaded(vec![
            folder_row("main", "/dev/site"),
            folder_row("feature", "/dev/site.feature"),
        ]));
        press(&mut runtime, Key::Text("feat".into()), Mods::default());
        press(&mut runtime, Key::Enter, Mods::default());
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.projects.len(), 3);
        assert_eq!(workspace.projects[2].root, Path::new("/dev/site.feature"));
        assert!(!runtime.state.palette.open);

        let mut runtime = jump_runtime();
        let root = runtime.state.workspace.projects[1].root.clone();
        let open = folder_row("(detached)", root.to_str().unwrap());
        runtime.state.palette.page = Some(Page::loaded(vec![open]));
        press(&mut runtime, Key::Enter, Mods::default());
        assert_eq!(runtime.state.workspace.projects.len(), 2);
        assert_eq!(runtime.state.workspace.active, 1);
        assert!(!runtime.state.palette.open);
    }

    #[test]
    fn typing_filters_a_page_and_enter_opens_the_match() {
        let mut runtime = palette_runtime();
        runtime.state.palette.page = Some(Page::loaded(vec![
            folder_row("main", "/dev/site"),
            folder_row("feature", "/dev/site.feature"),
            folder_row("redesign", "/dev/site.redesign"),
        ]));
        press(&mut runtime, Key::Text("rdsn".into()), Mods::default());
        assert_eq!(names(&runtime), ["redesign"]);
        for _ in 0..3 {
            press(&mut runtime, Key::Down, Mods::default());
        }
        press(&mut runtime, Key::Enter, Mods::default());
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.projects[2].root, Path::new("/dev/site.redesign"));
    }

    #[test]
    fn a_match_far_into_a_long_label_ranks_last_rather_than_overflowing() {
        let label = format!("{}needle", "x".repeat(2000));
        let found = fuzzy_match(&label, "needle").unwrap();
        assert!(found.score < 500, "{}", found.score);
    }

    #[test]
    fn a_page_filters_on_what_its_rows_show() {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let hidden = home.file_name().unwrap().to_str().unwrap().to_owned();
        let mut runtime = palette_runtime();
        let site = home.join("dev/site");
        runtime.state.palette.page = Some(Page::loaded(vec![
            folder_row("main", site.to_str().unwrap()),
            folder_row("feature", &format!("{}.feature", site.display())),
        ]));
        press(&mut runtime, Key::Text(hidden.clone()), Mods::default());
        assert_eq!(names(&runtime), Vec::<String>::new(), "{hidden}");
    }

    fn page_row(label: &str, keywords: &[&str]) -> PageRow {
        PageRow {
            label: label.to_owned(),
            detail: None,
            keywords: keywords.iter().map(|&word| word.to_owned()).collect(),
            action: Action::Run(label.to_owned()),
            alternative: None,
        }
    }

    fn page_labels(runtime: &Runtime<State>) -> Vec<String> {
        let visible = runtime.state.visible_rows();
        visible
            .iter()
            .map(|shown| shown.row.label.clone())
            .collect()
    }

    #[test]
    fn page_rows_rank_best_first_with_keyword_only_matches_last() {
        let mut runtime = palette_runtime();
        runtime.state.palette.page = Some(Page::loaded(vec![
            page_row("alpha", &["deploy"]),
            page_row("a deploy b", &[]),
            page_row("deploy", &[]),
        ]));
        press(&mut runtime, Key::Text("deploy".into()), Mods::default());
        assert_eq!(page_labels(&runtime), ["deploy", "a deploy b", "alpha"]);
    }

    #[test]
    fn a_page_row_highlights_the_characters_that_matched() {
        let mut runtime = palette_runtime();
        runtime.state.palette.page = Some(Page::loaded(vec![page_row("redesign", &[])]));
        press(&mut runtime, Key::Text("rdsn".into()), Mods::default());
        assert_eq!(runtime.state.visible_rows()[0].positions, [0, 2, 4, 7]);
    }

    #[test]
    fn the_page_selection_follows_its_row_while_it_still_matches() {
        let mut runtime = palette_runtime();
        runtime.state.palette.page = Some(Page::loaded(vec![
            page_row("fa", &[]),
            page_row("fb", &[]),
            page_row("fab", &[]),
        ]));
        press(&mut runtime, Key::Text("f".into()), Mods::default());
        runtime.frame(0.0);
        press(&mut runtime, Key::Down, Mods::default());
        press(&mut runtime, Key::Down, Mods::default());
        press(&mut runtime, Key::Text("a".into()), Mods::default());
        runtime.frame(1.0 / 60.0);
        assert_eq!(page_labels(&runtime), ["fa", "fab"]);
        assert_eq!(runtime.state.palette.selected, 1);
        press(&mut runtime, Key::Text("q".into()), Mods::default());
        runtime.frame(2.0 / 60.0);
        assert_eq!(runtime.state.palette.selected, 0);
    }

    #[test]
    fn a_filter_matching_nothing_leaves_enter_with_nothing_to_open() {
        let mut runtime = jump_runtime();
        runtime.state.palette.page = Some(Page::loaded(vec![folder_row("main", "/dev/site")]));
        press(&mut runtime, Key::Text("zzz".into()), Mods::default());
        press(&mut runtime, Key::Enter, Mods::default());
        assert!(runtime.state.palette.open);
        assert_eq!(runtime.state.workspace.projects.len(), 2);
    }

    #[test]
    fn a_page_that_loads_no_rows_says_so() {
        let mut runtime = palette_runtime();
        let (sender, receiver) = mpsc::channel();
        runtime.state.palette.page = Some(Page {
            pending: Some(receiver),
            ..Page::loaded(Vec::new())
        });
        assert!(!poll_page(&mut runtime.state, &mut Tx::default()));
        let rows = Outcome::Rows {
            rows: Vec::new(),
            requery: None,
        };
        sender.send(Ok(rows)).unwrap();
        assert!(poll_page(&mut runtime.state, &mut Tx::default()));
        assert!(runtime.state.palette.open);
        assert_eq!(runtime.state.palette.error.as_deref(), Some(NOTHING_FOUND));
    }

    #[test]
    fn closing_the_palette_while_a_page_loads_does_not_run_its_answer() {
        let mut runtime = palette_runtime();
        let (sender, receiver) = mpsc::channel();
        runtime.state.palette.page = Some(Page {
            pending: Some(receiver),
            ..Page::loaded(Vec::new())
        });
        press(&mut runtime, Key::Escape, Mods::default());
        // The poll after Escape may already have dropped the page, and with it the receiver.
        let open = Action::Jump(PathBuf::from("/dev/elsewhere"));
        sender.send(Ok(Outcome::Run(open))).ok();
        poll_page(&mut runtime.state, &mut Tx::default());
        assert_eq!(runtime.state.workspace.projects.len(), 2);
    }

    #[test]
    fn escape_closes_a_page_and_reopening_resets_it() {
        let mut runtime = palette_runtime();
        runtime.state.palette.page = Some(Page::loaded(vec![page_row("main", &[])]));
        press(&mut runtime, Key::Escape, Mods::default());
        assert!(!runtime.state.palette.open);
        press_command(&mut runtime, Command::Palette);
        assert!(runtime.state.palette.page.is_none());
    }

    #[test]
    fn command_enter_off_the_jump_row_still_runs_in_the_tray() {
        let mut runtime = jump_runtime();
        press(&mut runtime, Key::Down, Mods::default());
        press(&mut runtime, Key::Enter, command());
        assert!(runtime.state.palette.page.is_none());
        assert_eq!(runtime.state.workspace.projects[0].tray.len(), 1);
    }

    #[test]
    fn stale_folders_are_not_offered() {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Text("sit".into()), Mods::default());
        runtime.state.palette.folders.query = Some("si".to_owned());
        runtime.state.palette.folders.found = Some(vec![PathBuf::from("/dev/site")]);
        assert!(runtime.state.found_folders().is_empty());
    }

    #[test]
    fn arrows_move_the_command_centre_selection_within_bounds() {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Up, Mods::default());
        assert_eq!(runtime.state.palette.selected, 0);
        for _ in 0..5 {
            press(&mut runtime, Key::Down, Mods::default());
        }
        assert_eq!(runtime.state.palette.selected, 4);
    }

    #[test]
    fn typing_selects_the_top_row_again() {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Down, Mods::default());
        press(&mut runtime, Key::Down, Mods::default());
        assert_eq!(runtime.state.palette.selected, 2);
        press(&mut runtime, Key::Text("s".into()), Mods::default());
        runtime.frame(0.0);
        assert_eq!(runtime.state.palette.selected, 0);
        press(&mut runtime, Key::Down, Mods::default());
        runtime.frame(0.0);
        assert_eq!(runtime.state.palette.selected, 1);
    }

    #[test]
    fn a_changed_query_kills_the_superseded_jump_lookup() {
        let pids = tempfile::tempdir().unwrap();
        let pid_file = pids.path().join("pid");
        let (_directory, shell, _) =
            stub_shell(&format!("echo $$ > '{}'; sleep 30", pid_file.display()));
        let mut state = workspace_state();
        state.config.shell = shell;
        state.config.jump_command = Some("j".to_owned());
        let mut runtime = runtime_with(state);
        press_command(&mut runtime, Command::Palette);
        press(&mut runtime, Key::Text("site".into()), Mods::default());
        runtime.frame(0.0);
        runtime.frame(1000.0);
        let pid = wait_for_pid(&pid_file);
        press(&mut runtime, Key::Text("x".into()), Mods::default());
        runtime.frame(2000.0);
        wait_for_pid_exit(pid, jump::TIMEOUT / 2, "lookup");
    }

    #[test]
    fn tray_restarts_and_stops_are_offered_for_a_matching_query() {
        let mut state = State::default();
        let mut workspace = one_project();
        workspace.add_tray(fixture_tab("pnpm dev", b""));
        let mut stopped = fixture_tab("storybook", b"");
        stopped.status = Status::Stopped;
        workspace.add_tray(stopped);
        state.workspace = workspace;
        let actions = main_window_actions("stop", None, &state.workspace, &Config::default());
        assert!(actions.contains(&Action::StopTray(0, "pnpm dev".to_owned())));
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, Action::StopTray(1, _)))
        );
        let actions = main_window_actions("restart", None, &state.workspace, &Config::default());
        assert_eq!(
            actions[1..3],
            [
                Action::RestartTray(0, "pnpm dev".to_owned()),
                Action::RestartTray(1, "storybook".to_owned()),
            ]
        );
        let actions =
            main_window_actions("restart sto", None, &state.workspace, &Config::default());
        assert_eq!(actions[1], Action::RestartTray(1, "storybook".to_owned()));
        assert!(
            main_window_actions("", None, &state.workspace, &Config::default())
                .iter()
                .all(|action| {
                    !matches!(action, Action::RestartTray(..) | Action::StopTray(..))
                })
        );
    }

    fn history_runtime() -> Runtime<State> {
        let mut runtime = palette_runtime();
        runtime.state.palette.history = ["git status", "ls", "git push", "make git"]
            .map(str::to_owned)
            .into();
        runtime
    }

    fn shell(command: &str) -> Action {
        Action::Run(command.to_owned())
    }

    fn rows(runtime: &Runtime<State>) -> Vec<Action> {
        runtime.state.palette_rows(false).actions
    }

    #[test]
    fn a_bang_query_offers_only_running_it_and_matching_history() {
        let mut runtime = history_runtime();
        press(&mut runtime, Key::Text("! git".into()), Mods::default());
        assert_eq!(
            rows(&runtime),
            [
                shell("git"),
                shell("git status"),
                shell("git push"),
                shell("make git")
            ]
        );
        press(&mut runtime, Key::Text(" status".into()), Mods::default());
        assert_eq!(rows(&runtime), [shell("git status")]);
    }

    #[test]
    fn a_lone_bang_lists_recent_history_and_nothing_else() {
        let mut runtime = history_runtime();
        press(&mut runtime, Key::Text("!".into()), Mods::default());
        assert_eq!(
            rows(&runtime),
            [
                shell("git status"),
                shell("ls"),
                shell("git push"),
                shell("make git")
            ]
        );
        runtime.state.palette.history.clear();
        assert_eq!(rows(&runtime), []);
        press(&mut runtime, Key::Enter, command());
        press(&mut runtime, Key::Enter, Mods::default());
        let project = &runtime.state.workspace.projects[0];
        assert!(project.tray.is_empty());
        assert_eq!(project.tabs.len(), 3);
    }

    #[test]
    fn tab_or_right_accepts_the_suggested_history_entry() {
        let mut runtime = history_runtime();
        press(&mut runtime, Key::Text("!git p".into()), Mods::default());
        assert!(runtime.find("palette-ghost").is_some());
        runtime.state.palette.error = Some("failed".to_owned());
        press(&mut runtime, Key::Tab, Mods::default());
        assert_eq!(runtime.state.palette.edit.text, "!git push");
        assert_eq!(runtime.state.palette.error, None);
        assert!(runtime.find("palette-ghost").is_none());
        let mut runtime = history_runtime();
        press(&mut runtime, Key::Text("!g".into()), Mods::default());
        press(&mut runtime, Key::Right, Mods::default());
        assert_eq!(runtime.state.palette.edit.text, "!git status");
        assert!(runtime.state.palette.open);
    }

    #[test]
    fn modified_tab_and_right_leave_the_suggestion() {
        for mods in [
            Mods {
                shift: true,
                ..Mods::default()
            },
            Mods {
                alt: true,
                ..Mods::default()
            },
            command(),
        ] {
            for key in [Key::Tab, Key::Right] {
                let mut runtime = history_runtime();
                press(&mut runtime, Key::Text("!g".into()), Mods::default());
                press(&mut runtime, key.clone(), mods);
                assert_eq!(runtime.state.palette.edit.text, "!g", "{key:?} {mods:?}");
            }
        }
    }

    #[test]
    fn a_suggestion_too_long_for_the_input_is_not_offered() {
        let mut runtime = history_runtime();
        let long = format!("git {}", "x".repeat(200));
        runtime.state.palette.history.insert(0, long.clone());
        press(&mut runtime, Key::Text("!git".into()), Mods::default());
        assert!(runtime.find("palette-ghost").is_none());
        press(&mut runtime, Key::Tab, Mods::default());
        assert_eq!(runtime.state.palette.edit.text, "!git");
        assert_eq!(rows(&runtime)[1], shell(&long));
    }

    #[test]
    fn right_away_from_the_end_only_moves_the_caret() {
        let mut runtime = history_runtime();
        press(&mut runtime, Key::Text("!g".into()), Mods::default());
        press(&mut runtime, Key::Left, Mods::default());
        press(&mut runtime, Key::Right, Mods::default());
        assert_eq!(runtime.state.palette.edit.text, "!g");
    }

    #[test]
    fn enter_runs_the_bang_command_in_a_new_tab() {
        let mut runtime = history_runtime();
        press(&mut runtime, Key::Text("!make".into()), Mods::default());
        press(&mut runtime, Key::Enter, Mods::default());
        let project = &runtime.state.workspace.projects[0];
        assert_eq!(project.tabs.len(), 4);
        assert_eq!(project.tabs[3].title, "make");
        assert!(project.tray.is_empty());
        assert!(!runtime.state.palette.open);
    }

    #[test]
    fn command_enter_runs_the_selected_history_row_in_the_tray() {
        let mut runtime = history_runtime();
        press(&mut runtime, Key::Text("!git".into()), Mods::default());
        press(&mut runtime, Key::Down, Mods::default());
        press(&mut runtime, Key::Down, Mods::default());
        press(&mut runtime, Key::Enter, command());
        let project = &runtime.state.workspace.projects[0];
        let tray: Vec<_> = project.tray.iter().map(|tab| tab.title.as_str()).collect();
        assert_eq!(tray, ["git push"]);
        assert_eq!(project.tabs.len(), 3);
    }

    #[test]
    fn run_rows_offer_the_tray_while_command_is_held() {
        let mut runtime = history_runtime();
        press(&mut runtime, Key::Text("!ls".into()), Mods::default());
        assert_eq!(
            runtime.state.palette_rows(true).actions,
            [Action::Tray("ls".to_owned())]
        );
        runtime.state.palette.edit = TextEdit::new("ls");
        let runs = |tray| -> Vec<Action> {
            runtime
                .state
                .palette_rows(tray)
                .actions
                .into_iter()
                .filter(|action| matches!(action, Action::Run(_) | Action::Tray(_)))
                .collect()
        };
        assert_eq!(runs(true), [Action::Tray("ls".to_owned())]);
        assert_eq!(runs(false), [Action::Run("ls".to_owned())]);
    }

    #[test]
    fn loaded_history_replaces_the_previous_one_and_selects_the_top_row() {
        let mut runtime = history_runtime();
        press(&mut runtime, Key::Text("!".into()), Mods::default());
        press(&mut runtime, Key::Down, Mods::default());
        let (sender, receiver) = mpsc::channel();
        runtime.state.palette.history_pending = Some(receiver);
        assert!(!poll_history(&mut runtime.state));
        sender
            .send(Some((history::Stamp::default(), vec!["htop".to_owned()])))
            .unwrap();
        assert!(poll_history(&mut runtime.state));
        assert_eq!(runtime.state.palette.history, ["htop"]);
        assert_eq!(runtime.state.palette.selected, 0);
        assert!(runtime.state.palette.history_pending.is_none());
    }

    #[test]
    fn an_unchanged_or_failed_load_keeps_the_history() {
        let mut runtime = history_runtime();
        for answer in [Some(None), None] {
            let (sender, receiver) = mpsc::channel();
            runtime.state.palette.history_pending = Some(receiver);
            if let Some(answer) = answer {
                sender.send(answer).unwrap();
            }
            drop(sender);
            assert!(!poll_history(&mut runtime.state));
            assert!(runtime.state.palette.history_pending.is_none());
            assert_eq!(runtime.state.palette.history.len(), 4);
        }
    }

    /// The answer of a worker that died before sending one.
    fn dead_worker<T>() -> mpsc::Receiver<T> {
        mpsc::channel().1
    }

    #[test]
    fn a_page_whose_worker_died_stops_loading_and_says_so() {
        let mut runtime = palette_runtime();
        let page = Page {
            loading: "Loading worktrees…".to_owned(),
            pending: Some(dead_worker()),
            ..Page::loaded(Vec::new())
        };
        open_page(&mut runtime.state, page, "", &mut Tx::default());
        runtime.frame(0.0);
        assert!(!runtime.state.palette.is_loading());
        assert!(runtime.find("palette-0").is_none(), "no loading row");
        assert!(runtime.find("palette-error").is_some());
    }

    #[test]
    fn an_action_whose_worker_died_gives_the_keys_back_and_says_so() {
        let mut runtime = palette_runtime();
        start_busy(
            &mut runtime.state,
            "Creating worktree…".to_owned(),
            "",
            dead_worker(),
            Cancel::default(),
        );
        runtime.frame(0.0);
        assert!(runtime.state.palette.busy.is_none());
        assert!(runtime.find("palette-error").is_some());
        press(&mut runtime, Key::Text("a".into()), Mods::default());
        assert_eq!(runtime.state.palette.edit.text, "a");
    }

    #[test]
    fn a_lookup_whose_worker_died_finds_nothing() {
        let mut lookup = Lookup::<String, Vec<PathBuf>> {
            pending: Some(dead_worker()),
            ..Lookup::default()
        };
        let changed = lookup.poll(None, 0.0, FOLDER_LOOKUP, &mut Tx::default(), |_, _| {
            dead_worker()
        });
        assert!(!changed);
        assert!(lookup.pending.is_none());
        assert_eq!(lookup.found, None);
    }

    #[test]
    fn a_worker_that_panics_wakes_the_window_once_its_channel_is_closed() {
        let (woken, wakes) = mpsc::channel();
        let waker: Waker = std::sync::Arc::new(move || woken.send(()).unwrap());
        let answer = spawn_waking::<()>(Some(waker), || panic!("the worker dies"));
        wakes.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(answer.try_recv(), Err(TryRecvError::Disconnected));
    }

    fn multi_line_runtime() -> Runtime<State> {
        let mut runtime = history_runtime();
        runtime.state.palette.history = ["for x in a b; do\necho $x\ndone", "echo 'a\nb'"]
            .map(str::to_owned)
            .into();
        runtime
    }

    #[test]
    fn multi_line_history_rows_show_marked_newlines_and_run_the_original() {
        let mut runtime = multi_line_runtime();
        press(&mut runtime, Key::Text("!for".into()), Mods::default());
        let original = "for x in a b; do\necho $x\ndone";
        assert_eq!(rows(&runtime)[1], shell(original));
        assert_eq!(
            rows(&runtime)[1].label(Path::new("/")),
            "Run “for x in a b; do ⏎ echo $x ⏎ done” in a new tab"
        );
        press(&mut runtime, Key::Down, Mods::default());
        press(&mut runtime, Key::Enter, Mods::default());
        let tab = &runtime.state.workspace.projects[0].tabs[3];
        assert_eq!(tab.command.as_deref(), Some(original));
        assert_eq!(tab.title, "for x in a b; do ⏎ echo $x ⏎ done");
    }

    #[test]
    fn accepting_a_multi_line_suggestion_joins_it_into_one_line() {
        let mut runtime = multi_line_runtime();
        press(&mut runtime, Key::Text("!for".into()), Mods::default());
        press(&mut runtime, Key::Tab, Mods::default());
        assert_eq!(
            runtime.state.palette.edit.text,
            "!for x in a b; do echo $x; done"
        );
    }

    #[test]
    fn a_newline_inside_quotes_offers_the_row_but_no_suggestion() {
        let mut runtime = multi_line_runtime();
        press(&mut runtime, Key::Text("!echo".into()), Mods::default());
        assert_eq!(rows(&runtime)[1], shell("echo 'a\nb'"));
        assert!(runtime.find("palette-ghost").is_none());
        press(&mut runtime, Key::Tab, Mods::default());
        assert_eq!(runtime.state.palette.edit.text, "!echo");
    }

    #[test]
    fn bang_rows_hint_at_the_tray() {
        let mut runtime = history_runtime();
        press(&mut runtime, Key::Text("!ls".into()), Mods::default());
        runtime.frame(0.0);
        assert!(runtime.find("palette-alternative").is_some());
    }

    #[test]
    fn a_bang_query_skips_the_folder_lookup() {
        let mut state = workspace_state();
        state.config.jump_command = Some("j".to_owned());
        let mut runtime = runtime_with(state);
        press_command(&mut runtime, Command::Palette);
        press(&mut runtime, Key::Text("!site".into()), Mods::default());
        runtime.frame(0.5);
        assert!(runtime.state.palette.folders.due.is_none());
    }

    #[test]
    fn moving_a_project_is_offered_only_beside_another_project() {
        let moves = |workspace: &Workspace| {
            main_window_actions("", None, workspace, &Config::default())
                .contains(&Action::Command(Command::MoveToNewWindow))
        };
        assert!(!moves(&one_project()));
        assert!(moves(&workspace_state().workspace));
        assert_eq!(
            Action::Command(Command::MoveToNewWindow).label(Path::new("/")),
            "Move project to new window"
        );
    }

    #[test]
    fn rejoining_the_main_window_is_offered_only_in_a_torn_off_window() {
        let workspace = one_project();
        let rejoins = |query, torn_off| {
            palette_actions(
                query,
                None,
                &[],
                Here {
                    workspace: &workspace,
                    torn_off,
                    files: &ProjectFiles::default(),
                },
                &Config::default(),
                &[],
            )
            .into_iter()
            .filter(|action| {
                matches!(
                    action,
                    Action::Command(Command::MoveToMainWindow | Command::MergeIntoMain)
                )
            })
            .count()
        };
        for query in ["", "main"] {
            assert_eq!(rejoins(query, false), 0);
            assert_eq!(rejoins(query, true), 2);
        }
    }

    #[test]
    fn loading_border_phases_while_in_flight_and_clears_when_done() {
        let mut runtime = palette_runtime();
        let state = &mut runtime.state;
        let mut tx = Tx::default();
        assert!(!state.palette.is_loading());
        assert!(!poll_loading(state, 1.0, &mut tx));
        assert_eq!(state.palette.loading_offset(), None);

        let (_sender, receiver) = mpsc::channel();
        runtime.state.palette.prefix.pending = Some(receiver);
        runtime.frame(0.0);
        let (_, input_y) = runtime.find("palette-input").unwrap();
        let (track_x, track_y) = runtime.find("palette-loading").unwrap();
        assert!(track_y > input_y, "loading bar sits at the input's bottom");
        let (bar_start, _) = runtime.find("palette-loading-bar").unwrap();
        assert!(bar_start < track_x, "bar starts on the left");

        runtime.frame(LOADING_PERIOD_SECS / 2.0);
        let half = runtime.state.palette.loading_offset().unwrap();
        assert!((half - (INPUT_WIDTH - LOADING_BAR_WIDTH)).abs() < 0.01);
        let (bar_mid, _) = runtime.find("palette-loading-bar").unwrap();
        assert!(bar_mid > track_x, "bar phases across to the right");

        runtime.frame(LOADING_PERIOD_SECS / 2.0);
        let full = runtime.state.palette.loading_offset().unwrap();
        assert!(full.abs() < 0.01);

        runtime.state.palette.prefix.pending = None;
        runtime.frame(0.1);
        assert_eq!(runtime.state.palette.loading_offset(), None);
        assert!(runtime.find("palette-loading").is_none());
        assert!(!poll_loading(&mut runtime.state, 3.1, &mut tx));
    }
}
