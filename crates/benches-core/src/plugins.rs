//! Command palette plugins: finding them, checking their manifests and what they require, and
//! running them once per request or keeping them running. See `docs/contributing/plugin-design.md`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use benches_platform::command::{kill_group, read_from_start, wait_for_exit};
use benches_plugin::{
    CancelRequest, Manifest, Method, Mode, PanelPatch, PanelView, PrefixContribution, Request,
    Response, strip_escapes,
};
use regex_lite::Regex;
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value};

use crate::LogErr;
use crate::config::parse_duration;
use crate::process::{Cancel, login_args, run, run_with_input};

const MANIFEST: &str = "plugin.toml";
/// Written to stderr just before the plugin starts, so what the login shell printed as it
/// started, such as `no job control in this shell`, isn't taken for the plugin's error.
const STDERR_MARK: char = '\x1e';
/// The keys of `[plugins]` itself, now or to come, which can't be a plugin's table too.
const RESERVED_NAMES: [&str; 2] = ["disabled", "registries"];
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the login shell may take to say whether a required command exists.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// A plugin whose manifest checked out.
#[derive(Debug)]
pub struct Plugin {
    pub manifest: Manifest,
    pub dir: PathBuf,
    /// `manifest.prefixes`' `arg` patterns, in order.
    args: Vec<Regex>,
    /// The value of each of `manifest.settings`, which every request carries.
    settings: Map<String, Value>,
    /// A persistent plugin's process, once a request has started it.
    process: Persistent,
    panels: Panels,
}

/// Where what a persistent plugin pushes goes, by the id of its panel's `open` request.
#[derive(Clone, Default)]
struct Panels(Arc<Mutex<HashMap<u64, Sink>>>);

impl fmt::Debug for Panels {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let open: Vec<u64> = lock(&self.0).keys().copied().collect();
        formatter.debug_tuple("Panels").field(&open).finish()
    }
}

/// An open panel's queue, and what to call when something joins it.
struct Sink {
    queue: Arc<Mutex<Queue>>,
    notify: Box<dyn Fn() + Send>,
}

impl Sink {
    fn deliver(&self, push: impl FnOnce(&mut Queue)) {
        push(&mut lock(&self.queue));
        (self.notify)();
    }
}

/// What a panel's plugin pushed that the panel hasn't taken. A whole view replaces everything
/// before it, which then needn't be read.
#[derive(Default)]
struct Queue {
    view: Option<Box<RawValue>>,
    /// The patches pushed after `view`, or after what the panel last took.
    patches: Vec<Result<Vec<PanelPatch>>>,
    /// Why the plugin's process ended, which ended the panel too.
    ended: Option<String>,
}

impl fmt::Debug for Queue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Queue")
            .field("view", &self.view.is_some())
            .field("patches", &self.patches.len())
            .field("ended", &self.ended)
            .finish()
    }
}

impl Queue {
    fn view(&mut self, view: &RawValue) {
        self.view = Some(view.to_owned());
        self.patches.clear();
    }
}

/// What an open panel's plugin pushed, for the panel to take once a frame.
#[derive(Debug)]
pub struct PanelFeed {
    queue: Arc<Mutex<Queue>>,
    /// The whole view last taken, while no patch has changed what it shows, so that the same
    /// view pushed again is skipped.
    shown: Option<Box<RawValue>>,
}

/// What `PanelFeed::update` found.
#[derive(Debug, Default, PartialEq)]
pub struct PanelChange {
    pub changed: bool,
    /// Why the first update that couldn't be shown wasn't. Later patches still apply.
    pub error: Option<String>,
    /// Why the plugin's process ended, which ended the panel too.
    pub ended: Option<String>,
}

impl PanelFeed {
    fn new() -> Self {
        Self {
            queue: Arc::default(),
            shown: None,
        }
    }

    /// Brings `view` up to date with what the plugin pushed since the last call: the last whole
    /// view, then each patch after it, in order. Patches after a view that can't be read are
    /// dropped, as they change that view.
    pub fn update(&mut self, view: &mut Option<PanelView>) -> PanelChange {
        let Queue {
            view: pushed,
            patches,
            ended,
        } = std::mem::take(&mut *lock(&self.queue));
        let mut change = PanelChange {
            ended,
            ..PanelChange::default()
        };
        if let Some(pushed) = pushed
            && self.shown.as_ref().map(|shown| shown.get()) != Some(pushed.get())
        {
            let read = serde_json::from_str::<PanelView>(pushed.get())
                .map_err(|error| error.to_string())
                .and_then(|new| new.check().map(|()| new));
            match read {
                Ok(new) => {
                    *view = Some(new);
                    change.changed = true;
                    self.shown = Some(pushed);
                }
                Err(error) => {
                    // Even the view that still shows then puts the panel right.
                    self.shown = None;
                    change.error = Some(format!(
                        "the plugin pushed a view Benches can't show: {error}"
                    ));
                    return change;
                }
            }
        }
        for patch in patches {
            let Some(shown) = view else {
                (change.error)
                    .get_or_insert("the plugin pushed a patch before any view".to_owned());
                continue;
            };
            self.shown = None;
            change.changed = true;
            let applied =
                (patch.map_err(|error| format!("{error:#}"))).and_then(|patch| shown.apply(patch));
            if let Err(error) = applied {
                (change.error).get_or_insert(format!("a patch didn't apply: {error}"));
            }
        }
        change
    }
}

/// The callers waiting on a persistent plugin's answers, by request id. `None` tells a caller
/// it was cancelled.
type Pending = Arc<Mutex<HashMap<u64, mpsc::Sender<Option<Result<Response>>>>>>;

/// A persistent plugin's running process. Its group is killed only under the slot's lock, which
/// the thread waiting for it to exit takes before reaping it, so the group's id can't have been
/// reused.
struct Running {
    group: libc::pid_t,
    stdin: ChildStdin,
    pending: Pending,
}

/// The slot a persistent plugin's process sits in while it runs. Dropping it ends the process.
#[derive(Default)]
struct Persistent(Arc<Mutex<Option<Running>>>);

impl fmt::Debug for Persistent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let running = lock(&self.0).as_ref().map(|running| running.group);
        formatter.debug_tuple("Persistent").field(&running).finish()
    }
}

impl Drop for Persistent {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Persistent {
    fn shutdown(&self) {
        let mut slot = lock(&self.0);
        if let Some(running) = slot.take() {
            // Closing stdin first lets a plugin that is between requests exit on its own.
            drop(running.stdin);
            kill_group(running.group).log_err("end a persistent plugin");
        }
    }

    /// Stops waiting for the answer to request `id`, and tells the plugin.
    fn give_up(&self, id: u64) {
        let mut slot = lock(&self.0);
        let Some(running) = &mut *slot else { return };
        lock(&running.pending).remove(&id);
        running.send(
            &CancelRequest::new(id),
            "cancel a persistent plugin's request",
        );
    }
}

impl Running {
    /// Writes `message` to the plugin without waiting for an answer, logging a failure to `what`.
    fn send(&mut self, message: &impl serde::Serialize, what: &str) {
        if let Some(line) = request_line(message).log_err(what) {
            self.stdin.write_all(&line).log_err(what);
        }
    }
}

impl Plugin {
    /// Sends `request` to the plugin's persistent process, starting it first if it isn't
    /// running, and waits for the answer.
    fn call_persistent(
        &self,
        shell: &Path,
        request: &Request,
        timeout: Duration,
        cancel: &Cancel,
    ) -> Result<Response> {
        let (sender, answer) = mpsc::channel();
        {
            let mut slot = lock(&self.process.0);
            let running = match &mut *slot {
                Some(running) => running,
                running @ None => running.insert(self.start(shell)?),
            };
            lock(&running.pending).insert(request.id, sender.clone());
            // Should the process have exited, the thread waiting for it fails the request.
            (running.stdin.write_all(&request_line(request)?))
                .log_err("send a persistent plugin its request");
        }
        let answer = cancel
            .waiting(
                move || {
                    sender.send(None).ok();
                },
                || answer.recv_timeout(timeout),
            )
            .unwrap_or(Ok(None));
        match answer {
            Ok(Some(answer)) => answer,
            Ok(None) => {
                self.process.give_up(request.id);
                bail!("“{}” was cancelled", self.name())
            }
            Err(_) => {
                self.process.give_up(request.id);
                bail!("“{}” took longer than {timeout:?}", self.name())
            }
        }
    }

    /// Starts the plugin through the login shell in its folder, with threads routing its answers
    /// to their callers and failing those left waiting once it exits.
    fn start(&self, shell: &Path) -> Result<Running> {
        let name = self.name().to_owned();
        let mut stderr = tempfile::tempfile().context("create output file")?;
        let mut child = Command::new(shell)
            .args(self.start_args(shell))
            .current_dir(&self.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr.try_clone().context("share output file")?)
            .process_group(0)
            .spawn()
            .with_context(|| format!("start {name}"))?;
        let group = libc::pid_t::try_from(child.id())?;
        let stdin = child.stdin.take().context("no stdin")?;
        let stdout = child.stdout.take().context("no stdout")?;
        let pending = Pending::default();
        std::thread::spawn({
            let (pending, panels, name) = (pending.clone(), self.panels.clone(), name.clone());
            move || route_output(stdout, &pending, &panels, &name)
        });
        std::thread::spawn({
            let (slot, pending, panels) =
                (self.process.0.clone(), pending.clone(), self.panels.clone());
            move || {
                // Not the end of its stdout, which a process another thread forks can hold open:
                // macOS can't make a pipe close-on-exec as it opens it.
                wait_for_exit(group).log_err("wait for a persistent plugin");
                let (status, ended) = {
                    let mut slot = lock(&slot);
                    if slot.as_ref().is_some_and(|running| running.group == group) {
                        *slot = None;
                    }
                    // Taken under the slot's lock, before another request can start the plugin
                    // again and open panels in the new process.
                    let ended: Vec<Sink> = lock(&panels.0).drain().map(|(_, sink)| sink).collect();
                    kill_group(group).log_err("end a persistent plugin's processes");
                    (child.wait(), ended)
                };
                let error = match (status, read_from_start(&mut stderr)) {
                    (Ok(status), Ok(stderr)) => no_answer(&name, &stderr, status),
                    (Err(error), _) | (_, Err(error)) => anyhow!(error),
                };
                for (_, caller) in lock(&pending).drain() {
                    caller.send(Some(Err(anyhow!("{error:#}")))).ok();
                }
                for sink in ended {
                    sink.deliver(|queue| queue.ended = Some(format!("{error:#}")));
                }
            }
        });
        Ok(Running {
            group,
            stdin,
            pending,
        })
    }
}

/// Hands each answer the plugin prints to the caller waiting on its id, and what it pushes to
/// its panel.
fn route_output(stdout: ChildStdout, pending: &Pending, panels: &Panels, name: &str) {
    let mut stdout = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        line.clear();
        match stdout.read_until(b'\n', &mut line) {
            Ok(0) => return,
            Ok(_) => {}
            Err(error) => {
                eprintln!("benches: read {name}'s answers: {error}");
                return;
            }
        }
        let text = strip_escapes(&String::from_utf8_lossy(&line));
        match output_line(name, &text) {
            Some(Output::Answer(id, answer)) => {
                if let Some(caller) = lock(pending).remove(&id) {
                    caller.send(Some(answer)).ok();
                }
            }
            Some(Output::View(panel, view)) => {
                if let Some(sink) = lock(&panels.0).get(&panel) {
                    sink.deliver(|queue| queue.view(view));
                }
            }
            Some(Output::Patch(panel, patch)) => {
                if let Some(sink) = lock(&panels.0).get(&panel) {
                    sink.deliver(|queue| queue.patches.push(patch));
                }
            }
            None => {}
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Plugin {
    /// The plugin in `dir`, unless `disabled` names it, which skips its checks too.
    fn load(dir: &Path, disabled: &[String]) -> Result<Option<Self>> {
        let path = dir.join(MANIFEST);
        let text =
            std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        let manifest: Manifest =
            toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        if disabled.contains(&manifest.name) {
            return Ok(None);
        }
        let args = check(&manifest).with_context(|| format!("check {}", path.display()))?;
        let settings = (manifest.settings.iter())
            .map(|setting| (setting.key.clone(), setting.default.clone()))
            .collect();
        Ok(Some(Self {
            manifest,
            settings,
            dir: dir.to_owned(),
            args,
            process: Persistent::default(),
            panels: Panels::default(),
        }))
    }

    pub fn name(&self) -> &str {
        &self.manifest.name
    }

    /// Takes the values that the plugin's table of `config.toml` gives its settings, answering why
    /// any were left out.
    pub fn configure(&mut self, given: &BTreeMap<String, Value>) -> Vec<String> {
        let mut problems = Vec::new();
        for (key, value) in given {
            let setting = (self.manifest.settings.iter()).find(|setting| setting.key == *key);
            let checked = match setting {
                Some(setting) => setting.check(value),
                None => Err("The plugin has no such setting".to_owned()),
            };
            match checked {
                Ok(()) => {
                    self.settings.insert(key.clone(), value.clone());
                }
                Err(problem) => {
                    problems.push(format!("[plugins.{}] {key}: {problem}", self.name()));
                }
            }
        }
        problems
    }

    /// `request` as the plugin gets it, with its settings.
    fn with_settings(&self, request: &Request) -> Request {
        let mut request = request.clone();
        request.context.settings = self.settings.clone();
        request
    }

    /// Ends a persistent plugin's process, failing the requests it hasn't answered. The next
    /// request starts it again.
    pub fn shutdown(&self) {
        self.process.shutdown();
    }

    /// Opens a panel with `request`, an `open`, and returns what the plugin pushes for it until
    /// `close_panel` or the plugin's process ends, calling `notify` as each push arrives, with
    /// the plugin's answer to the `open`. The panel stays open whatever the answer says.
    pub fn open_panel(
        &self,
        shell: &Path,
        request: &Request,
        timeout: Duration,
        notify: impl Fn() + Send + 'static,
    ) -> Result<(PanelFeed, Response)> {
        ensure!(
            self.manifest.mode == Mode::Persistent,
            "{} isn't persistent, so it can't keep a panel",
            self.name()
        );
        let feed = PanelFeed::new();
        let sink = Sink {
            queue: feed.queue.clone(),
            notify: Box::new(notify),
        };
        lock(&self.panels.0).insert(request.id, sink);
        let answer = self.call_persistent(
            shell,
            &self.with_settings(request),
            timeout,
            &Cancel::default(),
        );
        match answer {
            Ok(answer) => Ok((feed, answer)),
            Err(error) => {
                lock(&self.panels.0).remove(&request.id);
                Err(error)
            }
        }
    }

    /// Stops taking what the plugin pushes for the panel `open_panel` opened with request
    /// `panel` for `contribution`, and tells the plugin, without waiting for its answer.
    pub fn close_panel(&self, panel: u64, contribution: &str) {
        if lock(&self.panels.0).remove(&panel).is_none() {
            return;
        }
        let close = Request {
            method: Method::Close,
            panel: Some(panel),
            ..Request::new(next_request_id(), contribution)
        };
        if let Some(running) = &mut *lock(&self.process.0) {
            running.send(&close, "close a persistent plugin's panel");
        }
    }

    /// The prefix contributions `query` starts with whose rest matches `arg`, each with that rest
    /// trimmed.
    pub fn prefixes<'a>(
        &'a self,
        query: &'a str,
    ) -> impl Iterator<Item = (&'a PrefixContribution, &'a str)> {
        self.manifest
            .prefixes
            .iter()
            .zip(&self.args)
            .filter_map(move |(prefix, arg)| {
                let rest = query.strip_prefix(&prefix.prefix)?;
                arg.is_match(rest).then_some((prefix, rest.trim()))
            })
    }

    /// A contribution's own timeout, else the plugin's, else five seconds. `check` has parsed
    /// both already.
    pub fn timeout(&self, own: Option<&str>) -> Duration {
        own.or(self.manifest.timeout.as_deref())
            .and_then(|timeout| parse_duration(timeout).ok())
            .unwrap_or(DEFAULT_TIMEOUT)
    }

    /// The executable in the plugin's folder, else in `app_dir`, the folder of the Benches
    /// executable, where a bundled plugin's lives, else the name for the login shell to find.
    fn exec(&self, app_dir: Option<&Path>) -> String {
        let exec = &self.manifest.exec;
        [Some(self.dir.as_path()), app_dir]
            .into_iter()
            .flatten()
            .map(|dir| dir.join(exec))
            .find(|path| path.is_file())
            .map_or_else(|| exec.clone(), |path| path.display().to_string())
    }

    /// The login shell's arguments to start the plugin.
    fn start_args(&self, shell: &Path) -> Vec<String> {
        let app = std::env::current_exe().log_err("find the app's executable");
        let exec = self.exec(app.as_deref().and_then(Path::parent));
        // The path goes in as an argument, so nothing in it is interpreted by the shell.
        let command = r"printf '\036' >&2; exec";
        login_args(shell, command, "", [exec.as_str()].into_iter())
    }
}

/// What the manifest's types can't say, returning the compiled `arg` patterns.
fn check(manifest: &Manifest) -> Result<Vec<Regex>> {
    ensure!(!manifest.name.is_empty(), "`name` is empty");
    ensure!(!manifest.exec.is_empty(), "`exec` is empty");
    ensure!(
        !RESERVED_NAMES.contains(&manifest.name.as_str()),
        "`{}` is a key of `[plugins]`, so no plugin can have the name",
        manifest.name
    );
    let commands = manifest.commands.iter().map(|command| &command.id);
    let prefixes = manifest.prefixes.iter().map(|prefix| &prefix.id);
    let row_actions = manifest.row_actions.iter().map(|action| &action.id);
    let providers = manifest.providers.iter().map(|provider| &provider.id);
    let panels = manifest.panels.iter().map(|panel| &panel.id);
    let settings = manifest.settings.iter().map(|setting| &setting.key);
    for (kind, ids) in [
        ("command", commands.collect::<Vec<_>>()),
        ("prefix", prefixes.collect()),
        ("row_action", row_actions.collect()),
        ("provider", providers.collect()),
        ("panel", panels.collect()),
        ("setting", settings.collect()),
    ] {
        let mut seen = HashSet::new();
        if let Some(id) = ids.into_iter().find(|id| !seen.insert(*id)) {
            bail!("two {kind}s have the id `{id}`");
        }
    }
    for command in &manifest.commands {
        ensure!(
            command.invoke.is_some() != command.fill.is_some(),
            "command `{}` needs exactly one of `invoke` and `fill`",
            command.id
        );
    }
    for setting in &manifest.settings {
        let key = &setting.key;
        ensure!(
            key != "enabled",
            "setting `{key}` is Benches' own, which turns the plugin off"
        );
        (setting.check(&setting.default))
            .map_err(|problem| anyhow!("setting `{key}`'s `default`: {problem}"))?;
    }
    ensure!(
        manifest.panels.is_empty() || manifest.mode == Mode::Persistent,
        "only a persistent plugin can keep a panel up to date"
    );
    let files = (manifest.commands.iter().map(|command| &command.files))
        .chain(manifest.prefixes.iter().map(|prefix| &prefix.files))
        .chain(manifest.panels.iter().map(|panel| &panel.files));
    for file in files.flatten() {
        let mut components = Path::new(file).components();
        ensure!(
            matches!(
                (components.next(), components.next()),
                (Some(Component::Normal(_)), None)
            ),
            "`files` entry {file:?} isn't a name in the project's root"
        );
    }
    for prefix in &manifest.prefixes {
        let invokes = prefix.dynamic
            || prefix.busy.is_some()
            || prefix.loading.is_some()
            || prefix.timeout.is_some();
        ensure!(
            prefix.tray.is_none() || !invokes,
            "prefix `{}` with `tray` runs no plugin, so it can't set `dynamic`, `busy`, `loading` or `timeout`",
            prefix.id
        );
    }
    let timeouts = [&manifest.timeout]
        .into_iter()
        .chain(manifest.commands.iter().map(|command| &command.timeout))
        .chain(manifest.prefixes.iter().map(|prefix| &prefix.timeout))
        .chain(manifest.row_actions.iter().map(|action| &action.timeout))
        .chain(manifest.providers.iter().map(|provider| &provider.timeout));
    for timeout in timeouts.flatten() {
        parse_duration(timeout).with_context(|| format!("`timeout = {timeout:?}`"))?;
    }
    manifest
        .prefixes
        .iter()
        .map(|prefix| {
            let arg = prefix.arg.as_deref().unwrap_or("^$");
            Regex::new(arg).with_context(|| format!("prefix `{}`'s `arg`", prefix.id))
        })
        .collect()
}

/// The plugins in each of `dirs`' subfolders, where one in a later folder replaces an earlier
/// one with the same name, leaving out those `disabled` names. A plugin that fails its checks
/// is left out and reported.
pub fn discover(dirs: &[PathBuf], disabled: &[String]) -> (Vec<Plugin>, Vec<anyhow::Error>) {
    let mut plugins: Vec<Plugin> = Vec::new();
    let mut errors = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut folders: Vec<PathBuf> = entries
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|path| path.join(MANIFEST).is_file())
            .collect();
        folders.sort();
        for folder in folders {
            match Plugin::load(&folder, disabled) {
                Ok(None) => {}
                Ok(Some(plugin)) => match plugins
                    .iter_mut()
                    .find(|known| known.name() == plugin.name())
                {
                    Some(known) => *known = plugin,
                    None => plugins.push(plugin),
                },
                Err(error) => errors.push(error),
            }
        }
    }
    (plugins, errors)
}

/// The plugins whose required commands the login shell finds, asking once per command.
pub fn available(shell: &Path, plugins: Vec<Plugin>) -> Vec<Plugin> {
    let required: HashSet<String> = plugins
        .iter()
        .flat_map(|plugin| plugin.manifest.requires.iter().cloned())
        .collect();
    // Each check starts a login shell, so they run side by side.
    let missing: HashSet<&String> = std::thread::scope(|scope| {
        let checks: Vec<_> = required
            .iter()
            .map(|command| (command, scope.spawn(move || finds(shell, command))))
            .collect();
        checks
            .into_iter()
            .filter_map(|(command, check)| (!matches!(check.join(), Ok(true))).then_some(command))
            .collect()
    });
    plugins
        .into_iter()
        .filter(|plugin| {
            let requires = &plugin.manifest.requires;
            requires.iter().all(|command| !missing.contains(command))
        })
        .collect()
}

fn finds(shell: &Path, command: &str) -> bool {
    let args = login_args(shell, "command -v", "", [command].into_iter());
    run(
        shell,
        &args,
        Path::new("/"),
        PROBE_TIMEOUT,
        &format!("command -v {command}"),
        &Cancel::default(),
    )
    .log_err("plugin requirement")
    .is_some_and(|output| output.status.success())
}

/// A request id unique to this app run, so an answer can't be taken for another's.
pub fn next_request_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Sends `request` to the plugin, as its manifest's `mode` says, and returns its answer to it.
pub fn invoke(
    shell: &Path,
    plugin: &Plugin,
    request: &Request,
    timeout: Duration,
    cancel: &Cancel,
) -> Result<Response> {
    let request = plugin.with_settings(request);
    match plugin.manifest.mode {
        Mode::Oneshot => invoke_once(shell, plugin, &request, timeout, cancel),
        Mode::Persistent => plugin.call_persistent(shell, &request, timeout, cancel),
    }
}

/// Runs the plugin once through the login shell in its folder, with `request` on its stdin, and
/// returns its answer to it. Lines before the answer, such as a shell's banner, are skipped.
fn invoke_once(
    shell: &Path,
    plugin: &Plugin,
    request: &Request,
    timeout: Duration,
    cancel: &Cancel,
) -> Result<Response> {
    let input = request_line(request)?;
    let output = run_with_input(
        shell,
        &plugin.start_args(shell),
        &plugin.dir,
        &input,
        timeout,
        plugin.name(),
        cancel,
    )?;
    let stdout = strip_escapes(&String::from_utf8_lossy(&output.stdout));
    let answers: Vec<_> = stdout
        .lines()
        .filter_map(|line| match output_line(plugin.name(), line)? {
            Output::Answer(id, answer) => Some((id, answer)),
            Output::View(..) | Output::Patch(..) => None,
        })
        .collect();
    let other = answers.first().map(|(id, _)| *id);
    if let Some((_, answer)) = answers.into_iter().find(|(id, _)| *id == request.id) {
        return answer;
    }
    match other {
        Some(other) => bail!(
            "{} answered request {other}, not {}",
            plugin.name(),
            request.id
        ),
        None => Err(no_answer(plugin.name(), &output.stderr, output.status)),
    }
}

fn request_line(request: &impl serde::Serialize) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(request).context("encode request")?;
    line.push(b'\n');
    Ok(line)
}

/// What a line of a plugin's output says.
enum Output<'a> {
    /// The answer to the request with this id.
    Answer(u64, Result<Response>),
    /// A whole view pushed for the panel with this id, unread, as a later one may replace it.
    View(u64, &'a RawValue),
    Patch(u64, Result<Vec<PanelPatch>>),
}

/// The fields that say what a line is, leaving the rest unread.
#[derive(Deserialize)]
struct Envelope<'a> {
    id: Option<u64>,
    panel: Option<u64>,
    #[serde(borrow)]
    view: Option<&'a RawValue>,
    #[serde(borrow)]
    patch: Option<&'a RawValue>,
}

/// What a line of plugin `name`'s output, with its escapes stripped, says, unless it says
/// nothing. A login shell's rc may print a greeting ahead of it, even on its line.
fn output_line<'a>(name: &str, line: &'a str) -> Option<Output<'a>> {
    let json = &line[line.find('{')?..];
    let envelope = serde_json::from_str::<Envelope>(json).ok()?;
    match envelope {
        Envelope { id: Some(id), .. } => {
            let response = serde_json::from_str::<Response>(json)
                .with_context(|| format!("{name} answered in a form Benches can't read"));
            Some(Output::Answer(id, response))
        }
        Envelope {
            panel: Some(panel),
            view: Some(view),
            ..
        } => Some(Output::View(panel, view)),
        Envelope {
            panel: Some(panel),
            patch: Some(patch),
            ..
        } => {
            let patch = serde_json::from_str(patch.get())
                .with_context(|| format!("{name} pushed a patch Benches can't read"));
            Some(Output::Patch(panel, patch))
        }
        Envelope { .. } => None,
    }
}

/// Why the plugin ended without answering: its last line on stderr, else how it exited.
fn no_answer(name: &str, stderr: &[u8], status: ExitStatus) -> anyhow::Error {
    let stderr = strip_escapes(&String::from_utf8_lossy(stderr));
    let stderr = stderr.rsplit(STDERR_MARK).next().unwrap_or_default();
    match stderr.lines().map(str::trim).rfind(|line| !line.is_empty()) {
        Some(reason) => anyhow!("{name}: {reason}"),
        None if !status.success() => anyhow!("{name} failed: {status}"),
        None => anyhow!("{name} gave no answer"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{stub_plugin, wait_for_pid_exit, wait_until};
    use benches_plugin::{Answer, Effect};

    const SHELL: &str = "/bin/sh";

    fn manifest(name: &str, rest: &str) -> String {
        format!("name = \"{name}\"\nexec = \"run\"\n{rest}")
    }

    fn names(plugins: &[Plugin]) -> Vec<&str> {
        plugins.iter().map(Plugin::name).collect()
    }

    /// `plugins` as folders of one plugins folder.
    fn plugins_dir(plugins: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (folder, manifest) in plugins {
            let folder = dir.path().join(folder);
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(folder.join(MANIFEST), manifest).unwrap();
        }
        dir
    }

    #[test]
    fn a_user_plugin_replaces_a_bundled_one_and_disabled_ones_are_left_out() {
        let bundled = plugins_dir(&[
            ("a", &manifest("worktrunk", "description = \"bundled\"")),
            ("b", &manifest("other", "")),
        ]);
        let user = plugins_dir(&[("mine", &manifest("worktrunk", "description = \"user\""))]);
        let dirs = [bundled.path().to_owned(), user.path().to_owned()];
        let (plugins, errors) = discover(&dirs, &[]);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(names(&plugins), ["worktrunk", "other"]);
        assert_eq!(plugins[0].manifest.description.as_deref(), Some("user"));
        let (plugins, _) = discover(&dirs, &["worktrunk".to_owned()]);
        assert_eq!(names(&plugins), ["other"]);
        let (plugins, errors) = discover(&[PathBuf::from("/no/such/folder")], &[]);
        assert!(plugins.is_empty() && errors.is_empty());
    }

    #[test]
    fn a_broken_manifest_is_reported_and_the_rest_still_load() {
        let dir = plugins_dir(&[
            ("bad-toml", "name = "),
            ("unknown-key", &manifest("u", "sandbox = true")),
            (
                "both",
                &manifest(
                    "b",
                    "[[command]]\nid = \"x\"\nlabel = \"X\"\ninvoke = \"x\"\nfill = \"x\"",
                ),
            ),
            (
                "neither",
                &manifest("n", "[[command]]\nid = \"x\"\nlabel = \"X\""),
            ),
            (
                "regex",
                &manifest(
                    "r",
                    "[[prefix]]\nid = \"x\"\nprefix = \"x\"\narg = \"(\"\nlabel = \"X\"",
                ),
            ),
            (
                "twice",
                &manifest(
                    "t",
                    "[[prefix]]\nid = \"x\"\nprefix = \"x\"\nlabel = \"X\"\n[[prefix]]\nid = \"x\"\nprefix = \"y\"\nlabel = \"Y\"",
                ),
            ),
            ("timeout", &manifest("s", "timeout = \"soon\"")),
            (
                "files",
                &manifest(
                    "f",
                    "[[command]]\nid = \"x\"\nlabel = \"X\"\nfill = \"x\"\nfiles = [\"build/justfile\"]",
                ),
            ),
            (
                "tray-busy",
                &manifest(
                    "tb",
                    "[[prefix]]\nid = \"x\"\nprefix = \"x\"\nlabel = \"X\"\ntray = \"x\"\nbusy = \"…\"",
                ),
            ),
            (
                "tray-dynamic",
                &manifest(
                    "td",
                    "[[prefix]]\nid = \"x\"\nprefix = \"x\"\nlabel = \"X\"\ntray = \"x\"\ndynamic = true",
                ),
            ),
            (
                "tray",
                &manifest(
                    "tray",
                    "[[prefix]]\nid = \"x\"\nprefix = \"x\"\nlabel = \"X\"\ntray = \"x\"",
                ),
            ),
            ("good", &manifest("good", "")),
        ]);
        let (plugins, errors) = discover(&[dir.path().to_owned()], &[]);
        assert_eq!(names(&plugins), ["good", "tray"]);
        assert_eq!(errors.len(), 10, "{errors:?}");
        let both = format!("{:#}", errors[1]);
        assert!(
            both.contains("both/plugin.toml") && both.contains("exactly one"),
            "{both}"
        );
        let files = format!("{:#}", errors[2]);
        assert!(files.contains("build/justfile"), "{files}");
        let tray = format!("{:#}", errors[6]);
        assert!(
            tray.contains("tray-busy/plugin.toml") && tray.contains("runs no plugin"),
            "{tray}"
        );
        let (_, errors) = discover(&[dir.path().to_owned()], &["r".to_owned()]);
        assert_eq!(
            errors.len(),
            9,
            "a disabled plugin goes unchecked: {errors:?}"
        );
    }

    #[test]
    fn prefixes_offer_their_trimmed_argument_when_it_matches() {
        let dir = plugins_dir(&[(
            "wt",
            &manifest(
                "worktrunk",
                r#"
[[prefix]]
id = "create"
prefix = "wt "
arg = '^[^-\s]\S*$'
label = "Create worktree “{arg}”"

[[prefix]]
id = "list"
prefix = "wts"
arg = '^(| .*)$'
label = "Open a worktree"
"#,
            ),
        )]);
        let (plugins, _) = discover(&[dir.path().to_owned()], &[]);
        let offered = |query| -> Vec<(String, String)> {
            plugins[0]
                .prefixes(query)
                .map(|(prefix, arg)| (prefix.id.clone(), arg.to_owned()))
                .collect()
        };
        let one = |id: &str, arg: &str| vec![(id.to_owned(), arg.to_owned())];
        assert_eq!(offered("wt feature-x"), one("create", "feature-x"));
        assert_eq!(offered("wts"), one("list", ""));
        assert_eq!(offered("wts fea"), one("list", "fea"));
        for query in ["wt", "wt -x", "wt two words", "wtsx", "wtf x"] {
            assert_eq!(offered(query), [], "{query}");
        }
    }

    #[test]
    fn a_plugin_needing_a_missing_command_is_hidden() {
        let dir = plugins_dir(&[
            ("has", &manifest("has", "requires = [\"sh\"]")),
            (
                "lacks",
                &manifest("lacks", "requires = [\"sh\", \"benches-no-such-command\"]"),
            ),
        ]);
        let (plugins, _) = discover(&[dir.path().to_owned()], &[]);
        assert_eq!(names(&available(Path::new(SHELL), plugins)), ["has"]);
    }

    fn request(contribution: &str) -> Request {
        Request {
            arg: Some("feature x".to_owned()),
            ..Request::new(next_request_id(), contribution)
        }
    }

    fn load(script: &str) -> (tempfile::TempDir, Plugin) {
        let dir = stub_plugin(&manifest("stub", ""), script);
        let plugin = Plugin::load(&dir.path().join("stub"), &[])
            .unwrap()
            .unwrap();
        (dir, plugin)
    }

    fn call(plugin: &Plugin, request: &Request) -> Result<Answer> {
        invoke(
            Path::new(SHELL),
            plugin,
            request,
            Duration::from_secs(15),
            &Cancel::default(),
        )
        .map(|response| response.answer)
    }

    #[test]
    fn invoke_sends_the_request_on_stdin_and_takes_the_answer_with_its_id() {
        let (dir, plugin) = load(
            r#"read -r line
printf '%s\n' "$line" > request.json
id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
echo 'a banner'
echo '{"id":0,"error":"not mine"}'
printf '{"id":%s,"effects":[{"fill":{"text":"wt "}}]}\n' "$id""#,
        );
        let request = request("create");
        assert_eq!(
            call(&plugin, &request).unwrap(),
            Answer::Effects(vec![Effect::Fill {
                text: "wt ".to_owned()
            }])
        );
        let sent = std::fs::read_to_string(dir.path().join("stub/request.json")).unwrap();
        let sent: Request = serde_json::from_str(&sent).unwrap();
        assert_eq!(sent, request);
    }

    const SORT: &str = "[[setting]]\nkey = \"sort\"\ntitle = \"Sort\"\ntype = \"choice\"\nchoices = [\"name\", \"recent\"]\ndefault = \"name\"\n";

    #[test]
    fn requests_carry_the_settings_the_config_gives_else_their_defaults() {
        let limit =
            "[[setting]]\nkey = \"limit\"\ntitle = \"Limit\"\ntype = \"integer\"\ndefault = 5\n";
        let script = r#"while read -r line; do
printf '%s\n' "$line" > request.json
id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
printf '{"id":%s,"effects":[]}\n' "$id"
done"#;
        for mode in ["", "mode = \"persistent\"\n"] {
            let dir = stub_plugin(&manifest("stub", &format!("{mode}{SORT}{limit}")), script);
            let (mut plugins, errors) = discover(&[dir.path().to_owned()], &[]);
            assert!(errors.is_empty(), "{errors:?}");
            let given = BTreeMap::from([
                ("sort".to_owned(), "recent".into()),
                ("limit".to_owned(), "many".into()),
                ("srot".to_owned(), "name".into()),
            ]);
            assert_eq!(
                plugins[0].configure(&given),
                [
                    "[plugins.stub] limit: Needs a whole number",
                    "[plugins.stub] srot: The plugin has no such setting",
                ]
            );
            call(&plugins[0], &request("create")).unwrap();
            let sent = std::fs::read_to_string(dir.path().join("stub/request.json")).unwrap();
            let sent: Request = serde_json::from_str(&sent).unwrap();
            let settings = serde_json::json!({"sort": "recent", "limit": 5});
            assert_eq!(Value::from(sent.context.settings), settings, "{mode}");
        }
    }

    #[test]
    fn a_manifest_whose_settings_cant_be_set_is_refused() {
        for (name, settings, problem) in [
            (
                "a",
                SORT.replace("\"name\"\n", "\"size\"\n"),
                "setting `sort`'s `default`: Needs one of name, recent",
            ),
            (
                "a",
                format!("{SORT}{SORT}"),
                "two settings have the id `sort`",
            ),
            (
                "a",
                SORT.replace("sort", "enabled"),
                "setting `enabled` is Benches' own",
            ),
            (
                "disabled",
                String::new(),
                "`disabled` is a key of `[plugins]`",
            ),
        ] {
            let dir = plugins_dir(&[("a", &manifest(name, &settings))]);
            let (plugins, errors) = discover(&[dir.path().to_owned()], &[]);
            assert!(plugins.is_empty());
            let error = format!("{:#}", errors[0]);
            assert!(error.contains(problem), "{error}");
        }
    }

    /// A script answering the request's id with `answer`'s JSON fields, after `before`.
    fn answering(before: &str, answer: &str) -> String {
        format!(
            r#"read -r line
id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
printf '{before}{{"id":%s,{answer}}}\n' "$id""#
        )
    }

    #[test]
    fn an_answer_after_shell_noise_on_its_line_is_still_read() {
        let (_dir, plugin) = load(&answering(r"\033[?1h\033=hello ", r#""effects":["close"]"#));
        let answer = call(&plugin, &request("list")).unwrap();
        assert_eq!(answer, Answer::Effects(vec![Effect::Close]));
    }

    #[test]
    fn a_malformed_answer_says_what_is_wrong_with_it() {
        let (_dir, plugin) = load(&answering("", r#""effects":[{"open_split":{}}]"#));
        let error = format!("{:#}", call(&plugin, &request("list")).unwrap_err());
        assert!(error.contains("open_split"), "{error}");
    }

    #[test]
    fn a_plugin_that_fails_without_answering_reports_its_last_error_line() {
        let (_dir, plugin) =
            load("echo 'first' >&2; printf '\\033[31m✗ no repository\\033[0m\\n' >&2; exit 3");
        let error = call(&plugin, &request("list")).unwrap_err();
        assert_eq!(format!("{error:#}"), "stub: ✗ no repository");
        let (_dir, plugin) = load("exit 0");
        let error = call(&plugin, &request("list")).unwrap_err();
        assert_eq!(format!("{error:#}"), "stub gave no answer");
    }

    #[test]
    fn an_answer_to_another_request_says_which_it_answered() {
        let (_dir, plugin) = load(r#"echo '{"id":999999,"effects":["close"]}'"#);
        let request = request("list");
        let error = call(&plugin, &request).unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            format!("stub answered request 999999, not {}", request.id)
        );
    }

    #[test]
    fn what_the_login_shell_prints_as_it_starts_is_not_the_plugins_error() {
        // As dash and bash do when started with `-i` and no terminal.
        let shell_dir = tempfile::tempdir().unwrap();
        let shell = shell_dir.path().join("sh");
        crate::test_support::write_executable(
            &shell,
            "#!/bin/sh\necho 'sh: no job control in this shell' >&2\nexec /bin/sh \"$@\"\n",
        );
        let noisy_call = |script| {
            let (_dir, plugin) = load(script);
            let request = request("list");
            let error = invoke(
                &shell,
                &plugin,
                &request,
                Duration::from_secs(15),
                &Cancel::default(),
            );
            format!("{:#}", error.unwrap_err())
        };
        assert_eq!(noisy_call("exit 0"), "stub gave no answer");
        assert_eq!(noisy_call("exit 3"), "stub failed: exit status: 3");
        assert_eq!(
            noisy_call("echo '✗ no repository' >&2; exit 3"),
            "stub: ✗ no repository"
        );
    }

    #[test]
    fn a_plugin_outlasting_its_timeout_is_ended() {
        let (_dir, plugin) = load("sleep 30");
        let error = invoke(
            Path::new(SHELL),
            &plugin,
            &request("list"),
            Duration::from_millis(300),
            &Cancel::default(),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("took longer"), "{error:#}");
    }

    #[test]
    fn the_executable_is_found_in_the_plugin_then_beside_the_app_then_by_the_shell() {
        let (dir, plugin) = load("exit 0");
        let in_plugin = dir.path().join("stub/run");
        let app = tempfile::tempdir().unwrap();
        assert_eq!(
            plugin.exec(Some(app.path())),
            in_plugin.display().to_string()
        );
        std::fs::remove_file(&in_plugin).unwrap();
        assert_eq!(plugin.exec(Some(app.path())), "run");
        std::fs::write(app.path().join("run"), "").unwrap();
        let beside_app = app.path().join("run").display().to_string();
        assert_eq!(plugin.exec(Some(app.path())), beside_app);
        assert_eq!(plugin.exec(None), "run");
    }

    /// Answers each request until stdin closes: `fill` with its own pid, after a second for
    /// `slow`, never for `hang`, and exiting for `crash`. Keeps its pid in `pids` once per start
    /// and the ids of cancelled requests in `cancels`. An `open` pushes a view and a patch before
    /// answering, and a `close` keeps the panel it closes in `closes`.
    const PERSISTENT: &str = r#"echo $$ >> pids
while read -r line; do
    id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
    case "$line" in
    *'"method":"cancel"'*) echo "$id" >> cancels ;;
    *'"contribution":"slow"'*) (sleep 1; printf '{"id":%s,"effects":["close"]}\n' "$id") & ;;
    *'"method":"open"'*)
        printf '{"panel":%s,"view":{"status":"main","sections":[{"id":"changes","title":"Changes","rows":[{"key":"a","label":"a.rs"}]}]}}\n' "$id"
        printf '{"panel":%s,"patch":[{"op":"upsert","section":"changes","rows":[{"key":"b","label":"b.rs"}]}]}\n' "$id"
        printf '{"id":%s,"effects":[]}\n' "$id" ;;
    *'"method":"close"'*) printf '%s\n' "$line" | sed 's/.*"panel":\([0-9]*\).*/\1/' >> closes ;;
    *'"contribution":"hang"'*) ;;
    *'"contribution":"crash"'*) echo '✗ crashed' >&2; exit 3 ;;
    *) printf '{"id":%s,"effects":[{"fill":{"text":"%s"}}]}\n' "$id" "$$" ;;
    esac
done"#;

    fn persistent() -> (tempfile::TempDir, Plugin) {
        let dir = stub_plugin(&manifest("stub", "mode = \"persistent\""), PERSISTENT);
        let plugin = Plugin::load(&dir.path().join("stub"), &[])
            .unwrap()
            .unwrap();
        (dir, plugin)
    }

    /// The pid the persistent stub answered with.
    fn answering_pid(plugin: &Plugin) -> String {
        match call(plugin, &request("pid")).unwrap() {
            Answer::Effects(effects) => match effects.as_slice() {
                [Effect::Fill { text }] => text.clone(),
                _ => panic!("{effects:?}"),
            },
            answer => panic!("{answer:?}"),
        }
    }

    fn read_lines(path: &Path) -> Vec<String> {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    fn wait_for_lines(path: &Path, count: usize) -> Vec<String> {
        wait_until(
            Duration::from_secs(15),
            || format!("{count} lines in {}", path.display()),
            || Some(read_lines(path)).filter(|lines| lines.len() == count),
        )
    }

    #[test]
    fn a_persistent_plugin_serves_every_request_from_one_process() {
        let (dir, plugin) = persistent();
        let first = answering_pid(&plugin);
        assert_eq!(answering_pid(&plugin), first);
        assert_eq!(read_lines(&dir.path().join("stub/pids")), [first]);
    }

    #[test]
    fn answers_reach_their_callers_in_whatever_order_they_come() {
        let (_dir, plugin) = persistent();
        std::thread::scope(|scope| {
            let slow = scope.spawn(|| call(&plugin, &request("slow")));
            let started = std::time::Instant::now();
            answering_pid(&plugin);
            assert!(started.elapsed() < Duration::from_secs(1));
            assert_eq!(
                slow.join().unwrap().unwrap(),
                Answer::Effects(vec![Effect::Close])
            );
        });
    }

    #[test]
    fn a_crashed_persistent_plugin_reports_why_and_starts_again() {
        let (_dir, plugin) = persistent();
        let first = answering_pid(&plugin);
        let error = call(&plugin, &request("crash")).unwrap_err();
        assert_eq!(format!("{error:#}"), "stub: ✗ crashed");
        assert_ne!(answering_pid(&plugin), first);
    }

    #[test]
    fn a_persistent_plugin_is_told_of_requests_that_time_out_or_are_cancelled() {
        let (dir, plugin) = persistent();
        let hang = request("hang");
        let error = invoke(
            Path::new(SHELL),
            &plugin,
            &hang,
            Duration::from_millis(300),
            &Cancel::default(),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("took longer"), "{error:#}");
        let cancels = dir.path().join("stub/cancels");
        assert_eq!(wait_for_lines(&cancels, 1), [hang.id.to_string()]);

        let cancel = Cancel::default();
        std::thread::scope(|scope| {
            let call = scope.spawn(|| {
                let timeout = Duration::from_secs(15);
                invoke(
                    Path::new(SHELL),
                    &plugin,
                    &request("hang"),
                    timeout,
                    &cancel,
                )
            });
            std::thread::sleep(Duration::from_millis(100));
            cancel.cancel().unwrap();
            let error = call.join().unwrap().unwrap_err();
            assert_eq!(format!("{error:#}"), "“stub” was cancelled");
        });
        wait_for_lines(&cancels, 2);
    }

    #[test]
    fn shutting_a_persistent_plugin_down_ends_its_process() {
        let (_dir, plugin) = persistent();
        let pid: i32 = answering_pid(&plugin).parse().unwrap();
        plugin.shutdown();
        wait_for_pid_exit(pid, Duration::from_secs(15), "the plugin");
        assert_ne!(answering_pid(&plugin), pid.to_string());
    }

    fn open(plugin: &Plugin) -> (Request, PanelFeed, mpsc::Receiver<()>) {
        let request = Request {
            method: Method::Open,
            ..request("changes")
        };
        let (sender, notified) = mpsc::channel();
        let notify = move || {
            sender.send(()).ok();
        };
        let (feed, answer) = plugin
            .open_panel(Path::new(SHELL), &request, Duration::from_secs(15), notify)
            .unwrap();
        assert_eq!(answer.answer, Answer::Effects(Vec::new()));
        (request, feed, notified)
    }

    fn row_keys(view: &Option<PanelView>) -> Vec<&str> {
        let sections = view.iter().flat_map(|view| &view.sections);
        let rows = sections.flat_map(|section| &section.rows);
        rows.map(|row| row.key.as_str()).collect()
    }

    #[test]
    fn a_panel_takes_what_its_plugin_pushes_in_order_until_it_closes() {
        let (dir, plugin) = persistent();
        let (request, mut feed, notified) = open(&plugin);
        assert_eq!(notified.try_iter().count(), 2);
        let mut view = None;
        let change = feed.update(&mut view);
        assert_eq!((change.changed, change.error), (true, None));
        assert_eq!(row_keys(&view), ["a", "b"]);
        assert_eq!(feed.update(&mut view), PanelChange::default());
        plugin.close_panel(request.id, "changes");
        let closes = dir.path().join("stub/closes");
        assert_eq!(wait_for_lines(&closes, 1), [request.id.to_string()]);
    }

    #[test]
    fn a_panel_hears_when_its_plugin_ends() {
        let (_dir, plugin) = persistent();
        let (_, mut feed, notified) = open(&plugin);
        call(&plugin, &request("crash")).unwrap_err();
        notified.recv_timeout(Duration::from_secs(15)).unwrap();
        let ended = wait_until(
            Duration::from_secs(15),
            || "the panel never heard its plugin end".to_owned(),
            || feed.update(&mut None).ended,
        );
        assert_eq!(ended, "stub: ✗ crashed");
    }

    fn queue_view(feed: &PanelFeed, json: &str) {
        let view = RawValue::from_string(json.to_owned()).unwrap();
        lock(&feed.queue).view(&view);
    }

    fn queue_patch(feed: &PanelFeed, json: &str) {
        lock(&feed.queue)
            .patches
            .push(Ok(serde_json::from_str(json).unwrap()));
    }

    const VIEW: &str = r#"{"sections":[{"id":"s","title":"S","rows":[{"key":"a","label":"a"}]}]}"#;
    const ADD_B: &str = r#"[{"op":"upsert","section":"s","rows":[{"key":"b","label":"b"}]}]"#;

    #[test]
    fn a_whole_view_replaces_what_was_pushed_before_it_unread() {
        let mut feed = PanelFeed::new();
        queue_view(&feed, r#"{"sections":"not a list"}"#);
        queue_patch(&feed, r#"[{"op":"remove","section":"gone","keys":[]}]"#);
        queue_view(&feed, VIEW);
        queue_patch(&feed, ADD_B);
        let mut view = None;
        let change = feed.update(&mut view);
        assert_eq!((change.changed, change.error), (true, None));
        assert_eq!(row_keys(&view), ["a", "b"]);
    }

    #[test]
    fn the_same_view_pushed_again_is_skipped_unless_a_patch_came_between() {
        let mut feed = PanelFeed::new();
        let mut view = None;
        queue_view(&feed, VIEW);
        assert!(feed.update(&mut view).changed);
        queue_view(&feed, VIEW);
        assert!(!feed.update(&mut view).changed);
        queue_patch(&feed, ADD_B);
        assert!(feed.update(&mut view).changed);
        queue_view(&feed, VIEW);
        assert!(feed.update(&mut view).changed);
        assert_eq!(row_keys(&view), ["a"]);
    }

    #[test]
    fn a_patch_with_no_view_to_change_is_an_error() {
        let mut feed = PanelFeed::new();
        queue_patch(&feed, ADD_B);
        let change = feed.update(&mut None);
        let error = "the plugin pushed a patch before any view";
        assert_eq!(change.error.as_deref(), Some(error));
    }

    #[test]
    fn a_view_that_cant_be_shown_keeps_the_last_and_drops_its_patches() {
        let mut feed = PanelFeed::new();
        let mut view = None;
        queue_view(&feed, VIEW);
        feed.update(&mut view);
        let twins = r#"{"sections":[{"id":"s","title":"S"},{"id":"s","title":"T"}]}"#;
        queue_view(&feed, twins);
        queue_patch(&feed, ADD_B);
        let change = feed.update(&mut view);
        let error = "the plugin pushed a view Benches can't show: two sections have the id `s`";
        assert_eq!(change.error.as_deref(), Some(error));
        assert_eq!(row_keys(&view), ["a"]);
        queue_view(&feed, VIEW);
        assert!(feed.update(&mut view).changed, "it puts the panel right");
    }

    #[test]
    fn only_a_persistent_plugin_may_have_a_panel() {
        let panel = "[[panel]]\nid = \"changes\"\ntitle = \"Changes\"";
        let dir = plugins_dir(&[
            ("oneshot", &manifest("oneshot", panel)),
            (
                "persistent",
                &manifest("persistent", &format!("mode = \"persistent\"\n{panel}")),
            ),
        ]);
        let (plugins, errors) = discover(&[dir.path().to_owned()], &[]);
        assert_eq!(names(&plugins), ["persistent"]);
        let error = format!("{:#}", errors[0]);
        assert!(error.contains("only a persistent plugin"), "{error}");
    }

    #[test]
    fn timeouts_fall_back_from_the_contribution_to_the_plugin_to_five_seconds() {
        let dir = plugins_dir(&[
            ("a", &manifest("a", "timeout = \"2m\"")),
            ("b", &manifest("b", "")),
        ]);
        let (plugins, _) = discover(&[dir.path().to_owned()], &[]);
        assert_eq!(plugins[0].timeout(Some("120s")), Duration::from_secs(120));
        assert_eq!(plugins[0].timeout(None), Duration::from_secs(120));
        assert_eq!(plugins[1].timeout(None), DEFAULT_TIMEOUT);
    }
}
