//! The command centre's side of palette plugins: loading them for every window, the rows their
//! manifests offer, calling them, and running the effects they answer with.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use benches_core::LogErr;
use benches_core::config::{Config, Paths};
use benches_core::plugins::{self, Plugin};
use benches_core::process::Cancel;
use benches_platform::Link;
use benches_plugin::{
    Answer, Context, Effect, Enter, Filter, Manifest, Method, ProjectInfo, Request, Response, Row,
    RowIcon, Subject, SubjectKind, When,
};
use rune::Tx;
use serde_json::Value;

use crate::app::{State, move_project, open_project, open_tab, open_tray, run_command};
use crate::jump;
use crate::keymap::Command;
use crate::palette::{
    Action, CancelOnDrop, Outcome, Page, PageRow, RowAction, open_page, open_palette_with,
    rank_page, show_error, spawn_waking, start_busy,
};
use crate::panel::panels_of;
use crate::workspace::{Project, Workspace};
use benches_core::session::Session;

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
    fn new(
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

/// Finds the plugins in the bundled and user folders for every window.
pub(crate) fn load_plugins(state: &mut State) {
    let Some(paths) = &state.paths else { return };
    (state.fleet).load_plugins(&plugin_dirs(paths), &state.config);
}

/// The folders plugins are found in: the bundled ones, then the user's.
pub(crate) fn plugin_dirs(paths: &Paths) -> Vec<PathBuf> {
    let bundled = std::env::current_exe()
        .ok()
        .and_then(|exe| benches_platform::dirs::bundled_plugins_dir(&exe));
    // A debug build isn't bundled, so it takes the source tree's plugins, whose executables
    // `cargo build` leaves beside its own. Tests load only the plugins they ask for.
    let source = (cfg!(debug_assertions) && !cfg!(test))
        .then(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins"));
    bundled
        .into_iter()
        .chain(source)
        .chain([paths.plugins()])
        .collect()
}

/// The plugins in `dirs` that `config` leaves on, with its settings for them, and why any plugin
/// or setting was left out, which is logged.
pub(crate) fn find_plugins(dirs: &[PathBuf], config: &Config) -> (Vec<Plugin>, Vec<String>) {
    let (mut found, errors) = plugins::discover(dirs, &config.disabled_plugins);
    let mut errors: Vec<String> = errors.iter().map(|error| format!("{error:#}")).collect();
    for plugin in &mut found {
        if let Some(settings) = config.plugin_settings.get(plugin.name()) {
            errors.extend(plugin.configure(settings));
        }
    }
    for error in &errors {
        eprintln!("benches: plugin: {error}");
    }
    (found, errors)
}

const USAGE: &str = "usage: benches plugin schema
       benches plugin invoke NAME CONTRIBUTION [--arg TEXT] [--query TEXT] [--project DIR]
           [--subject DIR]";

/// `benches plugin schema|invoke`, run before the app starts.
pub(crate) fn cli_command(
    args: &[String],
    paths: Option<&Paths>,
    out: &mut impl std::io::Write,
) -> Result<()> {
    match args {
        [name] if name == "schema" => {
            write!(out, "{}", benches_plugin::schema()).context("print schema")
        }
        [name, args @ ..] if name == "invoke" => {
            invoke_from_cli(args, paths.context("HOME is not set")?, out)
        }
        _ => bail!(USAGE),
    }
}

/// Sends a plugin one request from the project in `--project`, else the current folder, finding
/// and running it as the app does, and prints its answer.
fn invoke_from_cli(args: &[String], paths: &Paths, out: &mut impl std::io::Write) -> Result<()> {
    let [name, contribution, flags @ ..] = args else {
        bail!(USAGE)
    };
    let (mut arg, mut query, mut project, mut subject) = (None, None, None, None);
    for pair in flags.chunks(2) {
        let [flag, value] = pair else { bail!(USAGE) };
        let slot = match flag.as_str() {
            "--arg" => &mut arg,
            "--query" => &mut query,
            "--project" => &mut project,
            "--subject" => &mut subject,
            _ => bail!(USAGE),
        };
        *slot = Some(value.clone());
    }
    let canonical =
        |path: PathBuf| (path.canonicalize()).with_context(|| format!("find {}", path.display()));
    let root = canonical(match project {
        Some(dir) => PathBuf::from(dir),
        None => std::env::current_dir().context("find the current folder")?,
    })?;
    let subject = subject
        .map(|path| canonical(PathBuf::from(path)).map(|path| Subject::Folder { path }))
        .transpose()?;

    let (config, error) = crate::windows::load_config(Some(paths));
    if let Some(error) = error {
        eprintln!("benches: config: {error:#}");
    }
    let dirs = plugin_dirs(paths);
    let (found, _) = find_plugins(&dirs, &config);
    let Some(plugin) = found.into_iter().find(|plugin| plugin.name() == name) else {
        if config.disabled_plugins.contains(name) {
            bail!("“{name}” is disabled in config.toml");
        }
        let dirs: Vec<String> = dirs.iter().map(|dir| dir.display().to_string()).collect();
        bail!("no plugin named “{name}” in {}", dirs.join(", "));
    };
    let prefix = (plugin.manifest.prefixes.iter()).find(|prefix| prefix.id == *contribution);
    if let Some(tray) = prefix.and_then(|prefix| prefix.tray.as_deref()) {
        let command = fill_in(tray, &[("{arg}", arg.as_deref().unwrap_or_default())]);
        bail!("prefix `{contribution}` runs `{command}` in the drawer, without the plugin");
    }
    let requires = plugin.manifest.requires.join(", ");
    let plugin = (plugins::available(&config.shell, vec![plugin]).pop()).with_context(|| {
        format!("the login shell lacks some of what “{name}” requires: {requires}")
    })?;

    let info = ProjectInfo {
        name: Project::name_of(&root),
        root: root.clone(),
    };
    let request = Request {
        method: if query.is_some() {
            Method::Query
        } else {
            Method::Invoke
        },
        arg,
        query,
        subject,
        context: Context {
            project: Some(info.clone()),
            cwd: Some(root),
            working_directory: config.working_directory.clone(),
            platform: std::env::consts::OS.to_owned(),
            projects: vec![info],
            ..Context::default()
        },
        ..Request::new(plugins::next_request_id(), contribution.clone())
    };
    let timeout = plugin.timeout(own_timeout(&plugin.manifest, contribution));
    let response = plugins::invoke(
        &config.shell,
        &plugin,
        &request,
        timeout,
        &Cancel::default(),
    )?;
    let json = serde_json::to_string_pretty(&response).context("encode the answer")?;
    writeln!(out, "{json}").context("print the answer")
}

/// The timeout the manifest gives `contribution`, as a command's `invoke` or the `id` of a
/// prefix, row action or provider.
fn own_timeout<'a>(manifest: &'a Manifest, contribution: &str) -> Option<&'a str> {
    let commands = (manifest.commands.iter())
        .filter(|command| command.invoke.as_deref() == Some(contribution))
        .map(|command| &command.timeout);
    let prefixes = (manifest.prefixes.iter())
        .filter(|prefix| prefix.id == contribution)
        .map(|prefix| &prefix.timeout);
    let row_actions = (manifest.row_actions.iter())
        .filter(|action| action.id == contribution)
        .map(|action| &action.timeout);
    let providers = (manifest.providers.iter())
        .filter(|provider| provider.id == contribution)
        .map(|provider| &provider.timeout);
    (commands.chain(prefixes).chain(row_actions).chain(providers)).find_map(Option::as_deref)
}

/// Whether the plugins or why some were left out changed since this window last showed them.
pub(crate) fn poll_plugins(state: &mut State) -> bool {
    let generation = state.fleet.poll_plugins();
    let changed = generation != state.plugins_shown;
    state.plugins_shown = generation;
    changed
}

/// The window the command centre is open in, which decides the contributions it offers.
#[derive(Clone, Copy)]
pub(crate) struct Here<'a> {
    pub(crate) workspace: &'a Workspace,
    pub(crate) torn_off: bool,
    pub(crate) files: &'a ProjectFiles,
}

impl Here<'_> {
    /// Whether a contribution with these conditions is offered.
    fn holds(&self, when: Option<When>, files: &[String]) -> bool {
        let when = match when {
            None => true,
            Some(When::Project) => self.workspace.project().is_some(),
            Some(When::TornOff) => self.torn_off,
            Some(When::NotTornOff) => !self.torn_off,
            Some(When::SeveralProjects) => self.workspace.projects.len() > 1,
        };
        when && (files.is_empty()
            || (self.workspace.project())
                .is_some_and(|project| self.files.holds_any(&project.root, files)))
    }
}

/// Which files the command centre found in project roots, for contributions' `files`. Rows are
/// built on every frame, so each path is looked for once, until the command centre next opens.
#[derive(Default)]
pub(crate) struct ProjectFiles(RefCell<HashMap<PathBuf, bool>>);

impl ProjectFiles {
    fn holds_any(&self, root: &Path, names: &[String]) -> bool {
        let mut found = self.0.borrow_mut();
        names.iter().any(|name| {
            let path = root.join(name);
            *found.entry(path).or_insert_with_key(|path| path.exists())
        })
    }

    pub(crate) fn forget(&mut self) {
        self.0.get_mut().clear();
    }
}

/// The rows a plugin's `query` answered with, and who filters them.
pub(crate) struct QueryRows {
    pub(crate) rows: Vec<PageRow>,
    pub(crate) filter: Filter,
}

/// The rows of the prefixes `query` starts with, a dynamic prefix's replaced by the rows its
/// plugin `answered` its call with, once it has.
pub(crate) fn prefix_actions(
    query: &str,
    answered: Option<(&PluginCall, &QueryRows)>,
    plugins: &[Plugin],
    here: Here,
) -> Vec<Action> {
    let rows = prefix_rows(query, plugins, here).into_iter();
    rows.flat_map(|(dynamic, action)| match (answered, &action) {
        (Some((answered, found)), Action::Plugin(call))
            if dynamic && found.filter == Filter::Host && answered.same_contribution(call) =>
        {
            let arg = call.arg.as_deref().unwrap_or_default();
            rank_page(&found.rows, arg)
                .into_iter()
                .map(|visible| Action::PrefixRow(Box::new(visible.row.clone()), arg.to_owned()))
                .collect()
        }
        (Some((answered, found)), Action::Plugin(call))
            if dynamic && !found.rows.is_empty() && answered == call =>
        {
            let arg = call.arg.as_deref().unwrap_or_default();
            found
                .rows
                .iter()
                .map(|row| Action::PrefixRow(Box::new(row.clone()), arg.to_owned()))
                .collect()
        }
        _ => vec![action],
    })
    .collect()
}

/// The first dynamic prefix `query` starts with, whose plugin is asked for rows to replace it.
pub(crate) fn dynamic_prefix(query: &str, plugins: &[Plugin], here: Here) -> Option<PluginCall> {
    let mut rows = prefix_rows(query, plugins, here).into_iter();
    rows.find_map(|(dynamic, action)| match action {
        Action::Plugin(call) if dynamic => Some(call),
        _ => None,
    })
}

/// The rows of the prefixes `query` starts with, each with whether it is dynamic. The manifest
/// check keeps a prefix with `tray`, which needs no plugin, from being dynamic.
fn prefix_rows(query: &str, plugins: &[Plugin], here: Here) -> Vec<(bool, Action)> {
    let project = (here.workspace.project()).map_or("", |project| &project.name);
    let mut rows = Vec::new();
    for plugin in plugins {
        for (prefix, arg) in plugin.prefixes(query) {
            if !here.holds(prefix.when, &prefix.files) {
                continue;
            }
            let template = match &prefix.label_with_arg {
                Some(template) if !arg.is_empty() => template,
                _ => &prefix.label,
            };
            let label = fill_in(template, &[("{arg}", arg), ("{project.name}", project)]);
            let action = match &prefix.tray {
                Some(tray) => {
                    let command = fill_in(tray, &[("{arg}", arg)]);
                    Action::Prefix {
                        label,
                        icon: prefix.icon,
                        effects: vec![Effect::OpenTray { command, cwd: None }],
                    }
                }
                None => Action::Plugin(PluginCall {
                    icon: prefix.icon,
                    arg: Some(arg.to_owned()),
                    ..PluginCall::new(
                        plugin,
                        &prefix.id,
                        label,
                        &prefix.busy,
                        &prefix.loading,
                        prefix.timeout.as_deref(),
                    )
                }),
            };
            rows.push((prefix.dynamic, action));
        }
    }
    rows
}

/// `template` with each placeholder replaced by its value, in one pass, so that a value such as
/// what is typed is never read as a placeholder itself.
fn fill_in(template: &str, values: &[(&str, &str)]) -> String {
    let mut filled = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        filled.push_str(&rest[..start]);
        rest = &rest[start..];
        let placeholder = values
            .iter()
            .find_map(|(name, value)| Some((rest.strip_prefix(name)?, *value)));
        match placeholder {
            Some((after, value)) => {
                filled.push_str(value);
                rest = after;
            }
            None => {
                filled.push('{');
                rest = &rest[1..];
            }
        }
    }
    filled.push_str(rest);
    filled
}

/// The id `[keys]` takes for a plugin's command.
pub(crate) fn command_id(plugin: &Plugin, command: &benches_plugin::CommandContribution) -> String {
    format!("{}:{}", plugin.name(), command.id)
}

/// The plugin commands offered here, each with its id.
pub(crate) fn command_actions(plugins: &[Plugin], here: Here) -> Vec<(String, Action)> {
    let mut actions = Vec::new();
    for plugin in plugins {
        for command in &plugin.manifest.commands {
            if !here.holds(command.when, &command.files) {
                continue;
            }
            let label = command.label.clone();
            // The manifest check leaves exactly one of `invoke` and `fill`.
            let action = match &command.invoke {
                Some(invoke) => Action::Plugin(PluginCall {
                    icon: command.icon,
                    ..PluginCall::new(
                        plugin,
                        invoke,
                        label,
                        &command.busy,
                        &command.loading,
                        command.timeout.as_deref(),
                    )
                }),
                None => {
                    let text = command.fill.clone().unwrap_or_default();
                    Action::Effects {
                        label,
                        icon: command.icon,
                        effects: vec![Effect::Fill { text }],
                    }
                }
            };
            actions.push((command_id(plugin, command), action));
        }
    }
    actions
}

/// The commands toggling the plugins' panels that are offered here.
pub(crate) fn panel_actions(plugins: &[Plugin], here: Here) -> Vec<Action> {
    (plugins.iter())
        .flat_map(|plugin| (plugin.manifest.panels.iter()).zip(panels_of(plugin)))
        .filter(|(panel, _)| here.holds(panel.when, &panel.files))
        .map(|(_, toggle)| Action::Panel(toggle))
        .collect()
}

/// The first plugin's row action on `subject`, which goes before the built-in one.
pub(crate) fn row_action(plugins: &[Plugin], subject: &Subject) -> Option<RowAction> {
    let kind = match subject {
        Subject::Folder { .. } => SubjectKind::Folder,
    };
    plugins.iter().find_map(|plugin| {
        let action = plugin
            .manifest
            .row_actions
            .iter()
            .find(|action| action.subject == kind)?;
        Some(RowAction {
            hint: action.hint.clone(),
            action: Action::Plugin(PluginCall {
                subject: Some(subject.clone()),
                ..PluginCall::new(
                    plugin,
                    &action.id,
                    action.hint.clone(),
                    &action.busy,
                    &action.loading,
                    action.timeout.as_deref(),
                )
            }),
        })
    })
}

/// Runs the plugin off the UI thread, keeping the command centre busy, or showing a page that
/// loads, until it answers.
pub(crate) fn invoke(state: &mut State, call: &PluginCall, tx: &mut Tx) {
    let cancel = Cancel::default();
    let answer = spawn_call(state, call, None, &cancel, {
        let call = call.clone();
        move |response| outcome(response?, &call)
    });
    let answer = match answer {
        Ok(answer) => answer,
        Err(error) => return show_error(state, &error),
    };
    match &call.busy {
        Some(label) => {
            let filter = call.arg.as_deref().unwrap_or_default();
            start_busy(state, label.clone(), filter, answer, cancel);
        }
        None => {
            let page = Page {
                loading: call
                    .loading
                    .clone()
                    .unwrap_or_else(|| "Loading…".to_owned()),
                pending: Some(answer),
                _cancel: CancelOnDrop(cancel),
                ..Page::loaded(Vec::new())
            };
            open_page(state, page, call.arg.as_deref().unwrap_or_default(), tx);
        }
    }
}

/// Asks the plugin `call` names, off the UI thread, for the rows matching `query`. Its failures
/// are logged, as the typing they follow goes on regardless.
pub(crate) fn query_rows(
    state: &State,
    call: &PluginCall,
    query: String,
    cancel: &Cancel,
) -> mpsc::Receiver<Option<QueryRows>> {
    let rows = spawn_call(state, call, Some(query), cancel, {
        let call = call.clone();
        move |response| query_answer(response, &call).log_err("plugin query")
    });
    rows.unwrap_or_else(|error| answered(Err(error)))
}

fn query_answer(response: Result<Response>, call: &PluginCall) -> Result<QueryRows> {
    let response = response?;
    let rows = match response.answer {
        Answer::Rows(rows) => rows,
        Answer::Error(message) => bail!(message),
        _ => bail!("{} answered a query without rows", call.plugin),
    };
    Ok(QueryRows {
        rows: rows.into_iter().map(|row| page_row(row, call)).collect(),
        filter: response.filter,
    })
}

/// How many folders the command centre offers for its query, at most.
const FOUND_FOLDERS: usize = 6;
const DEFAULT_MIN_CHARS: usize = 2;

/// What finds the command centre's folders, offered in this order.
enum Source {
    /// The jump command, such as `j`.
    Jump { command: String, query: String },
    Provider {
        plugin: usize,
        request: Box<Request>,
        timeout: Duration,
    },
}

impl Source {
    /// Failures are logged, as for `query_rows`.
    fn folders(&self, plugins: &[Plugin], shell: &Path, cancel: &Cancel) -> Vec<PathBuf> {
        match self {
            Source::Jump { command, query } => {
                (jump::lookup(shell, command, query, jump::TIMEOUT, cancel))
                    .log_err("jump command")
                    .flatten()
                    .into_iter()
                    .collect()
            }
            Source::Provider {
                plugin,
                request,
                timeout,
            } => {
                let plugin = &plugins[*plugin];
                let name = plugin.name();
                let answer = plugins::invoke(shell, plugin, request, *timeout, cancel);
                let subjects = match answer.map(|response| response.answer) {
                    Ok(Answer::Subjects(subjects)) => Ok(subjects),
                    Ok(Answer::Error(message)) => Err(anyhow!("{name}: {message}")),
                    Ok(_) => Err(anyhow!("{name} answered a provider query without subjects")),
                    Err(error) => Err(error),
                };
                let subjects = subjects.log_err("provider").into_iter().flatten();
                subjects.map(|Subject::Folder { path }| path).collect()
            }
        }
    }
}

/// Asks the jump command and every provider, off the UI thread and side by side, for the folders
/// matching `query`. It answers each time one of them does, with the folders found so far in
/// `Source` order without repeats, so a slow provider holds up no other.
pub(crate) fn find_folders(
    state: &State,
    query: String,
    cancel: &Cancel,
) -> mpsc::Receiver<Option<Vec<PathBuf>>> {
    let plugins = state.fleet.plugins();
    let typed = query.chars().count();
    let context = context(state);
    let jump = (state.config.jump_command.clone()).map(|command| Source::Jump {
        command,
        query: query.clone(),
    });
    let providers = (plugins.iter().enumerate())
        .flat_map(|(index, plugin)| {
            let providers = plugin.manifest.providers.iter();
            providers.map(move |provider| (index, plugin, provider))
        })
        .filter(|(_, _, provider)| typed >= provider.min_chars.unwrap_or(DEFAULT_MIN_CHARS))
        .map(|(index, plugin, provider)| Source::Provider {
            plugin: index,
            request: Box::new(Request {
                method: Method::Query,
                query: Some(query.clone()),
                context: context.clone(),
                ..Request::new(plugins::next_request_id(), provider.id.clone())
            }),
            timeout: plugin.timeout(provider.timeout.as_deref()),
        });
    let sources: Vec<(Source, Cancel)> = (jump.into_iter().chain(providers))
        .map(|source| (source, Cancel::default()))
        .collect();
    if sources.is_empty() {
        return answered(Ok(Vec::new()));
    }
    let (sender, receiver) = mpsc::channel();
    let (shell, cancel, waker) = (
        state.config.shell.clone(),
        cancel.clone(),
        state.waker.clone(),
    );
    std::thread::spawn(move || {
        let cancels: Vec<Cancel> = sources.iter().map(|(_, cancel)| cancel.clone()).collect();
        let stop = move || {
            for cancel in cancels {
                cancel.cancel().log_err("cancel a folder source");
            }
        };
        cancel.waiting(stop, || {
            std::thread::scope(|scope| {
                let (found_sender, found) = mpsc::channel();
                for (index, (source, cancel)) in sources.iter().enumerate() {
                    let (found_sender, plugins, shell) = (found_sender.clone(), &plugins, &shell);
                    scope.spawn(move || {
                        // Fails only once nothing waits for the folders.
                        found_sender
                            .send((index, source.folders(plugins, shell, cancel)))
                            .ok();
                    });
                }
                drop(found_sender);
                let mut answered = vec![Vec::new(); sources.len()];
                for (index, folders) in found {
                    answered[index] = folders;
                    let mut merged: Vec<PathBuf> = Vec::new();
                    for folder in answered.iter().flatten() {
                        if !merged.contains(folder) {
                            merged.push(folder.clone());
                        }
                    }
                    merged.truncate(FOUND_FOLDERS);
                    if sender.send(Some(merged)).is_err() {
                        break;
                    }
                    if let Some(waker) = &waker {
                        waker();
                    }
                }
            })
        });
    });
    receiver
}

/// A receiver already holding `answer`, or nothing if it failed, which is logged.
fn answered<T>(answer: Result<T>) -> mpsc::Receiver<Option<T>> {
    let (sender, receiver) = mpsc::channel();
    sender.send(answer.log_err("plugin query")).ok();
    receiver
}

/// Sends `call` to its plugin off the UI thread, as an invoke or, with `query`, a query, then
/// wakes the window to take what `then` makes of the answer. Fails if the plugin is no longer
/// loaded.
fn spawn_call<T: Send + 'static>(
    state: &State,
    call: &PluginCall,
    query: Option<String>,
    cancel: &Cancel,
    then: impl FnOnce(Result<Response>) -> T + Send + 'static,
) -> Result<mpsc::Receiver<T>> {
    let plugins = state.fleet.plugins();
    let index = plugins
        .iter()
        .position(|plugin| plugin.name() == call.plugin)
        .with_context(|| format!("The {} plugin is no longer loaded", call.plugin))?;
    let request = Request {
        method: if query.is_some() {
            Method::Query
        } else {
            Method::Invoke
        },
        arg: call.arg.clone(),
        subject: call.subject.clone(),
        data: call.data.clone(),
        query,
        context: context(state),
        ..Request::new(plugins::next_request_id(), call.contribution.clone())
    };
    let (shell, timeout, cancel) = (state.config.shell.clone(), call.timeout, cancel.clone());
    Ok(spawn_waking(state.waker.clone(), move || {
        then(plugins::invoke(
            &shell,
            &plugins[index],
            &request,
            timeout,
            &cancel,
        ))
    }))
}

pub(crate) fn project_info(project: &Project) -> ProjectInfo {
    ProjectInfo {
        root: project.root.clone(),
        name: project.name.clone(),
    }
}

pub(crate) fn context(state: &State) -> Context {
    Context {
        project: state.workspace.project().map(project_info),
        cwd: state.session().and_then(Session::cwd),
        working_directory: state.config.working_directory.clone(),
        platform: std::env::consts::OS.to_owned(),
        projects: state.workspace.projects.iter().map(project_info).collect(),
        // Each plugin's own go in as its request is sent.
        ..Context::default()
    }
}

fn outcome(response: Response, call: &PluginCall) -> Result<Outcome> {
    match response.answer {
        Answer::Effects(effects) => Ok(Outcome::Run(Action::Effects {
            label: call.label.clone(),
            icon: call.icon,
            effects,
        })),
        Answer::Rows(rows) => Ok(Outcome::Rows {
            rows: rows.into_iter().map(|row| page_row(row, call)).collect(),
            requery: (response.filter == Filter::Plugin).then(|| call.clone()),
        }),
        Answer::Error(message) => Err(anyhow!(message)),
        Answer::Subjects(_) => bail!(
            "{} answered with subjects, which only providers do",
            call.plugin
        ),
    }
}

/// A row of a page `call` answered, whose own invoke goes to the same plugin.
fn page_row(row: Row, call: &PluginCall) -> PageRow {
    let icon = row.icon.or(call.icon);
    let action = |enter| match enter {
        Enter::Effects(effects) => Action::Effects {
            label: row.label.clone(),
            icon,
            effects,
        },
        Enter::Invoke { invoke } => Action::Plugin(PluginCall {
            contribution: invoke,
            label: row.label.clone(),
            icon,
            arg: None,
            data: row.data.clone(),
            ..call.clone()
        }),
    };
    PageRow {
        action: action(row.enter),
        alternative: row.alt.map(|alt| RowAction {
            hint: alt.hint,
            action: action(alt.enter),
        }),
        label: row.label,
        detail: row.detail,
        keywords: row.keywords,
    }
}

/// Runs `effects` in order, stopping at the first that fails to show why in the command centre.
pub(crate) fn run_effects(state: &mut State, effects: &[Effect], tx: &mut Tx) {
    for effect in effects {
        if let Err(error) = run_effect(state, effect, tx) {
            show_error(state, &error);
            return;
        }
    }
}

fn run_effect(state: &mut State, effect: &Effect, tx: &mut Tx) -> Result<()> {
    match effect {
        Effect::OpenProject { path } => open_project(state, path.clone()),
        Effect::OpenTab {
            title,
            command,
            cwd,
        } => {
            ensure!(
                state.workspace.project().is_some(),
                "No project to open a tab in"
            );
            open_tab(state, title, command.as_deref(), cwd.as_deref());
        }
        Effect::OpenTray { command, cwd } => {
            ensure!(
                state.workspace.project().is_some(),
                "No project to run a command in"
            );
            open_tray(state, command, cwd.as_deref());
        }
        Effect::SwitchProject { root } => {
            let index = state
                .workspace
                .project_index(root)
                .with_context(|| format!("No open project at {}", root.display()))?;
            state.workspace.select_project(index);
        }
        Effect::MoveProject { path } => move_project(state, path),
        Effect::RunCommand { id } => {
            let torn_off = state.is_torn_off();
            let spec = Command::from_id(id)
                .filter(|spec| (spec.enabled)(&state.workspace, &state.config, torn_off))
                .with_context(|| format!("No command “{id}” here"))?;
            run_command(state, spec.command, tx);
        }
        Effect::Fill { text } => open_palette_with(state, text, tx),
        Effect::OpenUrl { url } => {
            let link = Link::Url(url.clone());
            std::thread::spawn(move || benches_platform::open(&link).log_err("open url"));
        }
        Effect::Error { message } => bail!("{message}"),
        Effect::Close => state.palette.close(),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use benches_core::config::{Config, Paths};
    use rune::{Key, Mods, Runtime};

    use super::*;
    use crate::palette::palette_actions;
    use crate::test_support::*;

    /// Its timeout outlasts the tests' own waits, as a busy CI runner can stall for over the default.
    const MANIFEST: &str = r#"
name = "stub"
exec = "run"
timeout = "30s"

[[command]]
id = "list-command"
label = "Browse stub things"
invoke = "list"
loading = "Loading stub things…"

[[command]]
id = "fill"
label = "Fill stub"
fill = "stub "

[[command]]
id = "sidebar"
label = "Plugin sidebar"
invoke = "sidebar"
busy = "Toggling…"

[[prefix]]
id = "fail"
prefix = "fail "
arg = '^\S+$'
label = "Fail {arg}"
busy = "Failing…"

[[prefix]]
id = "find"
prefix = "find "
arg = '^\S+$'
label = "Find {arg}"
busy = "Finding…"

[[prefix]]
id = "slow"
prefix = "slow"
label = "Wait"
busy = "Waiting…"

[[prefix]]
id = "list"
prefix = "stub"
arg = '^(| .*)$'
label = "Stub things of {project.name}"
label_with_arg = "Stub things of {project.name} matching “{arg}”"
when = "project"

[[prefix]]
id = "search"
prefix = "search "
arg = '^\S+$'
label = "Search for {arg}"
dynamic = true

[[prefix]]
id = "recipes"
prefix = "rec "
arg = '^.*$'
label = "Search recipes"
label_with_arg = "Search recipes for {arg}"
dynamic = true

[[prefix]]
id = "rec_run"
prefix = "rec "
arg = '^\S.*$'
label = "Run “rec {arg}”"
tray = "rec {arg}"

[[prefix]]
id = "everything"
prefix = "everything"
label = "Everything"

[[command]]
id = "recipes"
label = "Run just recipe…"
fill = "just "
files = ["justfile", "Justfile"]

[[prefix]]
id = "just"
prefix = "just "
arg = '^\S+$'
label = "Run just {arg}"
files = ["justfile", "Justfile"]

[[prefix]]
id = "run"
prefix = "just "
arg = '^\S.*$'
label = "Run “just {arg}”"
tray = "just {arg}"

[[row_action]]
id = "list"
subject = "folder"
hint = "stub things"
"#;

    /// Answers by contribution, keeping the last request in `request.json` in its folder.
    const SCRIPT: &str = r#"read -r line
printf '%s\n' "$line" > request.json
id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
case "$line" in
*'"contribution":"recipes"'*)
    query=$(printf '%s' "$line" | sed 's/.*"query":"\([^"]*\)".*/\1/')
    echo "$query" >> queries
    printf '{"id":%s,"rows":[{"label":"docs","detail":"Build the docs","enter":["close"]},{"label":"docs-serve","detail":"Preview the docs","enter":["close"],"alt":{"hint":"arguments","enter":[{"fill":{"text":"rec docs-serve "}}]}},{"label":"check","detail":"Run tests","enter":["close"]}]}\n' "$id" ;;
*'"method":"query"'*)
    query=$(printf '%s' "$line" | sed 's/.*"query":"\([^"]*\)".*/\1/')
    echo "$query" >> queries
    printf '{"id":%s,"rows":[{"label":"%s first","enter":["close"]},{"label":"zz second","enter":["close"]}],"filter":"plugin"}\n' "$id" "$query" ;;
*'"contribution":"everything"'*)
    printf '{"id":%s,"rows":[{"label":"alpha","enter":["close"]},{"label":"beta","enter":["close"]}],"filter":"plugin"}\n' "$id" ;;
*'"contribution":"list"'*)
    printf '{"id":%s,"rows":[{"label":"main","detail":"~/dev/main","enter":[{"open_project":{"path":"/dev/main"}}]},{"label":"feature","data":{"n":1},"enter":{"invoke":"open"},"alt":{"hint":"move here","enter":[{"move_project":{"path":"/dev/feature"}}]}}]}\n' "$id" ;;
*'"contribution":"open"'*)
    printf '{"id":%s,"effects":[{"open_project":{"path":"/dev/feature"}}]}\n' "$id" ;;
*'"contribution":"fail"'*)
    printf '{"id":%s,"error":"✗ no such thing"}\n' "$id" ;;
*'"contribution":"sidebar"'*)
    printf '{"id":%s,"effects":[{"run_command":{"id":"toggle_sidebar"}}]}\n' "$id" ;;
*'"contribution":"find"'*)
    printf '{"id":%s,"rows":[{"label":"alpha","enter":["close"]},{"label":"find alpha","enter":["close"]}]}\n' "$id" ;;
*'"contribution":"slow"'*)
    echo $$ > pid
    sleep 30 ;;
esac"#;

    /// The stub plugin, loaded from the folder that holds it.
    fn stub() -> (tempfile::TempDir, Vec<Plugin>) {
        load_stub(MANIFEST, SCRIPT)
    }

    fn last_request(dir: &tempfile::TempDir) -> Request {
        let request = std::fs::read_to_string(dir.path().join("stub/request.json")).unwrap();
        serde_json::from_str(&request).unwrap()
    }

    /// The command centre open with the stub plugin loaded.
    fn plugin_runtime() -> (tempfile::TempDir, Runtime<State>) {
        let (dir, plugins) = stub();
        let runtime = palette_runtime();
        runtime.state.fleet.set_plugins(plugins);
        (dir, runtime)
    }

    fn type_and_enter(runtime: &mut Runtime<State>, text: &str) {
        press(runtime, Key::Text(text.into()), Mods::default());
        press(runtime, Key::Enter, Mods::default());
    }

    fn wait_for_answer(runtime: &mut Runtime<State>) {
        frame_until(runtime, "the plugin to answer", |runtime| {
            let palette = &runtime.state.palette;
            palette.busy.is_none()
                && palette
                    .page
                    .as_ref()
                    .is_none_or(|page| page.pending.is_none())
        });
    }

    fn label(action: &Action) -> String {
        action.label(Path::new("/"))
    }

    /// The main window's command centre's rows for `query`.
    fn offered(query: &str, workspace: &Workspace, plugins: &[Plugin]) -> Vec<Action> {
        let here = Here {
            workspace,
            torn_off: false,
            files: &ProjectFiles::default(),
        };
        palette_actions(query, None, &[], here, &Config::default(), plugins)
    }

    #[test]
    fn a_prefix_offers_its_row_first_with_its_label_filled_in() {
        let (_dir, plugins) = stub();
        let actions = |query, workspace: &Workspace| offered(query, workspace, &plugins);
        let workspace = one_project();
        assert_eq!(
            label(&actions("stub", &workspace)[0]),
            "Stub things of benches"
        );
        assert_eq!(
            label(&actions("stub fe", &workspace)[0]),
            "Stub things of benches matching “fe”"
        );
        assert_eq!(
            label(&actions("stub {project.name}", &workspace)[0]),
            "Stub things of benches matching “{project.name}”",
            "what is typed isn't read as a placeholder"
        );
        assert!(
            !actions("stubx", &workspace)
                .iter()
                .any(|action| matches!(action, Action::Plugin(_)))
        );
        let without_project = actions("stub", &Workspace::default());
        assert!(
            without_project
                .iter()
                .all(|action| !label(action).starts_with("Stub things")),
            "{without_project:?}"
        );
    }

    #[test]
    fn a_contribution_needing_files_is_offered_only_in_a_project_root_holding_one() {
        let (_dir, mut runtime) = plugin_runtime();
        let root = tempfile::tempdir().unwrap();
        let workspace = &mut runtime.state.workspace;
        workspace.add_project(Project::new(root.path().to_owned(), Vec::new()));
        let offers = |runtime: &mut Runtime<State>| {
            let wanted = [
                ("just recipe", "Run just recipe…"),
                ("just build", "Run just build"),
            ];
            wanted.map(|(query, wanted)| {
                runtime.state.palette.edit = rune::TextEdit::new(query);
                shown_labels(runtime).iter().any(|label| label == wanted)
            })
        };
        assert_eq!(offers(&mut runtime), [false, false]);
        std::fs::write(root.path().join("Justfile"), "").unwrap();
        assert_eq!(
            offers(&mut runtime),
            [false, false],
            "looked for once per opening"
        );
        press(&mut runtime, Key::Escape, Mods::default());
        press_command(&mut runtime, Command::Palette);
        assert_eq!(offers(&mut runtime), [true, true]);
        runtime.state.workspace.select_project(0);
        assert_eq!(offers(&mut runtime), [false, false], "another project");
        let (_dir, plugins) = stub();
        let nowhere = offered("just recipe", &Workspace::default(), &plugins);
        assert!(
            nowhere
                .iter()
                .all(|action| label(action) != "Run just recipe…"),
            "no project"
        );
    }

    #[test]
    fn plugin_commands_rank_with_the_built_in_ones_once_something_is_typed() {
        let (_dir, plugins) = stub();
        let actions = |query| offered(query, &one_project(), &plugins);
        assert_eq!(label(&actions("browse")[0]), "Browse stub things");
        assert!(
            actions("")
                .iter()
                .all(|action| !matches!(action, Action::Plugin(_)))
        );
    }

    #[test]
    fn a_page_from_a_plugin_filters_and_enter_runs_a_rows_effects() {
        let (_dir, mut runtime) = plugin_runtime();
        type_and_enter(&mut runtime, "stub ma");
        assert_eq!(runtime.state.palette.edit.text, "ma");
        assert!(runtime.find("palette-0").is_some());
        wait_for_answer(&mut runtime);
        let shown: Vec<String> = runtime
            .state
            .palette
            .page
            .iter()
            .flat_map(|page| &page.rows)
            .map(|row| row.label.clone())
            .collect();
        assert_eq!(shown, ["main", "feature"]);
        press(&mut runtime, Key::Enter, Mods::default());
        let workspace = &runtime.state.workspace;
        assert_eq!(
            workspace.projects.last().unwrap().root,
            Path::new("/dev/main")
        );
        assert!(!runtime.state.palette.open);
    }

    #[test]
    fn a_row_that_invokes_the_plugin_sends_its_data_back() {
        let (dir, mut runtime) = plugin_runtime();
        type_and_enter(&mut runtime, "stub feature");
        wait_for_answer(&mut runtime);
        press(&mut runtime, Key::Enter, Mods::default());
        wait_for_answer(&mut runtime);
        let workspace = &runtime.state.workspace;
        assert_eq!(
            workspace.projects.last().unwrap().root,
            Path::new("/dev/feature")
        );
        let request = last_request(&dir);
        assert_eq!(request.contribution, "open");
        assert_eq!(request.data, Some(serde_json::json!({"n": 1})));
        assert_eq!(request.context.project.unwrap().name, "benches");
    }

    #[test]
    fn page_rows_take_their_contributions_icon_unless_they_name_their_own() {
        let call = |icon| PluginCall {
            plugin: "stub".to_owned(),
            contribution: "list".to_owned(),
            label: "Browse stub things".to_owned(),
            icon,
            arg: None,
            subject: None,
            data: None,
            busy: None,
            loading: None,
            timeout: Duration::from_secs(5),
        };
        let icon = |row: serde_json::Value, icon| {
            let row = serde_json::from_value(row).unwrap();
            page_row(row, &call(icon)).action.icon().name
        };
        let effects = serde_json::json!({"label": "main", "enter": []});
        let invoke = serde_json::json!({"label": "main", "enter": {"invoke": "open"}});
        let own = serde_json::json!({"label": "main", "icon": "folder", "enter": []});
        assert_eq!(icon(effects.clone(), Some(RowIcon::Branch)), "branch");
        assert_eq!(icon(invoke, Some(RowIcon::Branch)), "branch");
        assert_eq!(icon(own, Some(RowIcon::Branch)), "folder");
        assert_eq!(icon(effects, None), "plugin");
    }

    #[test]
    fn a_persistent_plugin_answers_a_page_and_its_rows_from_one_process() {
        let manifest = MANIFEST.replace("exec = \"run\"", "exec = \"run\"\nmode = \"persistent\"");
        let body = SCRIPT.strip_prefix("read -r line\n").unwrap();
        let script = format!("echo $$ >> pids\nwhile read -r line; do\n{body}\ndone");
        let (dir, plugins) = load_stub(&manifest, &script);
        let mut runtime = palette_runtime();
        runtime.state.fleet.set_plugins(plugins);
        type_and_enter(&mut runtime, "stub feature");
        wait_for_answer(&mut runtime);
        press(&mut runtime, Key::Enter, Mods::default());
        wait_for_answer(&mut runtime);
        let workspace = &runtime.state.workspace;
        assert_eq!(
            workspace.projects.last().unwrap().root,
            Path::new("/dev/feature")
        );
        let pids = std::fs::read_to_string(dir.path().join("stub/pids")).unwrap();
        assert_eq!(pids.lines().count(), 1, "{pids}");
    }

    fn shown_labels(runtime: &Runtime<State>) -> Vec<String> {
        let actions = runtime.state.palette_rows(false).actions;
        actions.iter().map(label).collect()
    }

    fn queries(dir: &tempfile::TempDir) -> Vec<String> {
        let queries = std::fs::read_to_string(dir.path().join("stub/queries")).unwrap_or_default();
        queries.lines().map(str::to_owned).collect()
    }

    #[test]
    fn a_dynamic_prefix_asks_once_typing_pauses_and_its_rows_replace_it() {
        let (dir, mut runtime) = plugin_runtime();
        press(&mut runtime, Key::Text("search fo".into()), Mods::default());
        assert_eq!(shown_labels(&runtime)[0], "Search for fo");
        press(&mut runtime, Key::Text("o".into()), Mods::default());
        frame_until(&mut runtime, "the plugin's rows", |runtime| {
            shown_labels(runtime)[0] == "foo first"
        });
        assert_eq!(shown_labels(&runtime)[1], "zz second");
        assert_eq!(queries(&dir), ["foo"], "one query once typing paused");
        let request = last_request(&dir);
        assert_eq!(
            (request.method, request.contribution.as_str()),
            (Method::Query, "search")
        );
        press(&mut runtime, Key::Text("d".into()), Mods::default());
        assert_eq!(
            shown_labels(&runtime)[0],
            "Search for food",
            "rows for another query don't stay"
        );
        press(&mut runtime, Key::Enter, Mods::default());
        wait_for_answer(&mut runtime);
    }

    #[test]
    fn a_host_filtered_dynamic_prefix_caches_filters_locally_and_keeps_detail_and_alt() {
        let (dir, mut runtime) = plugin_runtime();
        press(&mut runtime, Key::Text("rec ".into()), Mods::default());
        assert_eq!(shown_labels(&runtime)[0], "Search recipes");
        frame_until(&mut runtime, "the plugin's rows", |runtime| {
            shown_labels(runtime)[0] == "docs  Build the docs"
        });
        assert_eq!(
            shown_labels(&runtime)[..3],
            [
                "docs  Build the docs",
                "docs-serve  Preview the docs",
                "check  Run tests",
            ]
        );
        assert_eq!(queries(&dir), [""]);

        press(&mut runtime, Key::Text("d".into()), Mods::default());
        assert_eq!(
            shown_labels(&runtime)[..3],
            [
                "docs  Build the docs",
                "docs-serve  Preview the docs",
                "Run “rec d”",
            ]
        );
        let first = &runtime.state.palette_rows(false).actions[0];
        let shown = label(first);
        assert_eq!(first.matched(&shown, "rec d"), [0]);

        press(&mut runtime, Key::Text("ocs-".into()), Mods::default());
        assert_eq!(
            shown_labels(&runtime)[..2],
            ["docs-serve  Preview the docs", "Run “rec docs-”"]
        );
        assert_eq!(queries(&dir), [""], "further typing filters locally");

        press(&mut runtime, Key::Enter, Mods::CMD);
        assert!(runtime.state.palette.open);
        assert_eq!(runtime.state.palette.edit.text, "rec docs-serve ");

        press(&mut runtime, Key::Text("nope".into()), Mods::default());
        assert_eq!(
            shown_labels(&runtime)[0],
            "Run “rec docs-serve nope”",
            "no matches leaves the fallback prefix on top"
        );
    }

    #[test]
    fn a_page_the_plugin_filters_asks_it_with_what_is_typed_and_keeps_its_order() {
        let (dir, mut runtime) = plugin_runtime();
        type_and_enter(&mut runtime, "everything");
        wait_for_answer(&mut runtime);
        let shown = |runtime: &Runtime<State>| -> Vec<String> {
            let page = runtime.state.palette.page.as_ref().unwrap();
            page.rows.iter().map(|row| row.label.clone()).collect()
        };
        assert_eq!(shown(&runtime), ["alpha", "beta"]);
        assert!(queries(&dir).is_empty());
        press(&mut runtime, Key::Text("al".into()), Mods::default());
        frame_until(&mut runtime, "the plugin's rows", |runtime| {
            shown(runtime) == ["al first", "zz second"]
        });
        assert_eq!(queries(&dir), ["al"]);
        assert_eq!(
            runtime.state.visible_rows().len(),
            2,
            "unfiltered by the host"
        );
        assert_eq!(last_request(&dir).contribution, "everything");
    }

    /// A provider finding `/dev/site` and two folders named after the query, keeping its queries
    /// in `queries`.
    /// A provider answering `/dev`, which the jump command `JUMP_TO_DEV` finds too, and two
    /// folders named after the query, after running `before`.
    fn provider_after(before: &str) -> (tempfile::TempDir, Plugin) {
        let manifest = "name = \"places\"\nexec = \"run\"\ntimeout = \"30s\"\n[[provider]]\nid = \"folders\"\nsubject = \"folder\"\n";
        let script = format!(
            r#"read -r line
{before}
id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
query=$(printf '%s' "$line" | sed 's/.*"query":"\([^"]*\)".*/\1/')
echo "$query" >> queries
printf '{{"id":%s,"subjects":[{{"folder":{{"path":"/dev"}}}},{{"folder":{{"path":"/dev/%s-a"}}}},{{"folder":{{"path":"/dev/%s-b"}}}}]}}\n' "$id" "$query" "$query""#
        );
        let (dir, mut plugins) = load_stub(manifest, &script);
        (dir, plugins.remove(0))
    }

    fn provider() -> (tempfile::TempDir, Plugin) {
        provider_after("")
    }

    /// A jump command that finds `/dev` whatever the query.
    const JUMP_TO_DEV: &str = "cd /dev; :";

    #[test]
    fn provider_folders_follow_the_jump_folder_without_repeats_and_take_row_actions() {
        let (stub_dir, mut plugins) = stub();
        let (_provider_dir, provider) = provider();
        plugins.push(provider);
        let mut runtime = palette_runtime();
        runtime.state.config.jump_command = Some(JUMP_TO_DEV.to_owned());
        runtime.state.fleet.set_plugins(plugins);
        press(&mut runtime, Key::Text("site".into()), Mods::default());
        frame_until(&mut runtime, "both sources' folders", |runtime| {
            runtime.state.found_folders().len() == 3
        });
        let actions = runtime.state.palette_rows(false).actions;
        let folders: Vec<&Action> = (actions.iter())
            .filter(|action| matches!(action, Action::Jump(_)))
            .collect();
        let jump = |path: &str| Action::Jump(PathBuf::from(path));
        assert_eq!(
            folders,
            [&jump("/dev"), &jump("/dev/site-a"), &jump("/dev/site-b")]
        );
        let first = actions.iter().position(|action| *action == jump("/dev"));
        let second = actions
            .iter()
            .position(|action| *action == jump("/dev/site-a"));
        assert_eq!(second, first.map(|first| first + 1));
        runtime.state.palette.selected = second.unwrap();
        press(&mut runtime, Key::Enter, command());
        wait_for_answer(&mut runtime);
        assert_eq!(
            last_request(&stub_dir).subject,
            Some(Subject::Folder {
                path: PathBuf::from("/dev/site-a")
            })
        );
    }

    #[test]
    fn providers_wait_for_two_characters() {
        let (dir, provider) = provider();
        let state = workspace_state();
        state.fleet.set_plugins(vec![provider]);
        let found = |query: &str| {
            let found = find_folders(&state, query.to_owned(), &Cancel::default());
            found.recv_timeout(Duration::from_secs(15)).unwrap()
        };
        assert_eq!(found("s"), Some(Vec::new()));
        assert!(!dir.path().join("stub/queries").exists());
        assert_eq!(found("si").map(|folders| folders.len()), Some(3));
    }

    #[test]
    fn a_slow_provider_holds_up_no_jump_folder() {
        let (_dir, provider) = provider_after("sleep 30");
        let mut state = workspace_state();
        state.config.jump_command = Some(JUMP_TO_DEV.to_owned());
        state.fleet.set_plugins(vec![provider]);
        let cancel = Cancel::default();
        let found = find_folders(&state, "site".to_owned(), &cancel);
        assert_eq!(
            found.recv_timeout(Duration::from_secs(15)).unwrap(),
            Some(vec![PathBuf::from("/dev")])
        );
        cancel.cancel().unwrap();
        let ended = std::iter::from_fn(|| Some(found.recv_timeout(Duration::from_secs(15))))
            .find_map(Result::err);
        assert_eq!(
            ended,
            Some(mpsc::RecvTimeoutError::Disconnected),
            "the lookup ends once cancelled"
        );
    }

    #[test]
    fn command_enter_runs_a_rows_alternative_which_moves_the_project() {
        let (_dir, mut runtime) = plugin_runtime();
        let projects = runtime.state.workspace.projects.len();
        type_and_enter(&mut runtime, "stub feature");
        wait_for_answer(&mut runtime);
        runtime.frame(1000.0);
        assert!(runtime.find("palette-alternative").is_some());
        press(&mut runtime, Key::Enter, command());
        let workspace = &runtime.state.workspace;
        assert_eq!(workspace.projects.len(), projects);
        let project = workspace.project().unwrap();
        assert_eq!(project.root, Path::new("/dev/feature"));
        assert_eq!(project.name, "feature");
        assert!(!runtime.state.palette.open);
    }

    #[test]
    fn a_shortcut_runs_a_plugins_command_and_shows_beside_its_row() {
        let (_dir, mut runtime) = plugin_runtime();
        let bind = |runtime: &mut Runtime<State>, id: &str| {
            runtime.state.config.keys = [(id.to_owned(), "mod+alt+y".to_owned())].into();
        };
        bind(&mut runtime, "stub:list-command");
        press_chord(&mut runtime, "mod+alt+y");
        assert!(runtime.state.palette.open);
        assert!(runtime.state.palette.page.is_some());
        press(&mut runtime, Key::Escape, Mods::default());
        press_command(&mut runtime, crate::keymap::Command::Palette);
        press(
            &mut runtime,
            Key::Text("Browse stub".into()),
            Mods::default(),
        );
        assert!(runtime.find("palette-shortcut").is_some());
        press(&mut runtime, Key::Escape, Mods::default());

        bind(&mut runtime, "missing:command");
        press_chord(&mut runtime, "mod+alt+y");
        assert!(!runtime.state.palette.open);
    }

    #[test]
    fn a_plugin_error_shows_in_the_command_centre() {
        let (_dir, mut runtime) = plugin_runtime();
        type_and_enter(&mut runtime, "fail x");
        assert!(runtime.state.palette.busy.is_some());
        wait_for_answer(&mut runtime);
        runtime.frame(1000.0);
        assert!(runtime.state.palette.open);
        assert_eq!(
            runtime.state.palette.error.as_deref(),
            Some("✗ no such thing")
        );
        assert!(runtime.find("palette-error").is_some());
    }

    #[track_caller]
    fn assert_ends_a_busy_plugin(close: impl FnOnce(&mut Runtime<State>)) {
        let (dir, mut runtime) = plugin_runtime();
        type_and_enter(&mut runtime, "slow");
        assert!(runtime.find("palette-0").is_some());
        let pid = wait_for_pid(&dir.path().join("stub/pid"));
        close(&mut runtime);
        assert!(runtime.state.palette.busy.is_none());
        assert!(!runtime.state.palette.open);
        wait_for_pid_exit(pid, Duration::from_secs(15), "plugin");
    }

    #[test]
    fn escape_ends_a_busy_plugin() {
        assert_ends_a_busy_plugin(|runtime| press(runtime, Key::Escape, Mods::default()));
    }

    #[test]
    fn clicking_outside_the_command_centre_ends_a_busy_plugin() {
        assert_ends_a_busy_plugin(click_outside_palette);
    }

    #[test]
    fn rows_from_a_busy_call_open_filtered_by_its_argument_with_the_top_row_selected() {
        let (_dir, mut runtime) = plugin_runtime();
        type_and_enter(&mut runtime, "find al");
        assert!(runtime.state.palette.busy.is_some());
        wait_for_answer(&mut runtime);
        runtime.frame(1000.0);
        assert_eq!(runtime.state.palette.edit.text, "al");
        assert_eq!(runtime.state.palette.selected, 0);
    }

    #[test]
    fn a_fill_command_types_into_the_command_centre() {
        let (_dir, mut runtime) = plugin_runtime();
        type_and_enter(&mut runtime, "fill stub");
        assert!(runtime.state.palette.open);
        assert_eq!(runtime.state.palette.edit.text, "stub ");
    }

    #[test]
    fn a_tray_prefix_runs_what_is_typed_in_the_drawer_without_the_plugin() {
        let (dir, mut runtime) = plugin_runtime();
        let query = r#"just test "a b" $HOME {project.name}"#;
        press(&mut runtime, Key::Text(query.into()), Mods::default());
        let row = runtime.state.palette_rows(false).actions[0].clone();
        let shown = label(&row);
        assert_eq!(shown, format!("Run “{query}”"));
        assert!(row.matched(&shown, query).is_empty());
        press(&mut runtime, Key::Enter, Mods::default());
        assert!(!runtime.state.palette.open);
        let tray = &runtime.state.workspace.project().unwrap().tray;
        assert_eq!(
            tray.last().and_then(|tab| tab.command.as_deref()),
            Some(query),
            "inserted as typed, for the shell to read"
        );
        assert!(
            !dir.path().join("stub/request.json").exists(),
            "the plugin never runs"
        );
    }

    #[test]
    fn a_plugin_runs_built_in_commands_by_id() {
        let (_dir, mut runtime) = plugin_runtime();
        type_and_enter(&mut runtime, "plugin sidebar");
        assert!(runtime.state.palette.busy.is_some());
        wait_for_answer(&mut runtime);
        assert!(runtime.state.sidebar_hidden);
        let mut state = workspace_state();
        run_effects(
            &mut state,
            &[Effect::RunCommand {
                id: "merge_into_main".to_owned(),
            }],
            &mut Tx::default(),
        );
        assert_eq!(
            state.palette.error.as_deref(),
            Some("No command “merge_into_main” here")
        );
    }

    #[test]
    fn a_tray_command_without_a_project_says_why_it_did_not_run() {
        let mut state = State::default();
        run_effects(
            &mut state,
            &[Effect::OpenTray {
                command: "pnpm dev".to_owned(),
                cwd: None,
            }],
            &mut Tx::default(),
        );
        assert_eq!(
            state.palette.error.as_deref(),
            Some("No project to run a command in")
        );
    }

    #[test]
    fn a_plugin_row_action_takes_command_enter_on_the_jump_folder() {
        let (dir, mut runtime) = plugin_runtime();
        press(&mut runtime, Key::Text("site".into()), Mods::default());
        runtime.state.palette.folders.query = Some("site".to_owned());
        runtime.state.palette.folders.found = Some(vec![PathBuf::from("/dev/site")]);
        runtime.invalidate();
        runtime.frame(0.0);
        let hint = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("palette-alternative"))
            .and_then(|element| element.text);
        assert!(
            hint.as_deref()
                .is_some_and(|hint| hint.ends_with(" stub things")),
            "{hint:?}"
        );
        press(&mut runtime, Key::Enter, command());
        wait_for_answer(&mut runtime);
        assert_eq!(runtime.state.palette.page.as_ref().unwrap().rows.len(), 2);
        let request = last_request(&dir);
        assert_eq!(
            request.subject,
            Some(Subject::Folder {
                path: PathBuf::from("/dev/site")
            })
        );
    }

    /// The bundled worktrunk plugin, from the source tree.
    fn worktrunk() -> Vec<Plugin> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins");
        let (plugins, errors) = plugins::discover(&[dir], &[]);
        assert!(errors.is_empty(), "{errors:?}");
        plugins
            .into_iter()
            .filter(|plugin| plugin.name() == "worktrunk")
            .collect()
    }

    /// The worktrunk call `query` offers first, if any.
    fn worktrunk_call(query: &str, workspace: &Workspace) -> Option<PluginCall> {
        match offered(query, workspace, &worktrunk()).into_iter().next() {
            Some(Action::Plugin(call)) => Some(call),
            _ => None,
        }
    }

    #[test]
    fn a_row_repeating_the_query_highlights_nothing() {
        let query = "wt moon-phase";
        let call = worktrunk_call(query, &one_project()).unwrap();
        let label = call.label.clone();
        assert!(Action::Plugin(call).matched(&label, query).is_empty());
        let zoom = Action::Command(Command::ZoomIn);
        assert_eq!(zoom.matched("Zoom in", "zoom"), [0, 1, 2, 3]);
    }

    #[test]
    fn wt_and_a_branch_offers_creating_that_worktree_first() {
        let workspace = one_project();
        let call = worktrunk_call("wt feature-x", &workspace).unwrap();
        assert_eq!(call.label, "Create worktree “feature-x”");
        assert_eq!(
            (call.contribution.as_str(), call.arg.as_deref()),
            ("create", Some("feature-x"))
        );
        assert_eq!(call.busy.as_deref(), Some("Creating worktree…"));
        assert_eq!(call.timeout, Duration::from_secs(120));
        for query in [
            "feature-x",
            "wt",
            "wt ",
            "wt -x",
            "wt two words",
            "wtf x",
            "",
        ] {
            assert_eq!(worktrunk_call(query, &workspace), None, "{query:?}");
        }
        assert_eq!(worktrunk_call("wt feature-x", &Workspace::default()), None);
    }

    #[test]
    fn wts_offers_listing_the_projects_worktrees_first() {
        let workspace = one_project();
        for (query, label, arg) in [
            ("wts", "Open a worktree of benches", ""),
            (" wts ", "Open a worktree of benches", ""),
            (
                "wts fea",
                "Open a worktree of benches matching “fea”",
                "fea",
            ),
            (
                "wts  a b",
                "Open a worktree of benches matching “a b”",
                "a b",
            ),
        ] {
            let call = worktrunk_call(query, &workspace).unwrap();
            assert_eq!(
                (call.label.as_str(), call.arg.as_deref()),
                (label, Some(arg))
            );
            assert_eq!(call.loading.as_deref(), Some("Loading worktrees…"));
            assert_eq!(call.busy, None);
            assert_eq!(call.icon, Some(RowIcon::Branch));
        }
        for query in ["wtsx", "wtsx a"] {
            assert_eq!(worktrunk_call(query, &workspace), None, "{query:?}");
        }
        assert_eq!(worktrunk_call("wts", &Workspace::default()), None);
    }

    #[test]
    fn worktree_commands_are_searchable_only_with_a_project() {
        let plugins = worktrunk();
        let labels = |query, workspace: &Workspace| -> Vec<String> {
            offered(query, workspace, &plugins)
                .iter()
                .map(label)
                .collect()
        };
        for (query, command) in [
            ("open worktree", "Open worktree…"),
            ("create worktree", "Create worktree…"),
        ] {
            let command = command.to_owned();
            assert!(labels(query, &one_project()).contains(&command), "{query}");
            assert!(!labels(query, &Workspace::default()).contains(&command));
            assert!(!labels("", &one_project()).contains(&command));
        }
    }

    #[test]
    fn create_worktree_types_wt_and_a_branch_then_offers_creating_it() {
        let mut runtime = palette_runtime();
        runtime.state.fleet.set_plugins(worktrunk());
        type_and_enter(&mut runtime, "create worktree");
        assert!(runtime.state.palette.open);
        assert_eq!(runtime.state.palette.edit.text, "wt ");
        assert_eq!(runtime.state.palette.edit.range(), (3, 3));
        press(&mut runtime, Key::Text("feature-x".into()), Mods::default());
        let actions = runtime.state.palette_rows(false).actions;
        assert_eq!(label(&actions[0]), "Create worktree “feature-x”");
    }

    #[test]
    fn the_jump_folder_hints_at_its_worktrees() {
        let subject = Subject::Folder {
            path: PathBuf::from("/dev/site"),
        };
        let action = row_action(&worktrunk(), &subject).unwrap();
        assert_eq!(action.hint, "worktrees");
        let Action::Plugin(call) = action.action else {
            panic!("not a plugin call");
        };
        assert_eq!(call.contribution, "list");
        assert_eq!(call.loading.as_deref(), Some("Loading worktrees…"));
        assert_eq!(call.timeout, Duration::from_secs(5));
    }

    /// Config folders under a temporary root, holding `manifest` and `script` as the user's
    /// plugin `stub`.
    fn user_plugin(manifest: &str, script: &str) -> (tempfile::TempDir, Paths) {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        let dir = paths.plugins().join("stub");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
        benches_core::test_support::write_executable(
            &dir.join("run"),
            &format!("#!/bin/sh\n{script}\n"),
        );
        (root, paths)
    }

    /// `benches plugin ARGS`, with what it printed.
    fn plugin_command(paths: &Paths, args: &[&str]) -> (Result<()>, String) {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let mut out = Vec::new();
        let result = cli_command(&args, Some(paths), &mut out);
        (result, String::from_utf8(out).unwrap())
    }

    fn user_request(paths: &Paths) -> Request {
        let request = std::fs::read_to_string(paths.plugins().join("stub/request.json")).unwrap();
        serde_json::from_str(&request).unwrap()
    }

    #[test]
    fn plugin_invoke_prints_the_answer_to_a_request_from_the_project() {
        let (_root, paths) = user_plugin(MANIFEST, SCRIPT);
        let project = tempfile::tempdir().unwrap();
        let project_dir = project.path().to_str().unwrap();
        let (result, out) = plugin_command(
            &paths,
            &[
                "invoke",
                "stub",
                "list",
                "--arg",
                "fe",
                "--project",
                project_dir,
            ],
        );
        result.unwrap();
        assert!(out.starts_with("{\n  \"id\": "), "pretty JSON: {out}");
        let response: Response = serde_json::from_str(&out).unwrap();
        assert!(
            matches!(&response.answer, Answer::Rows(rows) if rows.len() == 2),
            "{response:?}"
        );
        let request = user_request(&paths);
        assert_eq!(request.id, response.id);
        assert_eq!(
            (request.method, request.arg.as_deref()),
            (Method::Invoke, Some("fe"))
        );
        let root = project.path().canonicalize().unwrap();
        let info = ProjectInfo {
            name: root.file_name().unwrap().to_string_lossy().into_owned(),
            root: root.clone(),
        };
        let context = request.context;
        assert_eq!(context.project.as_ref(), Some(&info));
        assert_eq!(context.projects, [info]);
        assert_eq!(context.cwd, Some(root));
        assert_eq!(context.platform, std::env::consts::OS);

        let (result, out) = plugin_command(
            &paths,
            &[
                "invoke",
                "stub",
                "search",
                "--query",
                "foo",
                "--project",
                project_dir,
            ],
        );
        result.unwrap();
        assert!(out.contains("foo first"), "{out}");
        let request = user_request(&paths);
        assert_eq!(
            (request.method, request.query.as_deref()),
            (Method::Query, Some("foo"))
        );
    }

    #[test]
    fn plugin_invoke_prints_an_error_answer_as_any_other() {
        let (_root, paths) = user_plugin(MANIFEST, SCRIPT);
        let (result, out) = plugin_command(&paths, &["invoke", "stub", "fail"]);
        result.unwrap();
        assert!(out.contains("\"error\": \"✗ no such thing\""), "{out}");
    }

    #[test]
    fn plugin_invoke_sends_a_folder_subject() {
        let (_root, paths) = user_plugin(MANIFEST, SCRIPT);
        let folder = tempfile::tempdir().unwrap();
        let folder_path = folder.path().to_str().unwrap();
        let (result, _) = plugin_command(
            &paths,
            &["invoke", "stub", "list", "--subject", folder_path],
        );
        result.unwrap();
        assert_eq!(
            user_request(&paths).subject,
            Some(Subject::Folder {
                path: folder.path().canonicalize().unwrap()
            })
        );
        let missing = folder.path().join("missing");
        let (result, _) = plugin_command(
            &paths,
            &[
                "invoke",
                "stub",
                "list",
                "--subject",
                missing.to_str().unwrap(),
            ],
        );
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("missing"), "{error}");
    }

    #[test]
    fn plugin_invoke_waits_as_long_as_the_contribution_allows() {
        let manifest = "name = \"stub\"\nexec = \"run\"\ntimeout = \"1m\"\n[[prefix]]\nid = \"slow\"\nprefix = \"slow\"\nlabel = \"Wait\"\ntimeout = \"300ms\"\n";
        let (_root, paths) = user_plugin(manifest, "sleep 30");
        let started = std::time::Instant::now();
        let (result, out) = plugin_command(&paths, &["invoke", "stub", "slow"]);
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("took longer than 300ms"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(15));
        assert!(out.is_empty(), "{out}");
    }

    #[test]
    fn plugin_invoke_says_why_it_found_no_plugin_to_run() {
        let (root, paths) = user_plugin(MANIFEST, SCRIPT);
        let error = |args: &[&str]| format!("{:#}", plugin_command(&paths, args).0.unwrap_err());
        let missing = error(&["invoke", "nope", "list"]);
        assert!(missing.contains("no plugin named “nope”"), "{missing}");
        for args in [
            &["invoke", "stub"][..],
            &["invoke", "stub", "list", "--arg"],
            &["invoke", "stub", "list", "--bogus", "x"],
            &["run"],
        ] {
            assert!(error(args).starts_with("usage: "), "{args:?}");
        }
        std::fs::write(
            root.path().join("benches/config.toml"),
            "[plugins]\ndisabled = [\"stub\"]\n",
        )
        .unwrap();
        let disabled = error(&["invoke", "stub", "list"]);
        assert!(disabled.contains("disabled"), "{disabled}");
    }

    #[test]
    fn plugin_invoke_says_a_tray_prefix_runs_without_the_plugin() {
        let (_root, paths) = user_plugin(MANIFEST, SCRIPT);
        let (result, out) = plugin_command(&paths, &["invoke", "stub", "run", "--arg", "test"]);
        let error = format!("{:#}", result.unwrap_err());
        assert!(
            error.contains("`run`") && error.contains("just test") && error.contains("drawer"),
            "{error}"
        );
        assert!(out.is_empty(), "{out}");
        assert!(
            !paths.plugins().join("stub/request.json").exists(),
            "the plugin never runs"
        );
    }

    #[test]
    fn plugin_invoke_refuses_a_plugin_whose_requirements_are_missing() {
        let manifest =
            "name = \"stub\"\nexec = \"run\"\nrequires = [\"benches-no-such-command\"]\n";
        let (_root, paths) = user_plugin(manifest, SCRIPT);
        let error = plugin_command(&paths, &["invoke", "stub", "list"])
            .0
            .unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains("benches-no-such-command"), "{error}");
    }

    #[test]
    fn plugins_load_at_launch_and_reload_config_rescans_them() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        let user = paths.plugins();
        std::fs::create_dir_all(user.join("stub")).unwrap();
        std::fs::write(user.join("stub/plugin.toml"), MANIFEST).unwrap();
        std::fs::create_dir_all(user.join("broken")).unwrap();
        std::fs::write(user.join("broken/plugin.toml"), "name = ").unwrap();
        let mut state = workspace_state();
        state.paths = Some(paths.clone());
        let launch = crate::windows::load_config(Some(&paths));
        crate::windows::start_config(&mut state, launch);
        let mut runtime = runtime_with(state);
        frame_until(&mut runtime, "plugins to load", |runtime| {
            runtime.state.fleet.plugins().len() == 1
        });
        let error = runtime.state.fleet.plugin_error().unwrap();
        assert!(error.contains("broken/plugin.toml"), "{error}");
        assert!(runtime.find("plugin-error").is_some());
        std::fs::write(
            root.path().join("benches/config.toml"),
            "[plugins]\ndisabled = [\"stub\"]\n",
        )
        .unwrap();
        runtime.update(crate::windows::reload_config);
        frame_until(&mut runtime, "the disabled plugin to go", |runtime| {
            runtime.state.fleet.plugins().is_empty()
        });
    }
}
