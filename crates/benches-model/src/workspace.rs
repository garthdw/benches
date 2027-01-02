use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::dock::Dock;
use benches_core::config::Side;
use benches_core::grid::Grid;
use benches_core::protocol::{ProgramState, Progress, Visibility};
use benches_core::session::{Attention, Retarget, Session};
use benches_widgets::split::{Edge, Layout};

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Running,
    /// Ended by a stop the user asked for.
    Stopped,
    /// Ended on its own with success.
    Exited,
    /// Ended on its own with a failure, or never started; says why.
    Failed(String),
}

pub struct Tab {
    /// What the tab runs, shown until the program sets a title of its own.
    title: String,
    program_title: Option<String>,
    progress: Option<Progress>,
    program_state: Option<ProgramState>,
    /// When the program last reported another state, so that the change animates once.
    state_changed: Option<Instant>,
    /// What a restart runs; `None` is the launch shell.
    command: Option<String>,
    /// Where the process started, so a restart runs there again.
    cwd: Option<PathBuf>,
    session: Session,
    /// Absent for placeholders and fixtures, which have no process to wake the window.
    retarget: Option<Retarget>,
    status: Status,
    /// Respawn once the stopped process has exited, so the new one can take its port.
    restart: bool,
    /// The last command the shell reported finishing exited non-zero.
    command_failed: bool,
    /// For an editor showing a clicked file, the session it was clicked in, which is shown again
    /// once the editor exits and its tab closes.
    opened_from: Option<u64>,
    stopping: bool,
}

impl Tab {
    pub fn new(title: &str, session: Session) -> Self {
        Self {
            title: title.to_owned(),
            program_title: None,
            progress: None,
            program_state: None,
            state_changed: None,
            command: None,
            cwd: None,
            session,
            retarget: None,
            status: Status::Running,
            restart: false,
            command_failed: false,
            opened_from: None,
            stopping: false,
        }
    }

    /// What the tab runs, shown until the program sets a title of its own.
    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn program_title(&self) -> Option<&str> {
        self.program_title.as_deref()
    }

    pub fn progress(&self) -> Option<Progress> {
        self.progress
    }

    pub fn program_state(&self) -> Option<ProgramState> {
        self.program_state
    }

    pub fn state_changed(&self) -> Option<Instant> {
        self.state_changed
    }

    pub fn command(&self) -> Option<&str> {
        self.command.as_deref()
    }

    pub fn cwd(&self) -> Option<&Path> {
        self.cwd.as_deref()
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    /// Whether to start it again now that it has exited.
    pub fn awaits_restart(&self) -> bool {
        self.restart
    }

    pub fn command_failed(&self) -> bool {
        self.command_failed
    }

    pub fn opened_from(&self) -> Option<u64> {
        self.opened_from
    }

    /// Has the tab run `command`, or the launch shell without one, when it starts again.
    pub fn set_command(&mut self, command: Option<&str>) {
        self.command = command.map(str::to_owned);
    }

    pub fn set_cwd(&mut self, cwd: &Path) {
        self.cwd = Some(cwd.to_owned());
    }

    pub fn set_retarget(&mut self, retarget: Retarget) {
        self.retarget = Some(retarget);
    }

    pub fn set_opened_from(&mut self, session: u64) {
        self.opened_from = Some(session);
    }

    /// Shows the title the program set, until it sets an empty one.
    pub fn set_program_title(&mut self, title: String) {
        self.program_title = Some(title).filter(|title| !title.is_empty());
    }

    pub fn set_progress(&mut self, progress: Option<Progress>) {
        self.progress = progress;
    }

    /// Takes what the program says it is doing, which animates if it changed just now.
    pub fn set_program_state(&mut self, state: Option<ProgramState>, changed: Option<Instant>) {
        self.program_state = state;
        self.state_changed = changed;
    }

    /// Takes how the shell's last command ended, and answers whether that is news.
    pub fn command_finished(&mut self, failed: bool) -> bool {
        std::mem::replace(&mut self.command_failed, failed) != failed
    }

    pub fn label(&self) -> &str {
        self.program_title.as_deref().unwrap_or(&self.title)
    }

    pub fn exited(&mut self, status: ExitStatus) {
        self.status = if self.stopping {
            Status::Stopped
        } else if status.success() {
            Status::Exited
        } else if let Some(code) = status.code() {
            Status::Failed(format!("exit {code}"))
        } else {
            Status::Failed(format!("signal {}", status.signal().unwrap_or_default()))
        };
    }

    pub fn failed_to_start(&mut self, why: String) {
        self.status = Status::Failed(why);
    }

    pub fn is_running(&self) -> bool {
        self.status == Status::Running
    }

    /// A restored tab whose process has yet to start.
    pub fn awaits_launch(&self) -> bool {
        self.is_running() && self.retarget.is_none()
    }

    pub fn runs_program(&self) -> bool {
        self.is_running() && (self.command.is_some() || self.session.busy())
    }

    /// Its label, or the program where the label would only name the shell.
    fn running_name(&self) -> String {
        let untitled_shell = self.command.is_none() && self.program_title.is_none();
        (untitled_shell
            .then(|| self.session.program_name())
            .flatten())
        .unwrap_or_else(|| self.label().to_owned())
    }

    pub fn stop(&mut self) {
        if self.is_running() {
            self.stopping = true;
            self.session.stop();
        }
    }

    /// Stops the process, to start it again once it has exited.
    pub fn stop_to_restart(&mut self) {
        self.restart = true;
        self.stop();
    }
}

pub struct Project {
    name: String,
    root: PathBuf,
    tabs: Vec<Tab>,
    active_tab: usize,
    /// Tabs shown together, by session, while one of them is active. A tab is in one at most.
    splits: Vec<Layout<u64>>,
    /// Background processes without a tab.
    tray: Vec<Tab>,
    /// The tray process the drawer shows, kept while it is closed.
    drawer: usize,
    drawer_open: bool,
    drawer_focused: bool,
    /// A floating process above the project's terminals, kept while hidden. Not saved.
    overlay: Option<Tab>,
    overlay_open: bool,
    /// False for a restored project until it is first shown, when its tabs start.
    launched: bool,
    /// Its plugin panels, which close with it.
    dock: Dock,
}

impl Project {
    /// A project at `root` with `tabs` in order and the first one active.
    pub fn new(root: PathBuf, tabs: Vec<Tab>) -> Self {
        Self {
            name: Self::name_of(&root),
            root,
            tabs,
            active_tab: 0,
            splits: Vec::new(),
            tray: Vec::new(),
            drawer: 0,
            drawer_open: false,
            drawer_focused: false,
            overlay: None,
            overlay_open: false,
            launched: true,
            dock: Dock::default(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    pub fn tabs_mut(&mut self) -> &mut [Tab] {
        &mut self.tabs
    }

    pub fn active_index(&self) -> usize {
        self.active_tab
    }

    pub fn splits(&self) -> &[Layout<u64>] {
        &self.splits
    }

    pub fn tray(&self) -> &[Tab] {
        &self.tray
    }

    pub fn tray_mut(&mut self) -> &mut [Tab] {
        &mut self.tray
    }

    /// The tray process the drawer shows, or showed last.
    pub fn drawer_index(&self) -> usize {
        self.drawer
    }

    pub fn drawer_focused(&self) -> bool {
        self.drawer_focused
    }

    /// The overlay's process, also while it is hidden.
    pub fn overlay(&self) -> Option<&Tab> {
        self.overlay.as_ref()
    }

    pub fn overlay_open(&self) -> bool {
        self.overlay_open
    }

    pub fn launched(&self) -> bool {
        self.launched
    }

    pub fn dock(&self) -> &Dock {
        &self.dock
    }

    pub fn dock_mut(&mut self) -> &mut Dock {
        &mut self.dock
    }

    /// Marks a restored project as shown, and answers which of its tabs have yet to start, if it
    /// wasn't shown before. Tabs another window handed over may already run beside them.
    pub fn launch(&mut self) -> Vec<usize> {
        if std::mem::replace(&mut self.launched, true) {
            return Vec::new();
        }
        (self.tabs.iter().enumerate())
            .filter(|(_, tab)| tab.awaits_launch())
            .map(|(index, _)| index)
            .collect()
    }

    pub fn name_of(root: &Path) -> String {
        root.file_name().map_or_else(
            || root.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        )
    }

    /// Puts its tabs under `root`, so that they join the project there. Each still starts again
    /// in the folder it had.
    pub fn move_to(&mut self, root: PathBuf) {
        let old = std::mem::replace(&mut self.root, root);
        for tab in self.all_tabs_mut() {
            tab.cwd.get_or_insert_with(|| old.clone());
        }
        self.name = Self::name_of(&self.root);
    }

    /// Its tabs, its tray processes and its overlay.
    pub fn all_tabs(&self) -> impl Iterator<Item = &Tab> {
        self.tabs.iter().chain(&self.tray).chain(&self.overlay)
    }

    fn all_tabs_mut(&mut self) -> impl Iterator<Item = &mut Tab> {
        self.tabs
            .iter_mut()
            .chain(&mut self.tray)
            .chain(&mut self.overlay)
    }

    /// Has the project's tabs and panels wake the window `waker` wakes.
    pub fn retarget(&self, waker: &rune::Waker) {
        for retarget in self.all_tabs().filter_map(|tab| tab.retarget.as_ref()) {
            retarget.set(waker.clone());
        }
        self.dock.retarget(waker);
    }

    pub fn drawer_tab(&self) -> Option<&Tab> {
        self.tray.get(self.drawer).filter(|_| self.drawer_open)
    }

    pub fn overlay_tab(&self) -> Option<&Tab> {
        self.overlay.as_ref().filter(|_| self.overlay_open)
    }

    pub fn drawer_shows(&self, index: usize) -> bool {
        self.drawer_open && self.drawer == index
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active_tab)
    }

    pub fn split_of(&self, session: u64) -> Option<&Layout<u64>> {
        self.splits.iter().find(|split| split.contains(session))
    }

    /// The split the active tab is in, which shows instead of the tab alone.
    pub fn shown_split(&self) -> Option<&Layout<u64>> {
        self.split_of(self.active_tab()?.session.id())
    }

    pub fn position(&self, session: u64) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.session.id() == session)
    }

    /// Takes `session` out of its split, which ends once only one tab is left. Answers that
    /// split's first remaining tab.
    fn leave_split(&mut self, session: u64) -> Option<u64> {
        let index = (self.splits.iter()).position(|split| split.contains(session))?;
        let rest =
            (self.splits.remove(index)).renamed(&|pane| (pane != session).then_some(pane))?;
        let neighbour = rest.panes().first().copied();
        if matches!(rest, Layout::Split { .. }) {
            self.splits.insert(index, rest);
        }
        neighbour
    }

    /// Puts `session` back into `split`, unless its other panes were rearranged since.
    fn rejoin_split(&mut self, session: u64, split: Layout<u64>) {
        match split.renamed(&|pane| (pane != session).then_some(pane)) {
            Some(Layout::Pane(other)) => {
                if self.position(other).is_some() && self.split_of(other).is_none() {
                    self.splits.push(split);
                }
            }
            Some(rest) => {
                if let Some(here) = self.splits.iter_mut().find(|here| **here == rest) {
                    *here = split;
                }
            }
            None => {}
        }
    }

    /// The tab a drop of `dragged` on the pane showing `shown` splits with. The active tab,
    /// dragged over itself, splits with the tab beside it.
    pub fn split_partner(&self, dragged: u64, shown: u64) -> Option<u64> {
        if dragged != shown {
            return Some(shown);
        }
        if self.split_of(dragged).is_some() {
            return None;
        }
        let index = self.position(dragged)?;
        let beside = self.tabs.get(index + 1);
        let beside = beside.or_else(|| self.tabs.get(index.checked_sub(1)?));
        beside.map(|tab| tab.session.id())
    }

    /// Names each tab and tray process that runs a program.
    pub fn running_names(&self) -> Vec<String> {
        (self.tabs.iter().chain(&self.tray))
            .filter(|tab| self.launched && tab.runs_program())
            .map(Tab::running_name)
            .collect()
    }

    pub fn tab(&self, slot: Slot) -> Option<&Tab> {
        match slot {
            Slot::Tab(index) => self.tabs.get(index),
            Slot::Tray(index) => self.tray.get(index),
            Slot::Overlay => self.overlay.as_ref(),
        }
    }

    pub fn tab_mut(&mut self, slot: Slot) -> Option<&mut Tab> {
        match slot {
            Slot::Tab(index) => self.tabs.get_mut(index),
            Slot::Tray(index) => self.tray.get_mut(index),
            Slot::Overlay => self.overlay.as_mut(),
        }
    }

    /// The strongest signal among its sessions; a failed tray process alerts too.
    pub fn attention(&self) -> Attention {
        let failed = self
            .tray
            .iter()
            .any(|tab| matches!(tab.status, Status::Failed(_)));
        let sessions = self.all_tabs().map(|tab| tab.session.attention()).max();
        sessions.unwrap_or_default().max(if failed {
            Attention::Alert
        } else {
            Attention::None
        })
    }
}

/// A closed tab, which can be reopened as it was while its process still runs.
struct ClosedTab {
    /// Holds only the tab, or the whole project that closed with its last one.
    project: Project,
    session: u64,
    project_index: usize,
    tab_index: usize,
    /// The split it was in.
    split: Option<Layout<u64>>,
    /// When its process ends, in window time, which `expire_closed_tabs` sets.
    until: Option<f64>,
}

/// Every selection change goes through here, so only the shown session publishes and has focus.
#[derive(Default)]
pub struct Workspace {
    projects: Vec<Project>,
    active: usize,
    window_focused: bool,
    /// Whether an element of the window, such as the command centre's field, has the keys
    /// rather than a terminal.
    keys_elsewhere: bool,
    /// The last one closed is last.
    closed_tabs: Vec<ClosedTab>,
}

impl Workspace {
    pub fn projects(&self) -> &[Project] {
        &self.projects
    }

    pub fn projects_mut(&mut self) -> &mut [Project] {
        &mut self.projects
    }

    pub fn active_index(&self) -> usize {
        self.active
    }

    pub fn window_focused(&self) -> bool {
        self.window_focused
    }

    pub fn project(&self) -> Option<&Project> {
        self.projects.get(self.active)
    }

    pub fn project_mut(&mut self) -> Option<&mut Project> {
        self.projects.get_mut(self.active)
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.project()?.active_tab()
    }

    pub fn active_session(&self) -> Option<&Session> {
        self.active_tab().map(|tab| &tab.session)
    }

    pub fn drawer_session(&self) -> Option<&Session> {
        self.project()?.drawer_tab().map(|tab| &tab.session)
    }

    pub fn overlay_session(&self) -> Option<&Session> {
        self.project()?.overlay_tab().map(|tab| &tab.session)
    }

    pub fn focused_session(&self) -> Option<&Session> {
        self.focused_tab().map(|(_, tab)| &tab.session)
    }

    /// Where keys go: the shown overlay, else the open drawer once clicked into, else the active tab.
    pub fn focused_tab(&self) -> Option<(Slot, &Tab)> {
        let project = self.project()?;
        if let Some(tab) = project.overlay_tab() {
            return Some((Slot::Overlay, tab));
        }
        if project.drawer_focused
            && let Some(tab) = project.drawer_tab()
        {
            return Some((Slot::Tray(project.drawer), tab));
        }
        Some((Slot::Tab(project.active_tab), project.active_tab()?))
    }

    pub fn sessions(&self) -> impl Iterator<Item = &Session> {
        self.tab_sessions()
            .chain(self.tray_sessions())
            .chain(self.overlay_sessions())
    }

    pub fn session_by_id(&self, id: u64) -> Option<&Session> {
        self.sessions().find(|session| session.id() == id)
    }

    pub fn tab_sessions(&self) -> impl Iterator<Item = &Session> {
        self.projects
            .iter()
            .flat_map(|project| &project.tabs)
            .map(|tab| &tab.session)
    }

    pub fn tray_sessions(&self) -> impl Iterator<Item = &Session> {
        self.projects
            .iter()
            .flat_map(|project| &project.tray)
            .map(|tab| &tab.session)
    }

    pub fn overlay_sessions(&self) -> impl Iterator<Item = &Session> {
        self.projects
            .iter()
            .filter_map(|project| project.overlay.as_ref())
            .map(|tab| &tab.session)
    }

    /// Closed tabs that can be reopened too, as their processes still run.
    pub fn all_tabs_mut(&mut self) -> impl Iterator<Item = &mut Tab> {
        let closed = self
            .closed_tabs
            .iter_mut()
            .map(|closed| &mut closed.project);
        (self.projects.iter_mut())
            .chain(closed)
            .flat_map(Project::all_tabs_mut)
    }

    /// Names each tab and tray process that runs a program, with its project.
    pub fn running_names(&self) -> Vec<String> {
        (self.projects.iter())
            .flat_map(|project| {
                (project.running_names().into_iter())
                    .map(move |name| format!("{name} ({})", project.name))
            })
            .collect()
    }

    pub fn project_index(&self, root: &Path) -> Option<usize> {
        self.projects
            .iter()
            .position(|project| project.root == root)
    }

    /// The folder the shell of the tab running `session` is in, else the one it started in.
    pub fn tab_folder(&self, session: u64) -> Option<PathBuf> {
        let (index, Slot::Tab(tab)) = self.locate(session)? else {
            return None;
        };
        let project = self.projects.get(index)?;
        let tab = project.tabs.get(tab)?;
        let folder = (tab.session.cwd())
            .or_else(|| tab.cwd.clone())
            .unwrap_or_else(|| project.root.clone());
        // The system names a shell's folder with symlinks resolved, which a project's may have.
        let open = std::iter::once(project).chain(&self.projects).find(|it| {
            it.root == folder || it.root.canonicalize().is_ok_and(|root| root == folder)
        });
        Some(open.map_or(folder, |project| project.root.clone()))
    }

    /// Moves the active project to `root`. Open tabs keep their folder. If another project already
    /// has `root`, that one is selected instead.
    pub fn change_root(&mut self, root: PathBuf) {
        if let Some(index) = self.project_index(&root) {
            self.select_project(index);
        } else if let Some(project) = self.project_mut() {
            project.name = Project::name_of(&root);
            project.root = root;
        }
    }

    /// Moves the active project to `root` as `change_root` does, except that a project already
    /// there takes in its tabs and processes.
    pub fn merge_into_root(&mut self, root: PathBuf) {
        let open = self.project_index(&root);
        if open.is_none_or(|index| index == self.active) {
            self.change_root(root);
        } else if let Some(mut project) = self.take_project(self.active) {
            project.root = root;
            self.adopt_project(project);
        }
    }

    /// Moves the active project's selected tab to the project for `root`, opening one if there
    /// is none. A project's only tab takes the project along.
    pub fn move_active_tab_to_root(&mut self, root: PathBuf) {
        let Some(project) = self.project().filter(|project| project.root != root) else {
            return;
        };
        if project.tabs.len() < 2 {
            self.merge_into_root(root);
        } else if let Some(session) = project.active_tab().map(|tab| tab.session.id())
            && let Some(mut tab_only) = self.detach_tab(session)
        {
            tab_only.name = Project::name_of(&root);
            tab_only.root = root;
            self.adopt_project(tab_only);
        }
    }

    pub fn add_project(&mut self, project: Project) {
        self.projects.push(project);
        self.active = self.projects.len() - 1;
        self.show_active();
    }

    pub fn add_tab(&mut self, tab: Tab) {
        if let Some(project) = self.project_mut() {
            project.tabs.push(tab);
            project.active_tab = project.tabs.len() - 1;
        }
        self.show_active();
    }

    pub fn select_project(&mut self, index: usize) {
        if index < self.projects.len() && index != self.active {
            self.active = index;
            self.show_active();
        }
    }

    pub fn select_tab(&mut self, index: usize) {
        let Some(project) = self.project_mut() else {
            return;
        };
        if index < project.tabs.len() && index != project.active_tab {
            project.active_tab = index;
            self.show_active();
        }
    }

    pub fn cycle_tab(&mut self, step: isize) {
        let Some(project) = self.project() else {
            return;
        };
        let count = project.tabs.len() as isize;
        if count > 0 {
            let index = (project.active_tab as isize + step).rem_euclid(count);
            self.select_tab(index as usize);
        }
    }

    /// Closes the tab running `session`, and the project with its last tab. If it was the selected
    /// one, what it was split with takes its place, else the tab on its `focus` side. Its process
    /// runs on until `expire_closed_tabs` drops it, so that `reopen_tab` can bring it back.
    pub fn close_tab(&mut self, session: u64, focus: Side) {
        let Some((project_index, Slot::Tab(tab_index))) = self.locate(session) else {
            return;
        };
        let split = (self.projects.get(project_index))
            .and_then(|project| project.split_of(session))
            .cloned();
        // `detach_tab` selects the tab on the right of a selected one.
        if focus == Side::Left
            && split.is_none()
            && let Some(project) = self.projects.get_mut(project_index)
            && project.active_tab == tab_index
        {
            project.active_tab = tab_index.saturating_sub(1);
        }
        let Some(project) = self.detach_tab(session) else {
            return;
        };
        for tab in project.all_tabs() {
            tab.session.set_visibility(Visibility::Hidden);
            tab.session.focus(false);
        }
        self.closed_tabs.push(ClosedTab {
            project,
            session,
            project_index,
            tab_index,
            split,
            until: None,
        });
    }

    pub fn can_reopen_tab(&self) -> bool {
        !self.closed_tabs.is_empty()
    }

    /// Brings the last closed tab back where it was, with the project that closed with it.
    pub fn reopen_tab(&mut self) {
        let Some(closed) = self.closed_tabs.pop() else {
            return;
        };
        let session = closed.session;
        let gone = self.project_index(&closed.project.root).is_none();
        self.adopt_project(closed.project);
        if gone {
            self.move_project(self.active, closed.project_index.min(self.active));
        }
        if let Some(project) = self.project_mut() {
            let last = project.tabs.len() - 1;
            let (from, to) = (project.active_tab, closed.tab_index.min(last));
            move_item(&mut project.tabs, &mut project.active_tab, from, to);
            if let Some(split) = closed.split {
                project.rejoin_split(session, split);
            }
        }
        self.reveal(session);
    }

    /// Ends the processes of tabs closed `timeout` seconds ago. Answers when the next one is due.
    pub fn expire_closed_tabs(&mut self, now: f64, timeout: f64) -> Option<f64> {
        self.closed_tabs
            .retain_mut(|closed| *closed.until.get_or_insert(now + timeout) > now);
        (self.closed_tabs.iter())
            .filter_map(|closed| closed.until)
            .reduce(f64::min)
    }

    /// Removes tab `index` of the active project with its process still running, and the project
    /// with its last tab. The selected tab stays selected, or what was split with it is.
    pub fn take_tab(&mut self, index: usize) -> Option<Tab> {
        let project = self.project_mut()?;
        let session = project.tabs.get(index)?.session.id();
        let neighbour = project.leave_split(session);
        let tab = project.tabs.remove(index);
        if project.tabs.is_empty() {
            self.projects.remove(self.active);
            self.active = self.active.min(self.projects.len().saturating_sub(1));
        } else if index < project.active_tab {
            project.active_tab -= 1;
        } else if index == project.active_tab {
            let neighbour = neighbour.and_then(|session| project.position(session));
            project.active_tab = neighbour.unwrap_or(index.min(project.tabs.len() - 1));
        }
        self.show_active();
        Some(tab)
    }

    /// Takes the tab running `session` out, still running, in a project for the same folder. A
    /// project's only tab takes the project along.
    pub fn detach_tab(&mut self, session: u64) -> Option<Project> {
        let (index, Slot::Tab(tab)) = self.locate(session)? else {
            return None;
        };
        let project = self.projects.get(index)?;
        if project.tabs.len() == 1 {
            return self.take_project(index);
        }
        let root = project.root.clone();
        self.select_project(index);
        Some(Project::new(root, vec![self.take_tab(tab)?]))
    }

    /// Moves the tab running `session` to the project for `root`, opening one if there is none,
    /// and shows it there.
    pub fn move_tab_to_project(&mut self, session: u64, root: PathBuf) {
        if let Some(mut project) = self.detach_tab(session) {
            project.move_to(root);
            self.adopt_project(project);
        }
    }

    /// Shows the active project's tab `session` at `edge` of its tab `target`, beside it in the
    /// tab strip too.
    pub fn split_tab(&mut self, session: u64, target: u64, edge: Edge) {
        let Some(project) = self.project_mut() else {
            return;
        };
        if session == target || project.position(target).is_none() {
            return;
        }
        let Some(index) = project.position(session) else {
            return;
        };
        project.leave_split(session);
        let split = project
            .splits
            .iter()
            .position(|split| split.contains(target));
        let split = split.unwrap_or_else(|| {
            project.splits.push(Layout::Pane(target));
            project.splits.len() - 1
        });
        project.splits[split].insert(session, target, edge);
        let tab = project.tabs.remove(index);
        let target = project.position(target).unwrap_or_default();
        project.active_tab = if edge.leads() { target } else { target + 1 };
        project.tabs.insert(project.active_tab, tab);
        self.show_active();
    }

    /// Whether a tab of the active project can leave without emptying the window.
    pub fn can_move_tab(&self) -> bool {
        self.project()
            .is_some_and(|project| project.tabs.len() > 1 || self.projects.len() > 1)
    }

    /// Takes tab `index` of the active project out of its split, to show alone.
    pub fn unsplit_tab(&mut self, index: usize) {
        if let Some(project) = self.project_mut()
            && let Some(session) = project.tabs.get(index).map(|tab| tab.session.id())
        {
            project.leave_split(session);
            self.show_active();
        }
    }

    /// Moves divider `index` of the shown split.
    pub fn set_split_share(&mut self, index: usize, share: f32) {
        if let Some(project) = self.project_mut()
            && let Some(session) = project.active_tab().map(|tab| tab.session.id())
            && let Some(split) = (project.splits.iter_mut()).find(|split| split.contains(session))
        {
            split.set_share(index, share);
        }
    }

    /// Takes in a project from another window. One already here for the same folder gets its
    /// tabs and processes, as after a tab moved to a window of its own comes back.
    pub fn adopt_project(&mut self, mut project: Project) {
        let Some(index) = self.project_index(&project.root) else {
            self.add_project(project);
            return;
        };
        let here = &mut self.projects[index];
        if !project.tabs.is_empty() {
            here.active_tab = here.tabs.len() + project.active_tab;
        }
        here.tabs.append(&mut project.tabs);
        here.tray.append(&mut project.tray);
        here.splits.append(&mut project.splits);
        if here.overlay.is_none() {
            here.overlay = project.overlay;
            here.overlay_open = project.overlay_open;
        } else {
            here.tabs.extend(project.overlay);
        }
        here.launched &= project.launched;
        here.dock.merge(project.dock);
        self.active = index;
        self.show_active();
    }

    /// Closes project `index` with all its tabs and tray processes, keeping the selected project selected.
    pub fn close_project(&mut self, index: usize) {
        self.take_project(index);
    }

    /// Removes project `index` with its processes still running, keeping the selected project selected.
    pub fn take_project(&mut self, index: usize) -> Option<Project> {
        if index >= self.projects.len() {
            return None;
        }
        let project = self.projects.remove(index);
        if index < self.active {
            self.active -= 1;
        }
        self.active = self.active.min(self.projects.len().saturating_sub(1));
        self.show_active();
        Some(project)
    }

    /// Keeps the selected project selected.
    pub fn move_project(&mut self, from: usize, to: usize) {
        move_item(&mut self.projects, &mut self.active, from, to);
    }

    /// Moves a tab of the active project, keeping the selected tab selected.
    pub fn move_tab(&mut self, from: usize, to: usize) {
        if let Some(project) = self.project_mut() {
            move_item(&mut project.tabs, &mut project.active_tab, from, to);
        }
    }

    pub fn add_tray(&mut self, tab: Tab) {
        if let Some(project) = self.project_mut() {
            project.tray.push(tab);
        }
        self.show_active();
    }

    /// Opens the drawer on tray process `index` with keys going to it, or closes it if it already shows that process.
    pub fn toggle_drawer(&mut self, index: usize) {
        let Some(project) = self.project_mut() else {
            return;
        };
        if index >= project.tray.len() {
            return;
        }
        let open = !project.drawer_shows(index);
        project.drawer = index;
        project.drawer_open = open;
        project.drawer_focused = open;
        self.show_active();
    }

    pub fn focus_drawer(&mut self, focused: bool) {
        let Some(project) = self.project_mut() else {
            return;
        };
        let focused = focused && project.drawer_tab().is_some();
        if project.drawer_focused != focused {
            project.drawer_focused = focused;
            self.show_active();
        }
    }

    /// Shows the overlay, first replacing its process with `tab` when given.
    pub fn show_overlay(&mut self, tab: Option<Tab>) {
        let Some(project) = self.project_mut() else {
            return;
        };
        project.overlay = tab.or(project.overlay.take());
        project.overlay_open = project.overlay.is_some();
        self.show_active();
    }

    /// The process keeps running.
    pub fn hide_overlay(&mut self) {
        if let Some(project) = self.project_mut() {
            project.overlay_open = false;
        }
        self.show_active();
    }

    /// Dropping the session ends its process.
    pub fn drop_overlay(&mut self, session: u64) {
        for project in &mut self.projects {
            if project
                .overlay
                .as_ref()
                .is_some_and(|tab| tab.session.id() == session)
            {
                project.overlay = None;
                project.overlay_open = false;
            }
        }
        self.show_active();
    }

    pub fn tray_mut(&mut self, index: usize) -> Option<&mut Tab> {
        self.project_mut()?.tray.get_mut(index)
    }

    /// Replaces `project`'s tab or tray process at `slot` with `tab`; dropping the old session ends its process.
    pub fn replace(&mut self, project: usize, slot: Slot, tab: Tab) {
        if let Some(project) = self.projects.get_mut(project)
            && let Some(old) = project.tab_mut(slot)
        {
            let (gone, new) = (old.session.id(), tab.session.id());
            *old = tab;
            let rename = |pane| Some(if pane == gone { new } else { pane });
            project.splits = (project.splits.iter())
                .filter_map(|split| split.renamed(&rename))
                .collect();
        }
        self.show_active();
    }

    /// The project and tab or tray slot running `session`.
    pub fn locate(&self, session: u64) -> Option<(usize, Slot)> {
        let runs = |tab: &Tab| tab.session.id() == session;
        self.projects
            .iter()
            .enumerate()
            .find_map(|(index, project)| {
                let slot = project.tabs.iter().position(runs).map(Slot::Tab);
                let slot = slot.or_else(|| project.tray.iter().position(runs).map(Slot::Tray));
                let slot = slot.or_else(|| {
                    project
                        .overlay
                        .as_ref()
                        .filter(|tab| runs(tab))
                        .map(|_| Slot::Overlay)
                })?;
                Some((index, slot))
            })
    }

    /// Shows the tab or tray process running `session` with keys going to it.
    pub fn reveal(&mut self, session: u64) {
        let Some((project, slot)) = self.locate(session) else {
            return;
        };
        self.active = project;
        if let Some(project) = self.projects.get_mut(project) {
            match slot {
                Slot::Tab(index) => {
                    project.active_tab = index;
                    project.drawer_focused = false;
                    project.overlay_open = false;
                }
                Slot::Tray(index) => {
                    project.drawer = index;
                    project.drawer_open = true;
                    project.drawer_focused = true;
                    project.overlay_open = false;
                }
                Slot::Overlay => project.overlay_open = true,
            }
        }
        self.show_active();
    }

    /// Dropping the session ends its process.
    pub fn remove_tray(&mut self, index: usize) {
        let Some(project) = self.project_mut() else {
            return;
        };
        if index >= project.tray.len() {
            return;
        }
        project.tray.remove(index);
        if index == project.drawer {
            project.drawer_open = false;
            project.drawer_focused = false;
        } else if index < project.drawer {
            project.drawer -= 1;
        }
        self.show_active();
    }

    /// Ends every process, waiting up to `timeout` in all for them to go.
    pub fn shutdown(&mut self, timeout: std::time::Duration) {
        let finished: Vec<_> = self
            .all_tabs_mut()
            .map(|tab| tab.session.finished())
            .collect();
        self.projects.clear();
        self.closed_tabs.clear();
        let deadline = std::time::Instant::now() + timeout;
        for receiver in finished {
            // Only disconnection comes, once the process is gone.
            if receiver
                .recv_deadline(deadline)
                .is_err_and(|error| error.is_timeout())
            {
                eprintln!("benches: processes still running at quit");
                return;
            }
        }
    }

    pub fn set_window_focused(&mut self, focused: bool) {
        self.window_focused = focused;
        self.sync_focus();
    }

    pub fn set_keys_elsewhere(&mut self, elsewhere: bool) {
        if self.keys_elsewhere != elsewhere {
            self.keys_elsewhere = elsewhere;
            self.sync_focus();
        }
    }

    /// Only the session keys go to has focus, and only while the window has it and no element
    /// of the window takes the keys instead.
    fn sync_focus(&self) {
        let focused = self
            .focused_session()
            .filter(|_| self.window_focused && !self.keys_elsewhere)
            .map(Session::id);
        for session in self.sessions() {
            session.focus(Some(session.id()) == focused);
        }
    }

    /// Shows the active tab, those split with it and the open drawer, and lists the rest of the project's tabs.
    /// Other projects' tabs are hidden, so their titles wait.
    fn show_active(&mut self) {
        let active = self.active;
        for (index, project) in self.projects.iter_mut().enumerate() {
            let shown = index == active;
            let panes = project.shown_split().map_or_else(Vec::new, Layout::panes);
            for (tab_index, tab) in project.tabs.iter().enumerate() {
                let visibility = if !shown {
                    Visibility::Hidden
                } else if tab_index == project.active_tab || panes.contains(&tab.session.id()) {
                    Visibility::Shown
                } else {
                    Visibility::Listed
                };
                tab.session.set_visibility(visibility);
            }
            for (tray_index, tab) in project.tray.iter().enumerate() {
                let visibility = if shown && project.drawer_open && tray_index == project.drawer {
                    Visibility::Shown
                } else {
                    Visibility::Hidden
                };
                tab.session.set_visibility(visibility);
            }
            if let Some(tab) = &project.overlay {
                let visibility = if shown && project.overlay_open {
                    Visibility::Shown
                } else {
                    Visibility::Hidden
                };
                tab.session.set_visibility(visibility);
            }
        }
        self.sync_focus();
    }
}

/// Moves item `from` to `to`, with `selected` following the item it points at.
fn move_item<T>(items: &mut Vec<T>, selected: &mut usize, from: usize, to: usize) {
    if from >= items.len() || to >= items.len() {
        return;
    }
    let item = items.remove(from);
    items.insert(to, item);
    if *selected == from {
        *selected = to;
    } else if (from..=to).contains(selected) {
        *selected -= 1;
    } else if (to..=from).contains(selected) {
        *selected += 1;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Slot {
    Tab(usize),
    Tray(usize),
    Overlay,
}

/// The layout `state.json` keeps between launches.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedWorkspace {
    pub active: usize,
    pub sidebar_hidden: bool,
    /// Set once the Full Disk Access notice is answered, as it shows only once.
    #[serde(default)]
    pub full_disk_access_asked: bool,
    /// The width the sidebar was dragged to, if it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_width: Option<f32>,
    /// The width the plugin panels were dragged to, if they were.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dock_width: Option<f32>,
    pub projects: Vec<SavedProject>,
}

impl SavedWorkspace {
    /// Adds another window's project, with its tabs going to one here for the same folder.
    pub fn add_project(&mut self, project: &SavedProject) {
        let here = (self.projects.iter_mut()).find(|here| here.root == project.root);
        let Some(here) = here else {
            self.projects.push(project.clone());
            return;
        };
        let before = here.tabs.len();
        here.tabs.extend_from_slice(&project.tabs);
        here.tray.extend_from_slice(&project.tray);
        let splits = project.splits.iter();
        (here.splits).extend(splits.filter_map(|split| split.renamed(&|tab| Some(before + tab))));
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedProject {
    pub root: PathBuf,
    pub active_tab: usize,
    pub tabs: Vec<SavedTab>,
    /// Splits of `tabs`, by index.
    #[serde(default)]
    pub splits: Vec<Layout<usize>>,
    pub tray: Vec<SavedTab>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedTab {
    pub title: String,
    pub command: Option<String>,
    pub cwd: Option<PathBuf>,
}

impl SavedTab {
    /// A shell is saved where it has `cd`ed to, so it comes back there.
    fn new(tab: &Tab) -> Self {
        let live_cwd = tab.command.is_none().then(|| tab.session.cwd()).flatten();
        Self {
            title: tab.title.clone(),
            command: tab.command.clone(),
            cwd: live_cwd.or_else(|| tab.cwd.clone()),
        }
    }

    /// A placeholder with no process, holding what starts it.
    fn restore(self, status: Status) -> Tab {
        let mut tab = Tab::new(&self.title, Session::fixture(Grid::default()));
        tab.command = self.command;
        tab.cwd = self.cwd;
        tab.status = status;
        tab
    }
}

impl Workspace {
    pub fn snapshot(&self, sidebar_hidden: bool) -> SavedWorkspace {
        let tabs = |tabs: &[Tab]| tabs.iter().map(SavedTab::new).collect();
        SavedWorkspace {
            active: self.active,
            sidebar_hidden,
            full_disk_access_asked: false,
            sidebar_width: None,
            dock_width: None,
            projects: self
                .projects
                .iter()
                .map(|project| SavedProject {
                    root: project.root.clone(),
                    active_tab: project.active_tab,
                    tabs: tabs(&project.tabs),
                    splits: (project.splits.iter())
                        .filter_map(|split| split.renamed(&|pane| project.position(pane)))
                        .collect(),
                    tray: tabs(&project.tray),
                })
                .collect(),
        }
    }

    /// Projects come back unlaunched and their tray processes stopped. Missing folders are dropped.
    pub fn restore(saved: SavedWorkspace) -> Self {
        let mut workspace = Workspace::default();
        for saved_project in saved.projects {
            if saved_project.tabs.is_empty() || !saved_project.root.is_dir() {
                continue;
            }
            let tabs = saved_project.tabs.into_iter();
            let mut project = Project::new(
                saved_project.root,
                tabs.map(|tab| tab.restore(Status::Running)).collect(),
            );
            project.active_tab = saved_project.active_tab.min(project.tabs.len() - 1);
            let session = |tab: usize| Some(project.tabs.get(tab)?.session.id());
            project.splits = (saved_project.splits.iter())
                .filter_map(|split| split.renamed(&session))
                .filter(|split| matches!(split, Layout::Split { .. }))
                .collect();
            let tray = saved_project.tray.into_iter();
            project.tray = tray.map(|tab| tab.restore(Status::Stopped)).collect();
            project.launched = false;
            workspace.projects.push(project);
        }
        workspace.active = saved.active.min(workspace.projects.len().saturating_sub(1));
        workspace.show_active();
        workspace
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use benches_core::grid::Grid;
    use std::sync::Arc;

    fn tab(title: &str) -> Tab {
        Tab::new(title, Session::fixture(Grid::default()))
    }

    fn overlay_shows(workspace: &Workspace, title: &str) -> bool {
        workspace.overlay_session().is_some()
            && workspace.focused_tab().map(|(_, tab)| tab.title.as_str()) == Some(title)
    }

    #[test]
    fn the_overlay_takes_keys_while_shown_and_the_process_survives_hiding() {
        let mut workspace = workspace();
        workspace.show_overlay(Some(tab("lazygit")));
        let id = workspace.overlay_session().map(Session::id);
        assert!(overlay_shows(&workspace, "lazygit"));
        assert_eq!(
            workspace.focused_tab().map(|(slot, _)| slot),
            Some(Slot::Overlay)
        );
        workspace.hide_overlay();
        assert!(workspace.overlay_session().is_none());
        assert_eq!(active_title(&workspace), Some("vim"));
        assert_eq!(workspace.overlay_sessions().count(), 1);
        workspace.show_overlay(None);
        assert_eq!(workspace.overlay_session().map(Session::id), id);
    }

    #[test]
    fn showing_a_missing_overlay_does_nothing() {
        let mut workspace = workspace();
        workspace.show_overlay(None);
        assert!(workspace.overlay_session().is_none());
        assert!(
            !workspace
                .project()
                .is_some_and(|project| project.overlay_open)
        );
    }

    #[test]
    fn dropping_the_overlay_forgets_its_process() {
        let mut workspace = workspace();
        workspace.show_overlay(Some(tab("lazygit")));
        let id = workspace
            .overlay_session()
            .map(Session::id)
            .unwrap_or_default();
        workspace.drop_overlay(id);
        assert_eq!(workspace.overlay_sessions().count(), 0);
        assert_eq!(
            workspace.focused_tab().map(|(slot, _)| slot),
            Some(Slot::Tab(0))
        );
    }

    #[test]
    fn switching_projects_hides_the_overlay_and_keeps_it_for_return() {
        let mut workspace = workspace();
        workspace.select_project(0);
        workspace.show_overlay(Some(tab("lazygit")));
        workspace.select_project(1);
        assert!(workspace.overlay_session().is_none());
        workspace.select_project(0);
        assert!(workspace.overlay_session().is_some());
    }

    fn workspace() -> Workspace {
        let mut workspace = Workspace::default();
        workspace.add_project(Project::new("/a".into(), vec![tab("claude"), tab("shell")]));
        workspace.add_project(Project::new("/b".into(), vec![tab("vim")]));
        workspace
    }

    fn close_active_tab(workspace: &mut Workspace) {
        let session = workspace.active_tab().unwrap().session.id();
        workspace.close_tab(session, Side::Right);
    }

    fn active_title(workspace: &Workspace) -> Option<&str> {
        workspace.active_tab().map(|tab| tab.title.as_str())
    }

    #[test]
    fn a_new_project_is_named_after_its_folder_and_shown() {
        let workspace = workspace();
        assert_eq!(workspace.active, 1);
        assert_eq!(workspace.projects[0].name, "a");
        assert_eq!(active_title(&workspace), Some("vim"));
    }

    #[test]
    fn selecting_out_of_range_changes_nothing() {
        let mut workspace = workspace();
        workspace.select_project(5);
        workspace.select_tab(5);
        assert_eq!(workspace.active, 1);
        assert_eq!(active_title(&workspace), Some("vim"));
    }

    #[test]
    fn cycling_tabs_wraps_both_ways() {
        let mut workspace = workspace();
        workspace.select_project(0);
        workspace.cycle_tab(-1);
        assert_eq!(active_title(&workspace), Some("shell"));
        workspace.cycle_tab(1);
        assert_eq!(active_title(&workspace), Some("claude"));
    }

    #[test]
    fn adding_a_tab_shows_it() {
        let mut workspace = workspace();
        workspace.add_tab(tab("lazygit"));
        assert_eq!(workspace.projects[1].tabs.len(), 2);
        assert_eq!(active_title(&workspace), Some("lazygit"));
    }

    #[test]
    fn moving_an_item_keeps_the_same_one_selected() {
        for from in 0..4 {
            for to in 0..4 {
                for selected in 0..4 {
                    let mut items = vec![0, 1, 2, 3];
                    let mut now_selected = selected;
                    move_item(&mut items, &mut now_selected, from, to);
                    assert_eq!(items[to], from);
                    assert_eq!(items[now_selected], selected);
                }
            }
        }
    }

    #[test]
    fn closing_the_active_project_selects_its_neighbour() {
        let mut workspace = workspace();
        workspace.add_project(Project::new("/c".into(), vec![tab("htop")]));
        workspace.select_project(1);
        workspace.close_project(1);
        assert_eq!(workspace.projects.len(), 2);
        assert_eq!(workspace.active, 1);
        assert_eq!(active_title(&workspace), Some("htop"));
        workspace.close_project(1);
        assert_eq!(active_title(&workspace), Some("claude"));
    }

    #[test]
    fn closing_an_earlier_project_keeps_the_selection_and_drops_its_sessions() {
        let mut workspace = workspace();
        workspace.projects[0].tray.push(tab("pnpm dev"));
        assert_eq!(workspace.sessions().count(), 4);
        workspace.close_project(0);
        assert_eq!(workspace.active, 0);
        assert_eq!(active_title(&workspace), Some("vim"));
        assert_eq!(workspace.sessions().count(), 1);
    }

    #[test]
    fn closing_the_only_project_leaves_none() {
        let mut workspace = Workspace::default();
        workspace.add_project(Project::new("/a".into(), vec![tab("shell")]));
        workspace.close_project(0);
        assert!(workspace.projects.is_empty());
        workspace.close_project(0);
    }

    #[test]
    fn a_project_runs_a_program_when_a_tab_or_tray_process_has_a_command() {
        let mut workspace = workspace();
        assert!(workspace.projects[0].running_names().is_empty());
        workspace.projects[0].tray.push(tab("pnpm dev"));
        workspace.projects[0].tray[0].command = Some("pnpm dev".to_owned());
        assert_eq!(workspace.projects[0].running_names(), ["pnpm dev"]);
    }

    #[test]
    fn an_untitled_shell_is_named_by_the_program_it_runs() {
        let config = crate::config::default_config();
        let root = Path::new("/tmp");
        let session = Session::spawn(None, root, &config, true, Arc::new(|| {})).unwrap();
        session.paste("sleep 30\n".to_owned(), true);
        let mut workspace = Workspace::default();
        workspace.add_project(Project::new(root.into(), vec![Tab::new("shell", session)]));
        crate::test_support::wait_until(
            std::time::Duration::from_secs(15),
            || format!("running: {:?}", workspace.running_names()),
            || (workspace.running_names() == ["sleep (tmp)"]).then_some(()),
        );
        workspace.projects[0].tabs[0].program_title = Some("napping".to_owned());
        assert_eq!(workspace.running_names(), ["napping (tmp)"]);
    }

    #[test]
    fn an_unlaunched_project_runs_no_program_until_launched() {
        let mut workspace = Workspace::restore(SavedWorkspace {
            active: 0,
            sidebar_hidden: false,
            full_disk_access_asked: false,
            sidebar_width: None,
            dock_width: None,
            projects: vec![saved_project("/", 0)],
        });
        assert!(workspace.projects[0].running_names().is_empty());
        workspace.projects[0].launched = true;
        assert!(!workspace.projects[0].running_names().is_empty());
    }

    #[test]
    fn closing_the_last_tab_closes_the_project() {
        let mut workspace = workspace();
        close_active_tab(&mut workspace);
        assert_eq!(workspace.projects.len(), 1);
        assert_eq!(workspace.active, 0);
        assert_eq!(active_title(&workspace), Some("claude"));
    }

    fn titles(workspace: &Workspace) -> Vec<&str> {
        let tabs = workspace
            .project()
            .into_iter()
            .flat_map(|project| &project.tabs);
        tabs.map(|tab| tab.title.as_str()).collect()
    }

    #[test]
    fn reopening_a_tab_puts_it_back_running_where_it_was() {
        let mut workspace = workspace();
        workspace.select_project(0);
        workspace.select_tab(0);
        let session = workspace.active_session().map(Session::id);
        close_active_tab(&mut workspace);
        workspace.select_project(1);
        assert!(workspace.can_reopen_tab());
        workspace.reopen_tab();
        assert_eq!(workspace.active, 0);
        assert_eq!(titles(&workspace), ["claude", "shell"]);
        assert_eq!(workspace.active_session().map(Session::id), session);
        assert!(!workspace.can_reopen_tab());
        workspace.reopen_tab();
        assert_eq!(titles(&workspace), ["claude", "shell"]);
    }

    #[test]
    fn closing_the_selected_tab_selects_the_one_on_the_chosen_side() {
        let closed = |selected: usize, closing: usize, focus| {
            let mut workspace = workspace();
            workspace.select_project(0);
            workspace.add_tab(tab("vim"));
            workspace.select_tab(selected);
            let session = workspace.projects[0].tabs[closing].session.id();
            workspace.close_tab(session, focus);
            active_title(&workspace).map(str::to_owned)
        };
        for (selected, closing, focus, shown) in [
            (1, 1, Side::Right, "vim"),
            (1, 1, Side::Left, "claude"),
            (0, 0, Side::Left, "shell"),
            (2, 2, Side::Right, "shell"),
            (1, 0, Side::Left, "shell"),
            (1, 2, Side::Left, "shell"),
        ] {
            assert_eq!(
                closed(selected, closing, focus).as_deref(),
                Some(shown),
                "closing {closing} with {selected} selected, to the {focus:?}"
            );
        }
    }

    #[test]
    fn closing_a_split_tab_selects_what_it_was_split_with() {
        let mut workspace = workspace();
        workspace.select_project(0);
        workspace.add_tab(tab("vim"));
        let ids: Vec<_> = (workspace.projects[0].tabs.iter())
            .map(|tab| tab.session.id())
            .collect();
        workspace.split_tab(ids[2], ids[1], Edge::Right);
        workspace.select_tab(1);
        workspace.close_tab(ids[1], Side::Left);
        assert_eq!(active_title(&workspace), Some("vim"));
    }

    #[test]
    fn closed_tabs_reopen_newest_first() {
        let mut workspace = workspace();
        workspace.select_project(0);
        workspace.add_tab(tab("vim"));
        close_active_tab(&mut workspace);
        close_active_tab(&mut workspace);
        assert_eq!(titles(&workspace), ["claude"]);
        workspace.reopen_tab();
        assert_eq!(titles(&workspace), ["claude", "shell"]);
        workspace.reopen_tab();
        assert_eq!(titles(&workspace), ["claude", "shell", "vim"]);
    }

    #[test]
    fn reopening_a_projects_last_tab_brings_the_project_back() {
        let mut workspace = workspace();
        workspace.select_project(0);
        close_active_tab(&mut workspace);
        workspace.add_tray(tab("server"));
        close_active_tab(&mut workspace);
        assert_eq!(workspace.projects.len(), 1);
        workspace.reopen_tab();
        let names: Vec<_> = (workspace.projects.iter())
            .map(|project| project.name.as_str())
            .collect();
        assert_eq!((names, workspace.active), (vec!["a", "b"], 0));
        assert_eq!(workspace.projects[0].tray.len(), 1);

        close_active_tab(&mut workspace);
        workspace.add_project(Project::new("/a".into(), vec![tab("new")]));
        workspace.reopen_tab();
        assert_eq!(
            workspace.projects.len(),
            2,
            "joins the project opened since"
        );
        assert_eq!(titles(&workspace), ["shell", "new"]);
    }

    #[test]
    fn reopening_a_split_tab_restores_the_split() {
        for rearranged in [false, true] {
            let mut workspace = workspace();
            workspace.select_project(0);
            workspace.add_tab(tab("vim"));
            let ids: Vec<_> = workspace.projects[0]
                .tabs
                .iter()
                .map(|tab| tab.session.id())
                .collect();
            workspace.split_tab(ids[1], ids[0], Edge::Right);
            workspace.split_tab(ids[2], ids[1], Edge::Bottom);
            let before = workspace.projects[0].splits.clone();
            close_active_tab(&mut workspace);
            assert_ne!(workspace.projects[0].splits, before);
            if rearranged {
                workspace.unsplit_tab(0);
            }
            workspace.reopen_tab();
            if rearranged {
                assert!(workspace.projects[0].splits.is_empty());
            } else {
                assert_eq!(workspace.projects[0].splits, before);
                close_active_tab(&mut workspace);
                close_active_tab(&mut workspace);
                assert!(workspace.projects[0].splits.is_empty());
                workspace.reopen_tab();
                workspace.reopen_tab();
                assert_eq!(workspace.projects[0].splits, before);
            }
        }
    }

    #[test]
    fn a_closed_tab_goes_once_its_time_is_up() {
        let mut workspace = workspace();
        workspace.select_project(0);
        workspace.add_tab(tab("vim"));
        assert_eq!(workspace.expire_closed_tabs(0.0, 5.0), None);
        close_active_tab(&mut workspace);
        assert_eq!(workspace.expire_closed_tabs(1.0, 5.0), Some(6.0));
        close_active_tab(&mut workspace);
        assert_eq!(workspace.expire_closed_tabs(3.0, 5.0), Some(6.0));
        assert_eq!(workspace.expire_closed_tabs(6.0, 5.0), Some(8.0));
        workspace.reopen_tab();
        assert_eq!(titles(&workspace), ["claude", "shell"], "vim is gone");
        close_active_tab(&mut workspace);
        assert_eq!(workspace.expire_closed_tabs(9.0, 0.0), None, "turned off");
        assert!(!workspace.can_reopen_tab());
    }

    #[test]
    fn closing_the_rightmost_tab_selects_its_neighbour() {
        let mut workspace = workspace();
        workspace.select_project(0);
        workspace.select_tab(1);
        close_active_tab(&mut workspace);
        assert_eq!(active_title(&workspace), Some("claude"));
    }

    #[test]
    fn a_program_title_replaces_the_command_name_until_cleared() {
        let mut tab = tab("shell");
        tab.program_title = Some("vim notes.md".to_owned());
        assert_eq!(tab.label(), "vim notes.md");
        tab.program_title = None;
        assert_eq!(tab.label(), "shell");
    }

    #[test]
    fn the_active_project_lists_its_other_tabs_and_hides_the_rest() {
        let mut workspace = workspace();
        workspace.select_project(0);
        let visibilities: Vec<_> = workspace.sessions().map(Session::visibility).collect();
        assert_eq!(
            visibilities,
            [Visibility::Shown, Visibility::Listed, Visibility::Hidden]
        );
    }

    fn tray_workspace() -> Workspace {
        let mut workspace = workspace();
        workspace.add_tray(tab("pnpm dev"));
        workspace.add_tray(tab("test"));
        workspace
    }

    fn tray_visibilities(workspace: &Workspace) -> Vec<Visibility> {
        workspace.projects[1]
            .tray
            .iter()
            .map(|tab| tab.session.visibility())
            .collect()
    }

    #[test]
    fn tray_processes_stay_hidden_until_their_drawer_opens() {
        let mut workspace = tray_workspace();
        assert_eq!(active_title(&workspace), Some("vim"));
        assert_eq!(tray_visibilities(&workspace), [Visibility::Hidden; 2]);
        workspace.toggle_drawer(1);
        assert_eq!(
            tray_visibilities(&workspace),
            [Visibility::Hidden, Visibility::Shown]
        );
        assert_eq!(
            workspace.focused_session().map(Session::id),
            workspace.projects[1].tray[1].session.id().into()
        );
        workspace.toggle_drawer(1);
        assert_eq!(tray_visibilities(&workspace), [Visibility::Hidden; 2]);
        assert_eq!(
            workspace.focused_session().map(Session::id),
            workspace.active_session().map(Session::id)
        );
    }

    #[test]
    fn focus_moves_between_the_tab_and_the_open_drawer() {
        let mut workspace = tray_workspace();
        workspace.toggle_drawer(0);
        workspace.focus_drawer(false);
        assert_eq!(
            workspace.focused_session().map(Session::id),
            workspace.active_session().map(Session::id)
        );
        workspace.focus_drawer(true);
        assert_eq!(
            workspace.focused_session().map(Session::id),
            workspace.drawer_session().map(Session::id)
        );
    }

    #[test]
    fn only_the_focused_session_has_focus_while_the_window_does() {
        let mut workspace = tray_workspace();
        let focused = |workspace: &Workspace| {
            let sessions = workspace.sessions().filter(|session| session.focused());
            sessions.map(Session::id).collect::<Vec<_>>()
        };
        workspace.set_window_focused(true);
        workspace.toggle_drawer(0);
        assert_eq!(
            focused(&workspace),
            Vec::from_iter(workspace.drawer_session().map(Session::id))
        );
        workspace.focus_drawer(false);
        assert_eq!(
            focused(&workspace),
            Vec::from_iter(workspace.active_session().map(Session::id))
        );
        workspace.set_window_focused(false);
        assert!(focused(&workspace).is_empty());
    }

    #[test]
    fn switching_projects_hides_the_drawer_and_keeps_it_for_return() {
        let mut workspace = tray_workspace();
        workspace.toggle_drawer(0);
        workspace.select_project(0);
        assert!(workspace.drawer_session().is_none());
        assert_eq!(tray_visibilities(&workspace)[0], Visibility::Hidden);
        workspace.select_project(1);
        assert_eq!(tray_visibilities(&workspace)[0], Visibility::Shown);
    }

    #[test]
    fn removing_the_open_tray_process_closes_its_drawer() {
        let mut workspace = tray_workspace();
        workspace.toggle_drawer(1);
        workspace.remove_tray(1);
        assert!(workspace.drawer_session().is_none());
        workspace.toggle_drawer(0);
        workspace.remove_tray(0);
        assert!(workspace.projects[1].tray.is_empty());
        assert!(workspace.drawer_session().is_none());
    }

    #[test]
    fn removing_a_tray_process_before_the_open_one_keeps_it_open() {
        let mut workspace = tray_workspace();
        let open = workspace.projects[1].tray[1].session.id();
        workspace.toggle_drawer(1);
        workspace.remove_tray(0);
        assert_eq!(workspace.drawer_session().map(Session::id), Some(open));
    }

    fn exit_status(code: i32) -> std::process::ExitStatus {
        std::os::unix::process::ExitStatusExt::from_raw(code << 8)
    }

    #[test]
    fn an_exit_status_becomes_exited_failed_or_stopped() {
        let mut process = tab("pnpm dev");
        assert_eq!(process.status, Status::Running);
        process.exited(exit_status(0));
        assert_eq!(process.status, Status::Exited);
        process.exited(exit_status(3));
        assert_eq!(process.status, Status::Failed("exit 3".to_owned()));
        let mut process = tab("pnpm dev");
        process.stop();
        process.exited(std::os::unix::process::ExitStatusExt::from_raw(1));
        assert_eq!(process.status, Status::Stopped);
        let mut killed = tab("killed");
        killed.exited(std::os::unix::process::ExitStatusExt::from_raw(9));
        assert_eq!(killed.status, Status::Failed("signal 9".to_owned()));
    }

    #[test]
    fn restarting_the_open_tray_process_keeps_its_drawer_shown() {
        let mut workspace = tray_workspace();
        workspace.toggle_drawer(0);
        let fresh = tab("pnpm dev");
        let id = fresh.session.id();
        let old = workspace.projects[1].tray[0].session.id();
        assert_eq!(workspace.locate(old), Some((1, Slot::Tray(0))));
        workspace.replace(1, Slot::Tray(0), fresh);
        assert_eq!(workspace.drawer_session().map(Session::id), Some(id));
        assert_eq!(tray_visibilities(&workspace)[0], Visibility::Shown);
        workspace.toggle_drawer(0);
        assert_eq!(tray_visibilities(&workspace)[0], Visibility::Hidden);
    }

    #[test]
    fn a_tabs_folder_is_named_as_the_project_open_for_it() {
        let folder = tempfile::tempdir().unwrap();
        let link = folder.path().join("link");
        std::os::unix::fs::symlink(folder.path(), &link).unwrap();
        let mut inside = tab("shell");
        inside.cwd = folder.path().canonicalize().ok();
        let session = inside.session.id();
        let mut workspace = Workspace::default();
        workspace.add_project(Project::new("/dev/benches".into(), vec![inside]));
        assert_eq!(
            workspace.tab_folder(session),
            folder.path().canonicalize().ok()
        );
        workspace.add_project(Project::new(link.clone(), Vec::new()));
        assert_eq!(workspace.tab_folder(session), Some(link));
    }

    #[test]
    fn revealing_a_session_shows_its_project_and_tab_or_drawer() {
        let mut workspace = tray_workspace();
        workspace.toggle_drawer(0);
        let shell = workspace.projects[0].tabs[1].session.id();
        workspace.reveal(shell);
        assert_eq!(workspace.active, 0);
        assert_eq!(active_title(&workspace), Some("shell"));
        assert_eq!(workspace.focused_session().map(Session::id), Some(shell));
        let test = workspace.projects[1].tray[1].session.id();
        workspace.reveal(test);
        assert_eq!(workspace.active, 1);
        assert_eq!(workspace.focused_session().map(Session::id), Some(test));
        assert_eq!(
            tray_visibilities(&workspace),
            [Visibility::Hidden, Visibility::Shown]
        );
        let vim = workspace.projects[1].tabs[0].session.id();
        workspace.reveal(vim);
        assert_eq!(workspace.focused_session().map(Session::id), Some(vim));
        workspace.reveal(0);
        assert_eq!(workspace.focused_session().map(Session::id), Some(vim));
    }

    #[test]
    fn revealing_a_tab_or_tray_process_closes_the_overlay() {
        let mut workspace = tray_workspace();
        let vim = workspace.projects[1].tabs[0].session.id();
        let test = workspace.projects[1].tray[1].session.id();
        for target in [vim, test] {
            workspace.show_overlay(Some(tab("lazygit")));
            workspace.reveal(target);
            let project = &workspace.projects[1];
            assert!(!project.overlay_open);
            assert_eq!(workspace.focused_session().map(Session::id), Some(target));
            assert_eq!(
                project.overlay.as_ref().map(|tab| tab.session.visibility()),
                Some(Visibility::Hidden)
            );
        }
    }

    #[test]
    fn showing_a_tab_clears_its_attention() {
        let mut workspace = workspace();
        workspace.projects[0].tabs[1].session.alert();
        assert_eq!(workspace.projects[0].attention(), Attention::Alert);
        workspace.select_project(0);
        assert_eq!(workspace.projects[0].attention(), Attention::Alert);
        workspace.select_tab(1);
        assert_eq!(workspace.projects[0].attention(), Attention::None);
    }

    #[test]
    fn a_failed_tray_process_alerts_its_project() {
        let mut workspace = tray_workspace();
        workspace.projects[1].tray[0].exited(exit_status(1));
        assert_eq!(workspace.projects[1].attention(), Attention::Alert);
    }

    #[test]
    fn an_alerted_tray_process_alerts_its_project() {
        let mut workspace = tray_workspace();
        workspace.projects[1].tray[0].session.alert();
        assert_eq!(workspace.projects[1].attention(), Attention::Alert);
        workspace.toggle_drawer(0);
        assert_eq!(workspace.projects[1].attention(), Attention::None);
    }

    #[test]
    fn an_alerted_overlay_alerts_its_project() {
        let mut workspace = workspace();
        workspace.show_overlay(Some(tab("lazygit")));
        workspace.hide_overlay();
        workspace.projects[1]
            .overlay
            .as_ref()
            .unwrap()
            .session
            .alert();
        assert_eq!(workspace.projects[1].attention(), Attention::Alert);
        workspace.show_overlay(None);
        assert_eq!(workspace.projects[1].attention(), Attention::None);
    }

    #[test]
    fn sessions_cover_every_tab() {
        assert_eq!(workspace().sessions().count(), 3);
    }

    #[test]
    fn a_snapshot_round_trips_through_json() {
        let mut workspace = tray_workspace();
        workspace.projects[1].tray[0].command = Some("pnpm dev".to_owned());
        workspace.projects[0].tabs[0].cwd = Some("/tmp".into());
        let saved = workspace.snapshot(true);
        let json = serde_json::to_string(&saved).unwrap();
        assert_eq!(
            serde_json::from_str::<SavedWorkspace>(&json).unwrap(),
            saved
        );
        assert!(saved.sidebar_hidden);
        assert_eq!(saved.active, 1);
        assert_eq!(saved.projects[0].tabs[0].cwd, Some("/tmp".into()));
        assert_eq!(
            saved.projects[1].tray[0].command.as_deref(),
            Some("pnpm dev")
        );
    }

    fn saved_tab(title: &str) -> SavedTab {
        SavedTab {
            title: title.to_owned(),
            command: Some(title.to_owned()),
            cwd: None,
        }
    }

    #[test]
    fn a_split_is_saved_by_tab_and_survives_a_restart_of_its_processes() {
        let root = tempfile::tempdir().unwrap();
        let mut workspace = Workspace::default();
        let tabs = vec![tab("claude"), tab("vim"), tab("shell")];
        workspace.add_project(Project::new(root.path().to_owned(), tabs));
        let ids: Vec<u64> = workspace.tab_sessions().map(Session::id).collect();
        workspace.split_tab(ids[2], ids[0], Edge::Right);
        let json = serde_json::to_string(&workspace.snapshot(false)).unwrap();
        let mut restored = Workspace::restore(serde_json::from_str(&json).unwrap());
        restored.replace(0, Slot::Tab(0), tab("claude"));
        let project = &restored.projects[0];
        let titles: Vec<&str> = (project.shown_split().unwrap().panes().iter())
            .filter_map(|pane| project.tabs.iter().find(|tab| tab.session.id() == *pane))
            .map(|tab| tab.title.as_str())
            .collect();
        assert_eq!(titles, ["claude", "shell"]);
    }

    #[test]
    fn another_windows_tabs_are_saved_with_their_project() {
        let mut saved = SavedWorkspace {
            projects: vec![saved_project("/a", 1)],
            ..SavedWorkspace::default()
        };
        let mut torn_off = saved_project("/a", 0);
        torn_off.splits = vec![Layout::Pane(1)];
        saved.add_project(&torn_off);
        saved.add_project(&saved_project("/b", 0));
        assert_eq!(saved.projects.len(), 2);
        assert_eq!(saved.projects[0].tabs.len(), 4);
        assert_eq!(saved.projects[0].active_tab, 1);
        assert_eq!(saved.projects[0].splits, [Layout::Pane(3)]);
    }

    fn saved_project(root: &str, active_tab: usize) -> SavedProject {
        SavedProject {
            root: root.into(),
            active_tab,
            tabs: vec![saved_tab("claude"), saved_tab("shell")],
            splits: Vec::new(),
            tray: vec![saved_tab("pnpm dev")],
        }
    }

    #[test]
    fn a_restored_workspace_waits_to_launch_with_its_tray_stopped() {
        let saved = SavedWorkspace {
            active: 1,
            sidebar_hidden: false,
            full_disk_access_asked: false,
            sidebar_width: None,
            dock_width: None,
            projects: vec![saved_project("/", 1), saved_project("/tmp", 0)],
        };
        let workspace = Workspace::restore(saved);
        assert_eq!(workspace.active, 1);
        assert_eq!(workspace.projects[0].active_tab, 1);
        assert!(workspace.projects.iter().all(|project| !project.launched));
        let tray = &workspace.projects[1].tray[0];
        assert_eq!(tray.status, Status::Stopped);
        assert_eq!(tray.command.as_deref(), Some("pnpm dev"));
    }

    #[test]
    fn restoring_skips_missing_folders_and_empty_projects_and_clamps_indices() {
        let mut empty = saved_project("/tmp", 0);
        empty.tabs.clear();
        let saved = SavedWorkspace {
            active: 7,
            sidebar_hidden: false,
            full_disk_access_asked: false,
            sidebar_width: None,
            dock_width: None,
            projects: vec![
                saved_project("/no/such/folder", 0),
                empty,
                saved_project("/", 9),
            ],
        };
        let workspace = Workspace::restore(saved);
        assert_eq!(workspace.projects.len(), 1);
        assert_eq!(workspace.active, 0);
        assert_eq!(workspace.projects[0].active_tab, 1);
    }

    #[test]
    fn launching_replaces_a_tab_and_keeps_it_shown() {
        let mut workspace = workspace();
        let fresh = tab("vim");
        let id = fresh.session.id();
        workspace.replace(1, Slot::Tab(0), fresh);
        assert_eq!(workspace.active_session().map(Session::id), Some(id));
        assert_eq!(
            workspace.projects[1].tabs[0].session.visibility(),
            Visibility::Shown
        );
    }

    #[test]
    fn changing_the_root_renames_the_project_and_persists() {
        let mut workspace = workspace();
        workspace.change_root("/c/site".into());
        let project = &workspace.projects[1];
        assert_eq!(
            (project.name.as_str(), project.root.as_path()),
            ("site", Path::new("/c/site"))
        );
        assert_eq!(
            workspace.snapshot(false).projects[1].root,
            Path::new("/c/site")
        );
        assert_eq!(workspace.projects[0].root, Path::new("/a"));
    }

    #[test]
    fn changing_to_another_projects_root_selects_it() {
        let mut workspace = workspace();
        workspace.select_project(1);
        workspace.change_root("/a".into());
        assert_eq!(workspace.active, 0);
        assert_eq!(workspace.projects[1].root, Path::new("/b"));
    }

    #[test]
    fn projects_are_found_by_root() {
        let workspace = workspace();
        assert_eq!(workspace.project_index(Path::new("/b")), Some(1));
    }
}
