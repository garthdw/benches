use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, TryRecvError};
use std::time::Duration;

use rune::color::Color;
use rune::tok;
use rune::{
    El, Key, KeyEvent, Mods, PointerPress, Span, TextEdit, Tx, Waker, col, el, row, text,
    text_input,
};

use crate::app::{State, open_project, open_tab, open_tray, run_command, tray_action};
use crate::jump;
use crate::keymap::{COMMANDS, Command, chord_hint, field_shortcut};
use crate::plugins::{self, PluginCall};
use crate::workspace::{Status, Workspace};
use benches_core::LogErr;
use benches_core::config::Config;
use benches_core::history;
use benches_core::plugins::Plugin;
use benches_core::process::Cancel;
use benches_plugin::{Effect, Subject};

const PALETTE_WIDTH: f32 = 520.0;
const PALETTE_TOP: f32 = 96.0;
/// Waits for typing to pause, as a lookup starts a login shell.
const LOOKUP_DEBOUNCE: Duration = Duration::from_millis(250);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
/// Longer than a lookup, as `wt switch --create` runs the project's `pre-start` hooks first.
const WORKTREE_TIMEOUT: Duration = Duration::from_secs(120);
const HISTORY_ROWS: usize = 8;
const PALETTE_PADDING: f32 = 8.0;
const INPUT_PADDING_X: f32 = 10.0;
const INPUT_PADDING_Y: f32 = 6.0;
const INPUT_TEXT_WIDTH: f32 = PALETTE_WIDTH - 2.0 * (PALETTE_PADDING + INPUT_PADDING_X);

#[derive(Default)]
pub(crate) struct Palette {
    pub(crate) edit: TextEdit,
    pub(crate) open: bool,
    pub(crate) selected: usize,
    /// The query `selected` was chosen for.
    selected_query: String,
    pub(crate) jump: Lookup<PathBuf>,
    pub(crate) page: Option<Page>,
    pub(crate) busy: Option<Busy>,
    /// Why the last action failed, shown in the command centre until the next edit.
    pub(crate) error: Option<String>,
    /// The login shell's history, newest first, suggested for `!` commands.
    pub(crate) history: Vec<String>,
    history_stamp: history::Stamp,
    history_pending: Option<mpsc::Receiver<Option<history::Loaded>>>,
}

/// What the command centre's query asks for.
enum Query<'a> {
    /// The command after a leading `!`, which every row runs. A trailing space stays, as it
    /// narrows the suggestions.
    Shell(&'a str),
    Search(&'a str),
}

impl<'a> Query<'a> {
    fn of(text: &'a str) -> Self {
        match text.trim_start().strip_prefix('!') {
            Some(command) => Query::Shell(command.trim_start()),
            None => Query::Search(text.trim()),
        }
    }
}

pub(crate) struct Rows {
    pub(crate) actions: Vec<Action>,
    /// For a `!` command, the input's text completed with the newest history entry it starts,
    /// as fish suggests it.
    ghost: Option<String>,
}

/// Something found for the command centre's query off the UI thread, such as the jump command's
/// folder.
#[derive(Default)]
pub(crate) struct Lookup<T> {
    pub(crate) query: String,
    /// When to start the lookup, once typing pauses.
    due: Option<f64>,
    pending: Option<mpsc::Receiver<Option<T>>>,
    cancel: Cancel,
    pub(crate) found: Option<T>,
}

impl<T> Lookup<T> {
    /// Follows `query`, cancelling the lookup a change supersedes, and calls `start` once typing
    /// pauses to begin looking it up off the UI thread. An empty query looks nothing up. Returns
    /// whether `found` changed.
    fn poll(
        &mut self,
        query: &str,
        now: f64,
        tx: &mut Tx,
        start: impl FnOnce(String, Cancel) -> mpsc::Receiver<Option<T>>,
    ) -> bool {
        let mut changed = false;
        if query != self.query {
            changed = self.found.take().is_some();
            self.query = query.to_owned();
            self.pending = None;
            self.cancel.cancel().log_err("cancel lookup");
            self.due = (!query.is_empty()).then(|| {
                tx.wake_after(LOOKUP_DEBOUNCE);
                now + LOOKUP_DEBOUNCE.as_secs_f64()
            });
        }
        if self.due.is_some_and(|due| now >= due) {
            self.due = None;
            self.cancel = Cancel::default();
            self.pending = Some(start(self.query.clone(), self.cancel.clone()));
        }
        if let Some(found) = take_answer(&mut self.pending) {
            self.found = found;
            changed = true;
        }
        changed
    }
}

/// What work off the UI thread answers the command centre with.
pub(crate) enum Outcome {
    /// Closes the command centre and runs this.
    Run(Action),
    /// Shows these as a page.
    Rows(Vec<PageRow>),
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
/// repository worktrees offered after ⌘↵ on the jump command's folder, or for the active project.
pub(crate) struct Page {
    /// Shown until `pending` answers.
    pub(crate) loading: String,
    pub(crate) when_empty: WhenEmpty,
    pub(crate) pending: Option<Answer>,
    pub(crate) rows: Vec<PageRow>,
    pub(crate) _cancel: CancelOnDrop,
}

/// What a page does once it loads no rows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WhenEmpty {
    /// Closes the command centre and runs the action, as a jump folder needn't be a repository.
    Run(Action),
    /// Keeps the command centre open with the error.
    Error(String),
}

pub(crate) struct PageRow {
    pub(crate) label: String,
    /// Shown dimmed after `label`.
    pub(crate) detail: Option<String>,
    /// Words that match typing without being shown, such as a full path. A row matching only
    /// these ranks below every row matching what it shows.
    pub(crate) keywords: Vec<String>,
    pub(crate) action: Action,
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
fn rank_page<'a>(rows: &'a [PageRow], query: &str) -> Vec<VisibleRow<'a>> {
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

/// A worktree's branch and path, which Enter opens as a project.
pub(crate) fn worktree_row(worktree: jump::Worktree) -> PageRow {
    let branch = worktree.branch.as_deref();
    PageRow {
        label: format!(
            "{}  {}",
            branch.unwrap_or("(detached)"),
            benches_plugin::abbreviate_home(&worktree.path)
        ),
        detail: None,
        keywords: Vec::new(),
        action: Action::Jump(worktree.path),
    }
}

impl Page {
    /// A page with its rows already, unless `pending` is set.
    pub(crate) fn loaded(when_empty: WhenEmpty, rows: Vec<PageRow>) -> Self {
        Self {
            loading: String::new(),
            when_empty,
            pending: None,
            rows,
            _cancel: CancelOnDrop::default(),
        }
    }
}

/// A page of worktrees, loaded already unless `pending` is set.
pub(crate) fn worktrees_page(when_empty: WhenEmpty, rows: Vec<PageRow>) -> Page {
    Page {
        loading: "Loading worktrees…".to_owned(),
        ..Page::loaded(when_empty, rows)
    }
}

/// What a page of the project at `root`'s worktrees does once it finds none.
pub(crate) fn no_worktrees(root: &Path) -> WhenEmpty {
    WhenEmpty::Error(format!(
        "No worktrees found in {}",
        benches_plugin::abbreviate_home(root)
    ))
}

/// What ⌘↵ does on a row, offered beside Enter.
pub(crate) struct RowAction {
    /// Shown after ⌘↵ below the selected row.
    pub(crate) hint: String,
    pub(crate) action: Action,
}

impl State {
    fn visible_rows(&self) -> Vec<VisibleRow<'_>> {
        self.palette.page.as_ref().map_or_else(Vec::new, |page| {
            rank_page(&page.rows, self.palette.edit.text.trim())
        })
    }

    fn jump_target(&self) -> Option<&Path> {
        self.palette
            .jump
            .found
            .as_deref()
            .filter(|_| self.palette.jump.query == self.palette.edit.text.trim())
    }

    /// `tray` makes run rows run in the tray, as ⌘↵ would.
    pub(crate) fn palette_rows(&self, tray: bool) -> Rows {
        let Rows { actions, ghost } = match Query::of(&self.palette.edit.text) {
            Query::Shell(typed) => self.shell_rows(typed),
            Query::Search(query) => Rows {
                actions: palette_actions(
                    query,
                    self.jump_target(),
                    &self.workspace,
                    &self.config,
                    self.is_torn_off(),
                    &self.fleet.plugins(),
                ),
                ghost: None,
            },
        };
        let actions = actions
            .into_iter()
            .map(|action| match action {
                Action::Run(command) if tray => Action::Tray(command),
                action => action,
            })
            .collect();
        Rows { actions, ghost }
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
    SwitchProject(usize, String),
    SwitchTab(usize, usize, String),
    RestartTray(usize, String),
    StopTray(usize, String),
    CreateWorktree(String),
    /// Lists the worktrees of the named active project, filtered.
    ListWorktrees(String, String),
    /// Lists the worktrees of a folder, opening the folder itself when it has none.
    Worktrees(PathBuf),
    Run(String),
    Tray(String),
    Plugin(PluginCall),
    /// Runs a plugin's effects, under this label.
    Effects(String, Vec<Effect>),
}

impl Action {
    /// Whether ⌘↵ does something on this row, where `palette_rows` was asked for tray rows.
    fn takes_command_enter(&self) -> bool {
        matches!(self, Action::Tray(_) | Action::Jump(_))
    }

    /// A plugin's row action on this row's subject, else the built-in one, which every jump
    /// row has.
    fn row_action(&self, plugins: &[Plugin]) -> Option<RowAction> {
        let Action::Jump(root) = self else {
            return None;
        };
        let subject = Subject::Folder { path: root.clone() };
        Some(
            plugins::row_action(plugins, &subject).unwrap_or_else(|| RowAction {
                hint: "worktrees".to_owned(),
                action: Action::Worktrees(root.clone()),
            }),
        )
    }

    pub(crate) fn label(&self, working_directory: &Path) -> String {
        match self {
            Action::Command(command) => command.label().to_owned(),
            Action::Jump(root) => format!(
                "Open project {}",
                jump::relative_to(root, working_directory)
            ),
            Action::SwitchProject(_, name) => format!("Switch to project {name}"),
            Action::SwitchTab(_, _, name) => format!("Switch to tab {name}"),
            Action::RestartTray(_, title) => format!("Restart {title}"),
            Action::StopTray(_, title) => format!("Stop {title}"),
            Action::CreateWorktree(branch) => format!("Create worktree “{branch}”"),
            Action::ListWorktrees(project, filter) if filter.is_empty() => {
                format!("Open a worktree of {project}")
            }
            Action::ListWorktrees(project, filter) => {
                format!("Open a worktree of {project} matching “{filter}”")
            }
            Action::Worktrees(root) => format!(
                "Open a worktree of {}",
                jump::relative_to(root, working_directory)
            ),
            Action::Run(command) => format!("Run “{}” in a new tab", history::flattened(command)),
            Action::Tray(command) => {
                format!("Run “{}” in the tray", history::flattened(command))
            }
            Action::Plugin(call) => call.label.clone(),
            Action::Effects(label, _) => label.clone(),
        }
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
/// paired with their names. The jump folder's project is left out, as that action opens it.
fn switch_actions(
    query: &str,
    jump: Option<&Path>,
    workspace: &Workspace,
) -> Vec<(String, Action)> {
    let mut found = Vec::new();
    for (index, project) in workspace.projects.iter().enumerate() {
        if Some(project.root.as_path()) != jump {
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

/// The jump command's folder first, unless a command label or project or tab name equals the
/// query, which goes just above it. Then the commands strongly matching the query, best first,
/// then running the query, so Enter on a typed command always runs it. Below those come the commands
/// matching only loosely, then the open projects and tabs matching the query, exact names first, then the active project's
/// tray restarts and stops. A query of `wt` and one branch name puts creating that worktree
/// first, and `wts` with an optional filter puts listing the active project's worktrees first.
/// Everything but the fixed actions appears only once something is typed.
pub(crate) fn palette_actions(
    query: &str,
    jump: Option<&Path>,
    workspace: &Workspace,
    config: &Config,
    torn_off: bool,
    plugins: &[Plugin],
) -> Vec<Action> {
    let query = query.trim();
    let needle = query.to_lowercase();
    let mut actions: Vec<Action> = create_worktree_action(query, workspace)
        .into_iter()
        .chain(list_worktrees_action(query, workspace))
        .chain(plugins::prefix_actions(query, plugins, workspace, torn_off))
        .collect();
    if query.is_empty() {
        actions.extend(
            COMMANDS
                .iter()
                .filter(|spec| spec.default && (spec.enabled)(workspace, config, torn_off))
                .map(|spec| Action::Command(spec.command)),
        );
        actions.extend(jump.map(|root| Action::Jump(root.to_owned())));
        return actions;
    }
    let built_in = COMMANDS
        .iter()
        .filter(|spec| (spec.enabled)(workspace, config, torn_off))
        .map(|spec| (spec.label.to_owned(), Action::Command(spec.command)));
    let from_plugins = plugins::command_actions(plugins, workspace, torn_off)
        .into_iter()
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
        switch_actions(&needle, jump, workspace)
            .into_iter()
            .partition(|(name, _)| name.to_lowercase() == needle);
    // With a jump result, exact matches go just above it and everything else below.
    let (exact_commands, strong) = if jump.is_some() {
        strong
            .into_iter()
            .partition(|(label, _, _)| label.to_lowercase() == needle)
    } else {
        (Vec::new(), strong)
    };
    let (leading_switches, exact_switches) = if jump.is_some() {
        (exact_switches, Vec::new())
    } else {
        (Vec::new(), exact_switches)
    };
    actions.extend(exact_commands.into_iter().map(command));
    actions.extend(leading_switches.into_iter().map(|(_, action)| action));
    actions.extend(jump.map(|root| Action::Jump(root.to_owned())));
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

/// `wt <branch>` with exactly one branch name, which `wt` could not take for an option.
fn create_worktree_action(query: &str, workspace: &Workspace) -> Option<Action> {
    let branch = query.strip_prefix("wt ")?.trim();
    let is_branch =
        !branch.is_empty() && !branch.starts_with('-') && !branch.contains(char::is_whitespace);
    (is_branch && workspace.project().is_some()).then(|| Action::CreateWorktree(branch.to_owned()))
}

fn list_worktrees_action(query: &str, workspace: &Workspace) -> Option<Action> {
    let filter = match query.strip_prefix("wts")? {
        "" => "",
        rest => rest.strip_prefix(' ')?,
    };
    let project = workspace.project()?;
    Some(Action::ListWorktrees(
        project.name.clone(),
        filter.trim().to_owned(),
    ))
}

pub(crate) fn open_palette(state: &mut State, tx: &mut Tx) {
    open_palette_with(state, "", tx);
}

pub(crate) fn open_palette_with(state: &mut State, text: &str, tx: &mut Tx) {
    state.palette.edit = TextEdit::new(text);
    state.palette.open = true;
    state.palette.selected = 0;
    state.palette.page = None;
    state.palette.error = None;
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

/// Runs `work` off the UI thread, then wakes the window to take its answer.
pub(crate) fn spawn_waking<T: Send + 'static>(
    waker: Option<Waker>,
    work: impl FnOnce() -> T + Send + 'static,
) -> mpsc::Receiver<T> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        if sender.send(work()).is_ok()
            && let Some(waker) = waker
        {
            waker();
        }
    });
    receiver
}

/// The answer `pending` holds, if it has come, which ends the wait for it.
fn take_answer<T>(pending: &mut Option<mpsc::Receiver<T>>) -> Option<T> {
    let answer = pending.as_ref()?.try_recv().ok()?;
    *pending = None;
    Some(answer)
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

/// Keeps the command centre open until `wt` answers, as its hooks can take a while.
fn create_worktree(state: &mut State, branch: &str) {
    let Some(root) = state.active_root() else {
        return;
    };
    let cancel = Cancel::default();
    let (shell, branch) = (state.config.shell.clone(), branch.to_owned());
    let result = spawn_waking(state.waker.clone(), {
        let cancel = cancel.clone();
        move || {
            jump::create_worktree(&shell, &root, &branch, WORKTREE_TIMEOUT, &cancel)
                .map(|path| Outcome::Run(Action::Jump(path)))
        }
    });
    start_busy(state, "Creating worktree…".to_owned(), "", result, cancel);
}

/// Keeps the command centre busy with `label` until `result` answers, which Escape cancels.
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
        .and_then(|busy| busy.result.try_recv().ok())
    else {
        return false;
    };
    let busy = state.palette.busy.take();
    if let (Some(busy), Ok(Outcome::Rows(_))) = (busy, &result) {
        let page = Page::loaded(nothing_found(), Vec::new());
        open_page(state, page, &busy.filter, tx);
    }
    take_outcome(state, result, tx);
    true
}

/// Runs what work off the UI thread answered, or shows its rows or why it failed.
fn take_outcome(state: &mut State, result: anyhow::Result<Outcome>, tx: &mut Tx) {
    match result {
        Ok(Outcome::Run(action)) => close_and_run(state, &action, tx),
        Ok(Outcome::Rows(rows)) => fill_page(state, rows, tx),
        Err(error) => show_error(state, &error),
    }
}

pub(crate) fn show_error(state: &mut State, error: &anyhow::Error) {
    state.palette.open = true;
    state.palette.error = Some(format!("{error:#}"));
}

/// What a page that loads no rows says.
pub(crate) fn nothing_found() -> WhenEmpty {
    WhenEmpty::Error("Nothing found".to_owned())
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
        Some(row_action) if tray => run_action(state, &row_action.action, tx),
        _ if tray && !action.takes_command_enter() => {}
        _ => close_and_run(state, action, tx),
    }
}

fn close_and_run(state: &mut State, action: &Action, tx: &mut Tx) {
    state.palette.open = false;
    run_action(state, action, tx);
}

pub(crate) fn run_action(state: &mut State, action: &Action, tx: &mut Tx) {
    match action {
        Action::Command(command) => run_command(state, *command, tx),
        Action::Jump(root) => open_project(state, root.clone()),
        Action::SwitchProject(project, _) => state.workspace.select_project(*project),
        Action::SwitchTab(project, tab, _) => {
            state.workspace.select_project(*project);
            state.workspace.select_tab(*tab);
        }
        Action::RestartTray(index, _) => tray_action(state, *index, Some("restart")),
        Action::StopTray(index, _) => tray_action(state, *index, Some("stop")),
        Action::CreateWorktree(branch) => create_worktree(state, branch),
        Action::ListWorktrees(_, filter) => list_project_worktrees(state, filter, tx),
        Action::Worktrees(root) => list_worktrees(
            state,
            root.clone(),
            WhenEmpty::Run(Action::Jump(root.clone())),
            "",
            tx,
        ),
        Action::Run(command) => open_tab(state, &history::flattened(command), Some(command), None),
        Action::Tray(command) => open_tray(state, command),
        Action::Plugin(call) => plugins::invoke(state, call, tx),
        Action::Effects(_, effects) => plugins::run_effects(state, effects, tx),
    }
}

/// Opens the command centre on the active project's worktrees, filtered by `filter`.
pub(crate) fn list_project_worktrees(state: &mut State, filter: &str, tx: &mut Tx) {
    if let Some(root) = state.active_root() {
        state.palette.open = true;
        let when_empty = no_worktrees(&root);
        list_worktrees(state, root, when_empty, filter, tx);
    }
}

fn list_worktrees(
    state: &mut State,
    root: PathBuf,
    when_empty: WhenEmpty,
    filter: &str,
    tx: &mut Tx,
) {
    let shell = state.config.shell.clone();
    let pending = spawn_waking(state.waker.clone(), move || {
        let worktrees = jump::worktrees(&shell, &root, LOOKUP_TIMEOUT).log_err("wt list");
        let rows = worktrees.unwrap_or_default().into_iter().map(worktree_row);
        Ok(Outcome::Rows(rows.collect()))
    });
    let page = Page {
        pending: Some(pending),
        ..worktrees_page(when_empty, Vec::new())
    };
    open_page(state, page, filter, tx);
}

pub(crate) fn poll_page(state: &mut State, tx: &mut Tx) -> bool {
    if !state.palette.open {
        state.palette.page = None;
        return false;
    }
    let Some(page) = &mut state.palette.page else {
        return false;
    };
    let Some(answer) = take_answer(&mut page.pending) else {
        return false;
    };
    take_outcome(state, answer, tx);
    true
}

/// Gives the page its rows, or does what the page does without any.
fn fill_page(state: &mut State, rows: Vec<PageRow>, tx: &mut Tx) {
    let Some(page) = &mut state.palette.page else {
        return;
    };
    if !rows.is_empty() {
        page.rows = rows;
        return;
    }
    match page.when_empty.clone() {
        WhenEmpty::Run(action) => close_and_run(state, &action, tx),
        WhenEmpty::Error(error) => state.palette.error = Some(error),
    }
}

/// Whether the key was one of the list's; typing edits the palette's input, which filters it.
fn page_key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    let last = state.visible_rows().len().saturating_sub(1);
    match event.key {
        Key::Escape => state.palette.open = false,
        Key::Up => state.palette.selected = state.palette.selected.min(last).saturating_sub(1),
        Key::Down => state.palette.selected = (state.palette.selected + 1).min(last),
        Key::Enter => open_page_row(state, state.palette.selected.min(last), tx),
        _ => return false,
    }
    true
}

fn open_page_row(state: &mut State, index: usize, tx: &mut Tx) {
    let Some(action) = state
        .visible_rows()
        .get(index)
        .map(|visible| visible.row.action.clone())
    else {
        return;
    };
    close_and_run(state, &action, tx);
}

fn palette_key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    // A key's own modifiers win should `on_modifiers` miss a change, which would leave every
    // run row in the tray.
    state.command_held = event.mods.cmd;
    if state.palette.busy.is_some() {
        if event.key == Key::Escape {
            state.palette.busy = None;
            state.palette.open = false;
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
        (Key::Escape, _) => state.palette.open = false,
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
            let before = rank_page(&page.rows, before.trim());
            let selected = before.get(palette.selected.min(before.len().saturating_sub(1)))?;
            rank_page(&page.rows, palette.edit.text.trim())
                .iter()
                .position(|visible| std::ptr::eq(visible.row, selected.row))
        })
        .unwrap_or(0);
    true
}

/// Looks the command centre's query up with the jump command once typing pauses.
pub(crate) fn poll_jump(state: &mut State, now: f64, tx: &mut Tx) -> bool {
    let Some(command) = &state.config.jump_command else {
        return false;
    };
    let query = match Query::of(&state.palette.edit.text) {
        Query::Search(query) if state.palette.open => query,
        _ => "",
    };
    state.palette.jump.poll(query, now, tx, |query, cancel| {
        let (shell, command) = (state.config.shell.clone(), command.clone());
        spawn_waking(state.waker.clone(), move || {
            jump::lookup(&shell, &command, &query, LOOKUP_TIMEOUT, &cancel)
                .log_err("jump command")
                .flatten()
        })
    })
}

/// Emboldens the matched characters of `shown` and dims what follows its label. `positions`
/// count the lowercased text's characters, so text whose lowercase has another length goes
/// without emphasis.
fn highlight(theme: &tok::Theme, shown: &str, label_len: usize, positions: &[usize]) -> Vec<Span> {
    let same_length = shown.to_lowercase().chars().count() == shown.chars().count();
    shown
        .char_indices()
        .enumerate()
        .filter_map(|(index, (byte, char))| {
            let matched = same_length && positions.contains(&index);
            let detail = byte >= label_len;
            (matched || detail).then(|| {
                let span = Span::new(byte, byte + char.len_utf8());
                let span = if matched { span.bold() } else { span };
                if detail {
                    span.color(theme.text_secondary)
                } else {
                    span
                }
            })
        })
        .collect()
}

fn enter_hint(theme: &tok::Theme, hint: Option<&str>) -> Option<El> {
    hint.map(|hint| text(hint).key("palette-enter").color(theme.text_secondary))
}

/// Selects on moving, not on entering, so rows that arrive under a still pointer don't take it.
fn select_on_pointer_move(index: usize) -> impl Fn(&mut State, PointerPress) {
    move |state, _| state.palette.selected = index
}

pub(crate) fn view(state: &State, theme: &tok::Theme) -> Option<El> {
    let pill =
        |key, label: &str, active, marker| crate::view::pill(theme, key, label, active, marker);
    state.palette.open.then(|| {
        let rows = state.palette_rows(state.command_held);
        let plugins = state.fleet.plugins();
        let (return_key, command_return) = (chord_hint("enter"), chord_hint("mod+enter"));
        let elements: Vec<El> = if let Some(busy) = &state.palette.busy {
            vec![pill("palette-0".to_owned(), &busy.label, false, None).w_full()]
        } else if let Some(page) = &state.palette.page {
            let visible = state.visible_rows();
            let selected = state.palette.selected.min(visible.len().saturating_sub(1));
            let placeholder = page
                .pending
                .is_some()
                .then(|| pill("palette-0".to_owned(), &page.loading, false, None).w_full());
            let page_rows = visible.iter().enumerate().map(|(index, visible)| {
                let label_len = visible.row.label.len();
                let spans = highlight(theme, &visible.shown, label_len, &visible.positions);
                crate::view::pill_spans(
                    theme,
                    format!("palette-{index}"),
                    &visible.shown,
                    index == selected,
                    None,
                    spans,
                )
                .children(enter_hint(
                    theme,
                    (index == selected).then_some(return_key.as_str()),
                ))
                .justify_between()
                .w_full()
                .on_pointer_move(select_on_pointer_move(index))
                .on_press_tx(move |state: &mut State, tx: &mut Tx| open_page_row(state, index, tx))
            });
            placeholder.into_iter().chain(page_rows).collect()
        } else {
            let selected = state
                .palette
                .selected
                .min(rows.actions.len().saturating_sub(1));
            rows.actions
                .iter()
                .enumerate()
                .map(|(index, action)| {
                    let is_selected = index == selected;
                    let hint = match action {
                        Action::Command(command) => command.hint(),
                        _ => None,
                    };
                    let alternative = (is_selected && !state.command_held)
                        .then(|| match action {
                            Action::Run(_) => Some("in the tray".to_owned()),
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
                        .children(hint.map(|hint| {
                            text(hint)
                                .key("palette-shortcut")
                                .color(theme.text_secondary)
                        }))
                        .children(enter_hint(theme, enter));
                    let label = action.label(&state.config.working_directory);
                    col()
                        .key(format!("palette-{index}"))
                        .w_full()
                        .radius(6.0)
                        .fill(if is_selected {
                            theme.control_off
                        } else {
                            Color::TRANSPARENT
                        })
                        .child(
                            pill(format!("palette-{index}-label"), &label, false, None)
                                .child(shortcuts)
                                .justify_between()
                                .w_full(),
                        )
                        .children(alternative.map(|alternative| {
                            text(alternative)
                                .key("palette-alternative")
                                .font(tok::type_::LABEL)
                                .color(theme.text_secondary)
                                .px(10.0)
                                .pb(4.0)
                        }))
                        .on_pointer_move(select_on_pointer_move(index))
                        .on_press_tx(move |state: &mut State, tx: &mut Tx| {
                            run_palette(state, index, tx.mods().cmd, tx)
                        })
                })
                .collect()
        };
        col()
            .key("palette-layer")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .items_center()
            .pt(PALETTE_TOP)
            .on_press(|state: &mut State| state.palette.open = false)
            .child(
                col()
                    .key("palette")
                    .w(PALETTE_WIDTH)
                    .padding(PALETTE_PADDING)
                    .gap(4.0)
                    .radius(10.0)
                    .fill(theme.card)
                    .border(1.0, theme.card_border)
                    // Keeps clicks between rows from reaching the layer, which closes it.
                    .on_press(|_: &mut State| {})
                    .child(
                        el().w_full()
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
                            })),
                    )
                    .children(state.palette.error.as_deref().map(|error| {
                        text(error)
                            .key("palette-error")
                            .color(rune::color::oklch(0.66, 0.2, 25.0))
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
        palette_actions(query, jump, workspace, config, false, &[])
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
        runtime.pointer_down(4.0, 600.0);
        runtime.pointer_up(4.0, 600.0);
        runtime.frame(3.0 / 60.0);
        runtime.frame(4.0 / 60.0);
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
        runtime.update(|state, _| crate::app::modifiers_changed(state, command()));
        runtime.frame(3.0 / 60.0);
        assert!(runtime.state.command_held);
        assert!(runtime.find("palette-alternative").is_none());
        runtime.update(|state, _| crate::app::modifiers_changed(state, Mods::default()));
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
        runtime.state.palette.jump.query = "site".to_owned();
        runtime.state.palette.jump.found = Some(PathBuf::from("/dev/site"));
        press(&mut runtime, Key::Enter, Mods::default());
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.projects.len(), 2);
        assert_eq!(workspace.projects[1].root, Path::new("/dev/site"));
        assert!(!runtime.state.palette.open);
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

    fn worktree(branch: &str, path: &str) -> PageRow {
        worktree_row(jump::Worktree {
            branch: Some(branch.to_owned()),
            path: PathBuf::from(path),
        })
    }

    fn loaded(rows: Vec<PageRow>) -> Page {
        worktrees_page(
            WhenEmpty::Run(Action::Jump(PathBuf::from("/dev/site"))),
            rows,
        )
    }

    /// The branches the visible worktree rows show.
    fn branches(runtime: &Runtime<State>) -> Vec<String> {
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
        runtime.state.palette.jump.query = "site".to_owned();
        runtime.state.palette.jump.found = Some(PathBuf::from("/dev/site"));
        runtime
    }

    #[test]
    fn the_jump_row_hints_at_worktrees() {
        let mut runtime = jump_runtime();
        runtime.frame(0.0);
        assert!(runtime.find("palette-alternative").is_some());
    }

    #[test]
    fn command_enter_on_the_jump_row_lists_worktrees_and_enter_opens_one() {
        let mut runtime = jump_runtime();
        press(&mut runtime, Key::Enter, command());
        assert!(runtime.state.palette.open);
        assert!(runtime.state.palette.page.is_some());
        let found = vec![
            worktree("main", "/dev/site"),
            worktree("feature", "/dev/site.feature"),
        ];
        runtime.state.palette.page = Some(loaded(found));
        press(&mut runtime, Key::Down, Mods::default());
        press(&mut runtime, Key::Enter, Mods::default());
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.projects.len(), 3);
        assert_eq!(workspace.projects[2].root, Path::new("/dev/site.feature"));
        assert!(!runtime.state.palette.open);
    }

    #[test]
    fn an_open_worktree_is_selected_rather_than_reopened() {
        let mut runtime = jump_runtime();
        let root = runtime.state.workspace.projects[1].root.clone();
        runtime.state.palette.page = Some(loaded(vec![worktree_row(jump::Worktree {
            branch: None,
            path: root,
        })]));
        press(&mut runtime, Key::Enter, Mods::default());
        assert_eq!(runtime.state.workspace.projects.len(), 2);
        assert_eq!(runtime.state.workspace.active, 1);
        assert!(!runtime.state.palette.open);
    }

    #[test]
    fn entering_worktree_mode_clears_the_query_and_typing_filters_the_list() {
        let mut runtime = jump_runtime();
        press(&mut runtime, Key::Enter, command());
        assert_eq!(runtime.state.palette.edit.text, "");
        runtime.state.palette.page = Some(loaded(vec![
            worktree("main", "/dev/site"),
            worktree("feature", "/dev/site.feature"),
            worktree("redesign", "/dev/site.redesign"),
        ]));
        press(&mut runtime, Key::Text("rdsn".into()), Mods::default());
        assert_eq!(branches(&runtime), ["redesign"]);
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
        runtime.state.palette.page = Some(loaded(vec![
            worktree("main", site.to_str().unwrap()),
            worktree("feature", &format!("{}.feature", site.display())),
        ]));
        press(&mut runtime, Key::Text(hidden.clone()), Mods::default());
        assert_eq!(branches(&runtime), Vec::<String>::new(), "{hidden}");
    }

    fn page_row(label: &str, keywords: &[&str]) -> PageRow {
        PageRow {
            label: label.to_owned(),
            detail: None,
            keywords: keywords.iter().map(|&word| word.to_owned()).collect(),
            action: Action::Run(label.to_owned()),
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
        runtime.state.palette.page = Some(loaded(vec![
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
        runtime.state.palette.page = Some(loaded(vec![page_row("redesign", &[])]));
        press(&mut runtime, Key::Text("rdsn".into()), Mods::default());
        assert_eq!(runtime.state.visible_rows()[0].positions, [0, 2, 4, 7]);
    }

    #[test]
    fn the_page_selection_follows_its_row_while_it_still_matches() {
        let mut runtime = palette_runtime();
        runtime.state.palette.page = Some(loaded(vec![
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
        runtime.state.palette.page = Some(loaded(vec![worktree("main", "/dev/site")]));
        press(&mut runtime, Key::Text("zzz".into()), Mods::default());
        press(&mut runtime, Key::Enter, Mods::default());
        assert!(runtime.state.palette.open);
        assert_eq!(runtime.state.workspace.projects.len(), 2);
    }

    #[test]
    fn no_worktrees_falls_back_to_opening_the_jump_target() {
        let mut runtime = jump_runtime();
        let (sender, receiver) = mpsc::channel();
        runtime.state.palette.page = Some(Page {
            when_empty: WhenEmpty::Run(Action::Jump(PathBuf::from("/dev/elsewhere"))),
            pending: Some(receiver),
            ..loaded(Vec::new())
        });
        assert!(!poll_page(&mut runtime.state, &mut Tx::default()));
        assert!(runtime.state.palette.open);
        sender.send(Ok(Outcome::Rows(Vec::new()))).unwrap();
        assert!(poll_page(&mut runtime.state, &mut Tx::default()));
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.projects[2].root, Path::new("/dev/elsewhere"));
        assert!(!runtime.state.palette.open);
    }

    #[test]
    fn closing_the_palette_while_worktrees_load_does_not_open_a_project() {
        let mut runtime = jump_runtime();
        let (sender, receiver) = mpsc::channel();
        press(&mut runtime, Key::Enter, command());
        if let Some(page) = &mut runtime.state.palette.page {
            page.when_empty = WhenEmpty::Run(Action::Jump(PathBuf::from("/dev/elsewhere")));
            page.pending = Some(receiver);
        }
        press(&mut runtime, Key::Escape, Mods::default());
        // The poll after Escape may already have dropped the page, and with it the receiver.
        sender.send(Ok(Outcome::Rows(Vec::new()))).ok();
        poll_page(&mut runtime.state, &mut Tx::default());
        assert_eq!(runtime.state.workspace.projects.len(), 2);
    }

    #[test]
    fn escape_closes_the_worktree_list_and_reopening_resets_it() {
        let mut runtime = jump_runtime();
        press(&mut runtime, Key::Enter, command());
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
    fn a_stale_jump_folder_is_not_offered() {
        let mut runtime = palette_runtime();
        press(&mut runtime, Key::Text("sit".into()), Mods::default());
        runtime.state.palette.jump.query = "si".to_owned();
        runtime.state.palette.jump.found = Some(PathBuf::from("/dev/site"));
        assert_eq!(runtime.state.jump_target(), None);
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
    fn the_wt_prefix_offers_creating_a_worktree_first() {
        let workspace = one_project();
        let create = Action::CreateWorktree("feature-x".to_owned());
        let actions = main_window_actions("wt feature-x", None, &workspace, &Config::default());
        assert_eq!(actions[0], create);
        assert!(actions.contains(&Action::Run("wt feature-x".to_owned())));
        for query in [
            "feature-x",
            "wt",
            "wt ",
            "wt -x",
            "wt two words",
            "wtf x",
            "",
        ] {
            assert!(
                !main_window_actions(query, None, &workspace, &Config::default())
                    .iter()
                    .any(|action| matches!(action, Action::CreateWorktree(_))),
                "{query:?}"
            );
        }
        let none = main_window_actions(
            "wt feature-x",
            None,
            &Workspace::default(),
            &Config::default(),
        );
        assert!(!none.contains(&create));
    }

    #[test]
    fn the_wts_query_offers_listing_the_current_projects_worktrees_first() {
        let workspace = one_project();
        let list = |filter: &str| Action::ListWorktrees("benches".to_owned(), filter.to_owned());
        for (query, filter) in [
            ("wts", ""),
            (" wts ", ""),
            ("wts fea", "fea"),
            ("wts  a b", "a b"),
        ] {
            let actions = main_window_actions(query, None, &workspace, &Config::default());
            assert_eq!(actions[0], list(filter), "{query:?}");
        }
        for query in ["wt", "wtsx", "wtsx a", ""] {
            assert!(
                !main_window_actions(query, None, &workspace, &Config::default())
                    .iter()
                    .any(|action| matches!(action, Action::ListWorktrees(..))),
                "{query:?}"
            );
        }
        let none = main_window_actions("wts", None, &Workspace::default(), &Config::default());
        assert!(!none.contains(&list("")));
        assert_eq!(
            list("fea").label(Path::new("/")),
            "Open a worktree of benches matching “fea”"
        );
    }

    #[test]
    fn enter_on_wts_lists_the_current_projects_worktrees_filtered_and_enter_opens_one() {
        let mut runtime = palette_runtime();
        let root = runtime.state.active_root().unwrap();
        press(&mut runtime, Key::Text("wts feat".into()), Mods::default());
        press(&mut runtime, Key::Enter, Mods::default());
        assert!(runtime.state.palette.open);
        assert_eq!(runtime.state.palette.edit.text, "feat");
        let page = runtime.state.palette.page.as_ref().unwrap();
        assert_eq!(page.when_empty, no_worktrees(&root));
        runtime.state.palette.page = Some(loaded(vec![
            worktree("main", "/dev/site"),
            worktree("feature", "/dev/site.feature"),
        ]));
        assert_eq!(branches(&runtime), ["feature"]);
        press(&mut runtime, Key::Enter, Mods::default());
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.projects.len(), 3);
        assert_eq!(workspace.projects[2].root, Path::new("/dev/site.feature"));
        assert!(!runtime.state.palette.open);
    }

    #[test]
    fn no_worktrees_for_the_current_project_says_so_instead_of_closing() {
        let mut runtime = palette_runtime();
        let (sender, receiver) = mpsc::channel();
        press(&mut runtime, Key::Text("wts".into()), Mods::default());
        press(&mut runtime, Key::Enter, Mods::default());
        if let Some(page) = &mut runtime.state.palette.page {
            page.pending = Some(receiver);
        }
        sender.send(Ok(Outcome::Rows(Vec::new()))).unwrap();
        assert!(poll_page(&mut runtime.state, &mut Tx::default()));
        runtime.invalidate();
        runtime.frame(1.0);
        assert!(runtime.state.palette.open);
        assert_eq!(runtime.state.workspace.projects.len(), 2);
        assert_eq!(runtime.state.workspace.active, 0);
        let error = runtime.state.palette.error.as_deref().unwrap();
        assert!(error.starts_with("No worktrees found in "), "{error}");
        assert!(runtime.find("palette-error").is_some());
    }

    #[test]
    fn worktree_commands_are_searchable_only_with_a_project() {
        for (query, command) in [
            ("open worktree", Command::OpenWorktree),
            ("create worktree", Command::CreateWorktree),
        ] {
            let action = Action::Command(command);
            let actions = main_window_actions(query, None, &one_project(), &Config::default());
            assert!(actions.contains(&action), "{query}");
            let none = main_window_actions(query, None, &Workspace::default(), &Config::default());
            assert!(!none.contains(&action), "{query}");
            assert!(
                !main_window_actions("", None, &one_project(), &Config::default())
                    .contains(&action)
            );
        }
    }

    #[test]
    fn the_open_worktree_command_lists_the_current_projects_worktrees() {
        let mut runtime = workspace_runtime();
        let root = runtime.state.active_root().unwrap();
        let mut tx = Tx::default();
        run_command(&mut runtime.state, Command::OpenWorktree, &mut tx);
        assert!(runtime.state.palette.open);
        let page = runtime.state.palette.page.as_ref().unwrap();
        assert_eq!(page.when_empty, no_worktrees(&root));
    }

    #[test]
    fn the_create_worktree_command_opens_the_command_centre_with_wt_typed() {
        let mut runtime = palette_runtime();
        press(
            &mut runtime,
            Key::Text("create worktree".into()),
            Mods::default(),
        );
        press(&mut runtime, Key::Enter, Mods::default());
        assert!(runtime.state.palette.open);
        assert_eq!(runtime.state.palette.edit.text, "wt ");
        assert_eq!(runtime.state.palette.edit.range(), (3, 3));
        press(&mut runtime, Key::Text("feature-x".into()), Mods::default());
        assert_eq!(
            runtime.state.palette_rows(false).actions[0],
            Action::CreateWorktree("feature-x".to_owned())
        );
    }

    fn create_worktree_from_palette(shell: PathBuf, branch: &str) -> Runtime<State> {
        let mut state = workspace_state();
        state.config.shell = shell;
        state.workspace.projects[0].root = std::env::temp_dir();
        let mut runtime = runtime_with(state);
        press_command(&mut runtime, Command::Palette);
        press(
            &mut runtime,
            Key::Text(format!("wt {branch}")),
            Mods::default(),
        );
        press(&mut runtime, Key::Enter, Mods::default());
        runtime
    }

    fn poll_until_created(runtime: &mut Runtime<State>) {
        frame_until(runtime, "the worktree creation to end", |runtime| {
            runtime.state.palette.busy.is_none()
        });
    }

    #[test]
    fn creating_a_worktree_runs_wt_switch_and_opens_the_result_as_a_project() {
        let created = tempfile::tempdir().unwrap();
        let (_directory, shell, record) = stub_shell(&format!(
            "echo '{{\"path\":\"{}\"}}'",
            created.path().display()
        ));
        let mut runtime = create_worktree_from_palette(shell, "feature-x");
        assert!(runtime.state.palette.open);
        assert!(runtime.find("palette-0").is_some());
        poll_until_created(&mut runtime);
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.projects.len(), 3);
        assert_eq!(workspace.active, 2);
        assert_eq!(workspace.projects[2].root, created.path());
        assert!(!runtime.state.palette.open);
        let args = std::fs::read_to_string(record).unwrap();
        assert!(
            args.contains("wt switch --create --no-cd --format=json \"$@\""),
            "{args}"
        );
        assert!(args.contains("benches\nfeature-x\n"));
    }

    #[test]
    fn a_refused_worktree_keeps_the_command_centre_open_with_the_reason() {
        let (_directory, shell, _) =
            stub_shell("echo '✗ Branch feature-x already exists' >&2; exit 1");
        let mut runtime = create_worktree_from_palette(shell, "feature-x");
        poll_until_created(&mut runtime);
        runtime.frame(1000.0);
        assert_eq!(runtime.state.workspace.projects.len(), 2);
        assert!(runtime.state.palette.open);
        assert_eq!(
            runtime.state.palette.error.as_deref(),
            Some("✗ Branch feature-x already exists")
        );
        assert!(runtime.find("palette-error").is_some());
    }

    #[test]
    fn escape_cancels_a_running_worktree_creation_without_opening_a_project() {
        let pids = tempfile::tempdir().unwrap();
        let pid_file = pids.path().join("pid");
        let (_directory, shell, _) = stub_shell(&format!(
            "echo $$ > '{}'; echo '{{\"path\":\"/tmp\"}}'; sleep 30",
            pid_file.display()
        ));
        let mut runtime = create_worktree_from_palette(shell, "feature-x");
        let pid = wait_for_pid(&pid_file);
        press(&mut runtime, Key::Escape, Mods::default());
        assert!(runtime.state.palette.busy.is_none());
        assert!(!runtime.state.palette.open);
        wait_for_pid_exit(pid, Duration::from_secs(15), "wt");
        runtime.frame(1000.0);
        assert_eq!(runtime.state.workspace.projects.len(), 2);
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
        wait_for_pid_exit(pid, LOOKUP_TIMEOUT / 2, "lookup");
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
    fn a_bang_query_skips_the_jump_lookup() {
        let mut state = workspace_state();
        state.config.jump_command = Some("j".to_owned());
        let mut runtime = runtime_with(state);
        press_command(&mut runtime, Command::Palette);
        press(&mut runtime, Key::Text("!site".into()), Mods::default());
        runtime.frame(0.5);
        assert!(runtime.state.palette.jump.due.is_none());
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
            palette_actions(query, None, &workspace, &Config::default(), torn_off, &[])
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
}
