//! The command centre's state and rows, apart from the window it is open in.

use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use benches_core::config::Config;
use benches_core::history;
use benches_core::plugins::Plugin;
use benches_core::process::Cancel;
use rune::{TextEdit, Tx};

use benches_model::action::{
    Action, Match, PageRow, PluginCall, QueryRows, VisibleRow, fuzzy_match, rank_page,
};
use benches_model::contributions::{self, Here, ProjectFiles};
use benches_model::keymap::COMMANDS;
use benches_model::work::{CancelOnDrop, Lookup};
use benches_model::workspace::{Status, Workspace};

/// What a page that loads no rows says.
pub(crate) const NOTHING_FOUND: &str = "Nothing found";

#[derive(Default)]
pub(crate) struct Palette {
    pub(crate) edit: TextEdit,
    pub(crate) open: bool,
    pub(crate) selected: usize,
    /// The query `selected` was chosen for.
    pub(crate) selected_query: String,
    /// The folders the jump command and providers found for the query.
    pub(crate) folders: Lookup<String, Vec<PathBuf>>,
    /// The rows a dynamic prefix's plugin answered with, for its call.
    pub(crate) prefix: Lookup<PluginCall, QueryRows>,
    pub(crate) files: ProjectFiles,
    pub(crate) page: Option<Page>,
    pub(crate) busy: Option<Busy>,
    /// Why the last action failed, shown in the command centre until the next edit.
    pub(crate) error: Option<String>,
    /// The login shell's history, newest first, suggested for `!` commands.
    pub(crate) history: Vec<String>,
    pub(crate) history_stamp: history::Stamp,
    pub(crate) history_pending: Option<mpsc::Receiver<Option<history::Loaded>>>,
    /// When the current in-flight palette lookup started, and the latest frame timestamp, for the
    /// phasing bottom border.
    pub(crate) loading_since: Option<f64>,
    pub(crate) loading_now: f64,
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

    pub(crate) fn set_page_rows(&mut self, rows: Vec<PageRow>) {
        let Some(page) = &mut self.page else { return };
        if rows.is_empty() {
            self.error = Some(NOTHING_FOUND.to_owned());
        }
        page.rows = rows;
    }

    pub(crate) fn show_error(&mut self, error: &anyhow::Error) {
        self.open = true;
        self.error = Some(format!("{error:#}"));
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
        self.busy = Some(Busy {
            label,
            filter: filter.to_owned(),
            result,
            _cancel: CancelOnDrop(cancel),
        });
        self.open = true;
        self.error = None;
    }

    /// Shows `page` in place of the command centre's rows, with `filter` typed.
    pub(crate) fn open_page(&mut self, page: Page, filter: &str, tx: &mut Tx) {
        self.page = Some(page);
        self.open = true;
        self.edit = TextEdit::new(filter);
        self.selected = 0;
        self.selected_query = filter.to_owned();
        self.error = None;
        tx.focus("palette-input", false);
    }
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
pub(crate) struct Busy {
    pub(crate) label: String,
    /// Typed into a page should the action answer with rows.
    pub(crate) filter: String,
    pub(crate) result: Answer,
    pub(crate) _cancel: CancelOnDrop,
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
    pub(crate) fn visible(&self, query: &str) -> Vec<VisibleRow<'_>> {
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
