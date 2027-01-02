//! The command centre's state and rows, apart from the window it is open in.

use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, TryRecvError};
use std::time::Duration;

use benches_core::config::Config;
use benches_core::history;
use benches_core::plugins::Plugin;
use benches_core::process::Cancel;
use rune::{TextEdit, Tx, WakeKey};

use benches_model::action::{
    Action, Match, PageRow, PluginCall, Query, QueryRows, VisibleRow, fuzzy_match, rank_page,
};
use benches_model::contributions::{self, Here, ProjectFiles};
use benches_model::keymap::COMMANDS;
use benches_model::work::{CancelOnDrop, Lookup, try_answer};
use benches_model::workspace::{Project, Workspace};
use benches_plugin::Filter;

/// The input's element key, which focuses it.
pub(crate) const INPUT_KEY: &str = "palette-input";
const FOLDER_LOOKUP: WakeKey = WakeKey::new(1);
const PREFIX_LOOKUP: WakeKey = WakeKey::new(2);
const PAGE_LOOKUP: WakeKey = WakeKey::new(3);
const LOADING_ANIMATION: WakeKey = WakeKey::new(5);
const LOADING_FRAME: Duration = Duration::from_millis(16);

/// What a page that loads no rows says.
const NOTHING_FOUND: &str = "Nothing found";

/// What the command centre shows.
enum Mode {
    /// With the page it closed from until the next poll, as the page comes back should the
    /// action that closed it fail or take a while.
    Closed(Option<Page>),
    /// The rows for what is typed.
    Rows,
    Page(Page),
    /// An action it waits for, and the page that one was run from.
    Busy(Busy, Option<Page>),
}

pub(crate) struct Palette {
    mode: Mode,
    edit: TextEdit,
    selected: usize,
    /// The query `selected` was chosen for.
    selected_query: String,
    /// The folders the jump command and providers found for the query.
    folders: Lookup<String, Vec<PathBuf>>,
    /// The rows a dynamic prefix's plugin answered with, for its call.
    prefix: Lookup<PluginCall, QueryRows>,
    files: ProjectFiles,
    /// Why the last action failed, shown in the command centre until the next edit.
    error: Option<String>,
    /// The login shell's history, newest first, suggested for `!` commands.
    history: Vec<String>,
    history_stamp: history::Stamp,
    history_pending: Option<mpsc::Receiver<Option<history::Loaded>>>,
    /// When the current in-flight palette lookup started, and the latest frame timestamp, for the
    /// phasing bottom border.
    loading_since: Option<f64>,
    loading_now: f64,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            mode: Mode::Closed(None),
            edit: TextEdit::default(),
            selected: 0,
            selected_query: String::new(),
            folders: Lookup::default(),
            prefix: Lookup::default(),
            files: ProjectFiles::default(),
            error: None,
            history: Vec::new(),
            history_stamp: history::Stamp::default(),
            history_pending: None,
            loading_since: None,
            loading_now: 0.0,
        }
    }
}

impl Palette {
    pub(crate) fn is_open(&self) -> bool {
        !matches!(self.mode, Mode::Closed(_))
    }

    /// Opens it on the rows for `text`.
    pub(crate) fn open_with(&mut self, text: &str, tx: &mut Tx) {
        self.set_page(None);
        self.edit = TextEdit::new(text);
        self.selected = 0;
        self.error = None;
        self.files.forget();
        tx.focus(INPUT_KEY, false);
    }

    /// Shows `page` in place of the rows, with `filter` typed.
    pub(crate) fn open_page(&mut self, page: Page, filter: &str, tx: &mut Tx) {
        self.set_page(Some(page));
        self.edit = TextEdit::new(filter);
        self.selected = 0;
        self.selected_query = filter.to_owned();
        self.error = None;
        tx.focus(INPUT_KEY, false);
    }

    /// Closes it for good, ending the action that keeps it busy, whose answer would otherwise
    /// still run.
    pub(crate) fn dismiss(&mut self) {
        self.mode = Mode::Closed(None);
    }

    /// Closes it for an action, keeping the page in case that fails.
    pub(crate) fn close(&mut self) {
        self.mode = Mode::Closed(self.take_page());
    }

    /// Opens it on `page`, or on the rows without one, once the action it waits for is done.
    fn set_page(&mut self, page: Option<Page>) {
        self.mode = match std::mem::replace(&mut self.mode, Mode::Rows) {
            Mode::Busy(busy, _) => Mode::Busy(busy, page),
            _ => page.map_or(Mode::Rows, Mode::Page),
        };
    }

    fn take_page(&mut self) -> Option<Page> {
        match std::mem::replace(&mut self.mode, Mode::Rows) {
            Mode::Rows => None,
            Mode::Closed(page) | Mode::Busy(_, page) => page,
            Mode::Page(page) => Some(page),
        }
    }

    /// The page it shows, or will once the action it waits for is done.
    pub(crate) fn page(&self) -> Option<&Page> {
        match &self.mode {
            Mode::Page(page) | Mode::Busy(_, Some(page)) => Some(page),
            _ => None,
        }
    }

    fn page_mut(&mut self) -> Option<&mut Page> {
        match &mut self.mode {
            Mode::Page(page) | Mode::Busy(_, Some(page)) => Some(page),
            _ => None,
        }
    }

    /// The action it waits for, which takes no keys but Escape.
    pub(crate) fn busy_label(&self) -> Option<&str> {
        match &self.mode {
            Mode::Busy(busy, _) => Some(&busy.label),
            _ => None,
        }
    }

    pub(crate) fn edit(&self) -> &TextEdit {
        &self.edit
    }

    /// For Rune, which edits the text as the input's keys come in.
    pub(crate) fn edit_mut(&mut self) -> &mut TextEdit {
        &mut self.edit
    }

    /// Types `rest` after the text.
    pub(crate) fn complete(&mut self, rest: &str) {
        self.edit.insert(rest);
        self.error = None;
    }

    pub(crate) fn query(&self) -> Query<'_> {
        Query::of(&self.edit.text)
    }

    /// The selected one of `count` rows, which may have become fewer since.
    pub(crate) fn selected(&self, count: usize) -> usize {
        self.selected.min(count.saturating_sub(1))
    }

    pub(crate) fn select(&mut self, index: usize) {
        self.selected = index;
    }

    pub(crate) fn select_previous(&mut self, count: usize) {
        self.selected = self.selected(count).saturating_sub(1);
    }

    pub(crate) fn select_next(&mut self, count: usize) {
        self.selected = self.selected.saturating_add(1);
        self.selected = self.selected(count);
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(crate) fn clear_error(&mut self) {
        self.error = None;
    }

    pub(crate) fn show_error(&mut self, error: &anyhow::Error) {
        if !self.is_open() {
            let page = self.take_page();
            self.set_page(page);
        }
        self.error = Some(format!("{error:#}"));
    }

    pub(crate) fn files(&self) -> &ProjectFiles {
        &self.files
    }

    /// Looks again for the files that plugins' rows depend on.
    pub(crate) fn forget_files(&mut self) {
        self.files.forget();
    }

    /// The folders found for what is typed.
    pub(crate) fn found_folders(&self) -> Vec<&Path> {
        let query = self.query().folder();
        (self.folders.found.iter().flatten())
            .filter(|_| query.is_some() && self.folders.query.as_deref() == query)
            .map(PathBuf::as_path)
            .collect()
    }

    /// Whether the lookup for what is typed has found all it will.
    pub(crate) fn folders_settled(&self) -> bool {
        self.folders.query.as_deref() == self.query().folder()
            && self.folders.found.is_some()
            && self.folders.pending.is_none()
    }

    #[cfg(test)]
    pub(crate) fn folder_lookup(&self) -> &Lookup<String, Vec<PathBuf>> {
        &self.folders
    }

    /// Takes `folders` as what a lookup of `query` found.
    pub(crate) fn set_folders(&mut self, query: &str, folders: Vec<PathBuf>) {
        self.folders.clear();
        self.folders.looked_up(query.to_owned());
        self.folders.found = Some(folders);
    }

    /// What a dynamic prefix's plugin answered, and the call it answered.
    pub(crate) fn prefix_answer(&self) -> Option<(&PluginCall, &QueryRows)> {
        self.prefix.query.as_ref().zip(self.prefix.found.as_ref())
    }

    /// Has the next query ask its dynamic prefix's plugin again.
    pub(crate) fn forget_prefix(&mut self) {
        self.prefix.clear();
    }

    pub(crate) fn history(&self) -> &[String] {
        &self.history
    }

    pub(crate) fn history_stamp(&self) -> &history::Stamp {
        &self.history_stamp
    }

    pub(crate) fn set_history(&mut self, history: Vec<String>) {
        self.history = history;
    }

    /// Takes the history from `loading` once it is there.
    pub(crate) fn await_history(&mut self, loading: mpsc::Receiver<Option<history::Loaded>>) {
        self.history_pending = Some(loading);
    }

    /// How long it has been loading, for its indicator.
    pub(crate) fn loading_for(&self) -> Option<f64> {
        let since = self.loading_since?;
        Some((self.loading_now - since).max(0.0))
    }

    pub(crate) fn is_loading(&self) -> bool {
        self.is_open()
            && (self.folders.pending.is_some()
                || self.prefix.is_active()
                || self.busy_label().is_some()
                || self
                    .page()
                    .is_some_and(|page| page.pending.is_some() || page.lookup.is_active()))
    }

    /// Keeps the command centre busy with `label` until `result` answers, which closing it cancels.
    /// Rows it answers with open as a page filtered by `filter`.
    pub(crate) fn start_busy(
        &mut self,
        label: String,
        filter: &str,
        result: Answer,
        cancel: Cancel,
    ) {
        let busy = Busy {
            label,
            filter: filter.to_owned(),
            result,
            _cancel: CancelOnDrop(cancel),
        };
        self.mode = Mode::Busy(busy, self.take_page());
        self.error = None;
    }

    /// Gives the page its rows, or says it found none, and with `requery`, has that call's plugin
    /// filter them from now on.
    fn fill_page(&mut self, rows: Vec<PageRow>, requery: Option<PluginCall>) {
        let typed = self.edit.text.trim().to_owned();
        let Some(page) = self.page_mut() else { return };
        if requery.is_some() {
            // These rows already answer what is typed.
            page.lookup.looked_up(typed);
        }
        page.requery = requery;
        self.set_page_rows(rows);
    }

    fn set_page_rows(&mut self, rows: Vec<PageRow>) {
        let Some(page) = self.page_mut() else { return };
        let empty = rows.is_empty();
        page.rows = rows;
        if empty {
            self.error = Some(NOTHING_FOUND.to_owned());
        }
    }

    /// The rows the page shows for what is typed.
    pub(crate) fn page_rows(&self) -> Vec<VisibleRow<'_>> {
        (self.page()).map_or_else(Vec::new, |page| page.visible(self.edit.text.trim()))
    }

    /// An edit reorders the rows, so the selection goes back to the top one, except on a page while
    /// the selected row still matches. Checked after the edit lands, as the input applies it only
    /// after its key handler passes the key on.
    pub(crate) fn poll_selection(&mut self) -> bool {
        if self.edit.text == self.selected_query {
            return false;
        }
        let before = std::mem::replace(&mut self.selected_query, self.edit.text.clone());
        let kept = self.page().and_then(|page| {
            let before = page.visible(before.trim());
            let selected = before.get(self.selected(before.len()))?;
            (self.page_rows().iter()).position(|visible| std::ptr::eq(visible.row, selected.row))
        });
        self.selected = kept.unwrap_or(0);
        true
    }

    /// Looks for folders matching the query with `ask`, once typing pauses.
    pub(crate) fn poll_folders(
        &mut self,
        now: f64,
        tx: &mut Tx,
        ask: impl FnOnce(String, Cancel) -> mpsc::Receiver<Option<Vec<PathBuf>>>,
    ) -> bool {
        let query = (self.query().folder())
            .filter(|_| self.is_open())
            .map(str::to_owned);
        self.folders.poll(query, now, FOLDER_LOOKUP, tx, ask)
    }

    /// The query whose dynamic prefix is to be asked for rows, if it has one.
    pub(crate) fn prefix_query(&self) -> Option<&str> {
        match self.query() {
            Query::Search(query) if self.is_open() && self.page().is_none() => Some(query),
            _ => None,
        }
    }

    /// Asks the plugin of the dynamic prefix that the query starts with, which `call` is for, for
    /// rows with `ask`, once typing pauses.
    pub(crate) fn poll_prefix(
        &mut self,
        call: Option<PluginCall>,
        now: f64,
        tx: &mut Tx,
        ask: impl FnOnce(PluginCall, Cancel) -> mpsc::Receiver<Option<QueryRows>>,
    ) -> bool {
        // Once a dynamic prefix answers with host-side filtering, further typing filters its rows
        // locally without asking the plugin again.
        let call = match (&call, self.prefix_answer()) {
            (Some(next), Some((cached, found)))
                if found.filter == Filter::Host && next.same_contribution(cached) =>
            {
                Some(cached.clone())
            }
            _ => call,
        };
        self.prefix.poll(call, now, PREFIX_LOOKUP, tx, ask)
    }

    /// Asks the plugin filtering a page for the rows matching what is typed with `ask`, once
    /// typing pauses.
    pub(crate) fn poll_page_query(
        &mut self,
        now: f64,
        tx: &mut Tx,
        ask: impl FnOnce(&PluginCall, String, Cancel) -> mpsc::Receiver<Option<QueryRows>>,
    ) -> bool {
        if self.page().is_none_or(|page| page.requery.is_none()) {
            return false;
        }
        let query = self.edit.text.trim().to_owned();
        let Some(page) = self.page_mut() else {
            return false;
        };
        let Some(call) = &page.requery else {
            return false;
        };
        let changed = (page.lookup).poll(Some(query), now, PAGE_LOOKUP, tx, |query, cancel| {
            ask(call, query, cancel)
        });
        if let Some(found) = page.lookup.found.take() {
            self.set_page_rows(found.rows);
            self.selected = 0;
        }
        changed
    }

    /// Shows the rows `answer` has or why it failed, or hands back the action to run.
    fn take_answer(&mut self, answer: anyhow::Result<Outcome>) -> Polled {
        match answer {
            Ok(Outcome::Run(action)) => return Polled::Run(Box::new(action)),
            Ok(Outcome::Rows { rows, requery }) => self.fill_page(rows, requery),
            Err(error) => self.show_error(&error),
        }
        Polled::Changed
    }

    /// Takes what the page loading answers.
    pub(crate) fn poll_page(&mut self) -> Polled {
        if let Mode::Closed(page) = &mut self.mode {
            *page = None;
        }
        let Some(page) = self.page_mut() else {
            return Polled::Unchanged;
        };
        let Some(answer) = page.pending.as_ref().and_then(try_answer) else {
            return Polled::Unchanged;
        };
        page.pending = None;
        self.take_answer(answer)
    }

    /// Takes what the action it waits for answers, opening a page for rows.
    pub(crate) fn poll_busy(&mut self, tx: &mut Tx) -> Polled {
        let Mode::Busy(busy, _) = &self.mode else {
            return Polled::Unchanged;
        };
        let Some(answer) = try_answer(&busy.result) else {
            return Polled::Unchanged;
        };
        let filter = busy.filter.clone();
        let page = self.take_page();
        self.set_page(page);
        if matches!(answer, Ok(Outcome::Rows { .. })) {
            self.open_page(Page::loaded(Vec::new()), &filter, tx);
        }
        self.take_answer(answer)
    }

    pub(crate) fn poll_history(&mut self) -> bool {
        let Some(pending) = &self.history_pending else {
            return false;
        };
        let found = match pending.try_recv() {
            Err(TryRecvError::Empty) => return false,
            found => found.ok().flatten(),
        };
        self.history_pending = None;
        let Some((stamp, found)) = found else {
            return false;
        };
        self.history_stamp = stamp;
        self.history = found;
        // The rows change under the selection, so it goes back to the top one rather than pointing
        // at a different command.
        self.selected = 0;
        true
    }

    /// Advances the loading indicator while any async lookup or invoke is in flight.
    pub(crate) fn poll_loading(&mut self, now: f64, tx: &mut Tx) -> bool {
        if self.is_loading() {
            self.loading_since.get_or_insert(now);
            self.loading_now = now;
            tx.wake_after_key(LOADING_ANIMATION, LOADING_FRAME);
            true
        } else if self.loading_since.take().is_some() {
            tx.cancel_wake(LOADING_ANIMATION);
            true
        } else {
            false
        }
    }
}

/// What polling the command centre's work came to.
pub(crate) enum Polled {
    Unchanged,
    Changed,
    /// Closes the command centre and runs this.
    Run(Box<Action>),
}

pub(crate) struct Rows {
    pub(crate) actions: Vec<Action>,
    /// For a `!` command, the input's text completed with the newest history entry it starts,
    /// as fish suggests it.
    pub(crate) ghost: Option<String>,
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

/// A long-running action off the UI thread, which keeps the command centre open until it
/// answers.
struct Busy {
    label: String,
    /// Typed into a page should the action answer with rows.
    filter: String,
    result: Answer,
    _cancel: CancelOnDrop,
}

/// A list the command centre shows in place of its rows, filtered by the input, such as the
/// rows a plugin answers with.
pub(crate) struct Page {
    /// Shown until `pending` answers.
    loading: String,
    pending: Option<Answer>,
    rows: Vec<PageRow>,
    /// The call whose plugin filters the rows, asked again with what is typed.
    requery: Option<PluginCall>,
    /// The rows the plugin answers for the text typed.
    lookup: Lookup<String, QueryRows>,
    _cancel: CancelOnDrop,
}

impl Page {
    /// A page with its rows already.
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

    /// A page that says `loading` until `pending` answers, which dropping it cancels.
    pub(crate) fn loading(loading: String, pending: Answer, cancel: Cancel) -> Self {
        Self {
            loading,
            pending: Some(pending),
            _cancel: CancelOnDrop(cancel),
            ..Self::loaded(Vec::new())
        }
    }

    /// What it says while it loads.
    pub(crate) fn loading_label(&self) -> Option<&str> {
        self.pending.is_some().then_some(self.loading.as_str())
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

fn letters_in_order(label: &str, query: &str) -> bool {
    let label = label.to_lowercase();
    let mut letters = label.chars();
    query
        .to_lowercase()
        .chars()
        .all(|wanted| letters.any(|letter| letter == wanted))
}

/// Open projects and tabs whose names contain the query's letters in order, as switch actions
/// paired with their names. A found folder's project is left out, as that folder's action opens
/// it.
fn switch_actions(query: &str, folders: &[&Path], workspace: &Workspace) -> Vec<(String, Action)> {
    let mut found = Vec::new();
    for (index, project) in workspace.projects().iter().enumerate() {
        if !folders.contains(&project.root()) {
            found.push((
                project.name().to_owned(),
                Action::SwitchProject(index, project.name().to_owned()),
            ));
        }
        for (tab_index, tab) in project.tabs().iter().enumerate() {
            let name = format!("{} ({})", tab.label(), project.name());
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
    let mut actions = contributions::prefix_actions(query.trim_start(), answered, plugins, here);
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
    let from_plugins = contributions::command_actions(plugins, here)
        .into_iter()
        .map(|(_, action)| action)
        .chain(contributions::panel_actions(plugins, here))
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
    let tray = workspace.project().map_or(&[][..], Project::tray);
    for (index, tab) in tray.iter().enumerate() {
        let restart = Action::RestartTray(index, tab.label().to_owned());
        let stop = Action::StopTray(index, tab.label().to_owned());
        let stoppable = tab.is_running();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loaded_history_replaces_the_previous_one_and_selects_the_top_row() {
        let mut palette = Palette::default();
        palette.set_history(vec!["ls".to_owned()]);
        palette.select(1);
        let (sender, receiver) = mpsc::channel();
        palette.await_history(receiver);
        assert!(!palette.poll_history());
        sender
            .send(Some((history::Stamp::default(), vec!["htop".to_owned()])))
            .unwrap();
        assert!(palette.poll_history());
        assert_eq!(palette.history, ["htop"]);
        assert_eq!(palette.selected, 0);
        assert!(palette.history_pending.is_none());
    }

    #[test]
    fn an_unchanged_or_failed_load_keeps_the_history() {
        let mut palette = Palette::default();
        palette.set_history(vec!["ls".to_owned()]);
        for answer in [Some(None), None] {
            let (sender, receiver) = mpsc::channel();
            palette.await_history(receiver);
            if let Some(answer) = answer {
                sender.send(answer).unwrap();
            }
            drop(sender);
            assert!(!palette.poll_history());
            assert!(palette.history_pending.is_none());
            assert_eq!(palette.history, ["ls"]);
        }
    }

    fn page(label: &str) -> Page {
        Page::loaded(vec![PageRow {
            label: label.to_owned(),
            detail: None,
            keywords: Vec::new(),
            action: Action::Run(label.to_owned()),
            alternative: None,
        }])
    }

    fn shown(palette: &Palette) -> Vec<String> {
        (palette.page_rows().iter())
            .map(|visible| visible.row.label.clone())
            .collect()
    }

    #[test]
    fn a_page_comes_back_when_the_action_run_from_it_fails() {
        let mut palette = Palette::default();
        palette.open_page(page("main"), "", &mut Tx::default());
        palette.close();
        assert!(!palette.is_open());
        palette.show_error(&anyhow::anyhow!("it failed at once"));
        assert_eq!(shown(&palette), ["main"]);

        palette.close();
        let (sender, receiver) = mpsc::channel();
        palette.start_busy("Working…".to_owned(), "", receiver, Cancel::default());
        assert!(matches!(
            palette.poll_busy(&mut Tx::default()),
            Polled::Unchanged
        ));
        sender
            .send(Err(anyhow::anyhow!("it failed later")))
            .unwrap();
        assert!(matches!(
            palette.poll_busy(&mut Tx::default()),
            Polled::Changed
        ));
        assert!(palette.is_open() && palette.busy_label().is_none());
        assert_eq!(shown(&palette), ["main"]);
    }

    #[test]
    fn a_page_is_gone_once_a_poll_finds_the_command_centre_closed() {
        let mut palette = Palette::default();
        palette.open_page(page("main"), "", &mut Tx::default());
        palette.close();
        assert!(matches!(palette.poll_page(), Polled::Unchanged));
        palette.show_error(&anyhow::anyhow!("another action failed"));
        assert!(palette.is_open() && palette.page().is_none());
    }
}
