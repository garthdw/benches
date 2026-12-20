//! Command palette plugins: the `plugin.toml` manifest and protocol v1, which the host and
//! plugins written in Rust share, with helpers for both. See `docs/plugins/reference.md`.

use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

pub use benches_platform::command::{self, Cancel};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PROTOCOL_VERSION: u32 = 1;

/// A plugin's `plugin.toml`. Everything the palette shows before Enter comes from here, so
/// typing spawns no process.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Unique among plugins. A user plugin overrides a bundled one with the same name.
    pub name: String,
    pub description: Option<String>,
    /// The executable, in the plugin's folder or beside the Benches executable, else found by
    /// the login shell.
    pub exec: String,
    /// Commands the login shell must find, or the plugin stays hidden.
    #[serde(default)]
    pub requires: Vec<String>,
    #[serde(default)]
    pub mode: Mode,
    /// How long a call may take, such as `5s` or `2m`, unless a contribution sets its own.
    /// Defaults to 5 seconds.
    pub timeout: Option<String>,
    #[serde(default, rename = "command")]
    pub commands: Vec<CommandContribution>,
    #[serde(default, rename = "prefix")]
    pub prefixes: Vec<PrefixContribution>,
    #[serde(default, rename = "row_action")]
    pub row_actions: Vec<RowActionContribution>,
    #[serde(default, rename = "provider")]
    pub providers: Vec<ProviderContribution>,
    #[serde(default, rename = "panel")]
    pub panels: Vec<PanelContribution>,
}

/// A panel docked beside the terminals, which the plugin draws by pushing views while it is
/// open. Only a persistent plugin can keep one up to date.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PanelContribution {
    pub id: String,
    /// The panel's heading, and its command's label: `Toggle {title}`.
    pub title: String,
    pub when: Option<When>,
    /// Offered only in a project whose root holds a file or folder with one of these names.
    #[serde(default)]
    pub files: Vec<String>,
}

/// A search source asked, once typing pauses, for the subjects matching what the command centre
/// is given, which it offers beside the jump command's folder.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProviderContribution {
    pub id: String,
    pub subject: SubjectKind,
    /// How many characters must be typed before the plugin is asked. Defaults to 2.
    pub min_chars: Option<usize>,
    pub timeout: Option<String>,
}

/// A palette command, ranked with the built-in ones. It sets exactly one of `invoke` and `fill`.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CommandContribution {
    pub id: String,
    pub label: String,
    pub when: Option<When>,
    /// Offered only in a project whose root holds a file or folder with one of these names.
    #[serde(default)]
    pub files: Vec<String>,
    /// The contribution to invoke the plugin with.
    pub invoke: Option<String>,
    /// Text to put in the palette's input instead, without running the plugin.
    pub fill: Option<String>,
    /// Shown while the invoke runs, keeping the palette busy until it answers or Esc cancels it.
    pub busy: Option<String>,
    /// Shown while the rows of a page load, when `busy` is unset. Defaults to `Loading…`.
    pub loading: Option<String>,
    pub timeout: Option<String>,
}

/// A row offered once the query starts with `prefix` and the rest of it matches `arg`. Picking
/// it invokes the plugin, unless it sets `tray`.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PrefixContribution {
    pub id: String,
    pub prefix: String,
    /// A regular expression the query after `prefix` must match. Defaults to `^$`, nothing.
    pub arg: Option<String>,
    /// The row's label, where `{arg}` is the query after `prefix`, trimmed, and
    /// `{project.name}` the active project's name.
    pub label: String,
    /// The label when `{arg}` isn't empty. Defaults to `label`.
    pub label_with_arg: Option<String>,
    /// Asks the plugin for rows matching `{arg}` once typing pauses, which replace this row
    /// once they come. The row stays meanwhile, and Enter on it invokes the plugin as usual.
    #[serde(default)]
    pub dynamic: bool,
    /// A command to run in the drawer instead of invoking the plugin, where `{arg}` is the query
    /// after `prefix`, trimmed and unquoted, as if typed at a prompt.
    pub tray: Option<String>,
    pub when: Option<When>,
    /// Offered only in a project whose root holds a file or folder with one of these names.
    #[serde(default)]
    pub files: Vec<String>,
    pub busy: Option<String>,
    pub loading: Option<String>,
    pub timeout: Option<String>,
}

/// A secondary action on a row the host owns, invoked with that row's subject.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RowActionContribution {
    pub id: String,
    pub subject: SubjectKind,
    #[serde(default)]
    pub chord: RowChord,
    /// Shown after the chord below the selected row.
    pub hint: String,
    pub busy: Option<String>,
    pub loading: Option<String>,
    pub timeout: Option<String>,
}

/// How the host runs the plugin.
#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Once per request, which reads one request and exits.
    #[default]
    Oneshot,
    /// Started on the first request and kept for the rest, answering each by its `id` in
    /// whatever order they finish, until its stdin closes. Reload Config restarts it.
    Persistent,
}

/// When a contribution is offered.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Eq)]
pub enum When {
    /// A project is open.
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "torn_off")]
    TornOff,
    #[serde(rename = "!torn_off")]
    NotTornOff,
    #[serde(rename = "projects>1")]
    SeveralProjects,
}

/// The rows a row action applies to.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SubjectKind {
    /// A folder, such as the jump command's or a provider's.
    Folder,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema, PartialEq, Eq)]
pub enum RowChord {
    #[default]
    #[serde(rename = "mod+enter")]
    ModEnter,
}

/// What the host sends a plugin, one JSON object per line.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Request {
    pub v: u32,
    pub id: u64,
    pub method: Method,
    pub contribution: String,
    pub arg: Option<String>,
    pub subject: Option<Subject>,
    /// A page row's `data`, echoed back when the row invokes the plugin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    /// What is typed, for a `query`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// The `open` request's id of the panel this request comes from, or that `close` closes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel: Option<u64>,
    /// How many monospace cells wide a panel's `detail` is, for a row's `select`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub columns: Option<u16>,
    pub context: Context,
}

impl Request {
    /// An `invoke` of `contribution` with no argument, subject, data or query, from no window.
    pub fn new(id: u64, contribution: impl Into<String>) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            id,
            method: Method::Invoke,
            contribution: contribution.into(),
            arg: None,
            subject: None,
            data: None,
            query: None,
            panel: None,
            columns: None,
            context: Context::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Invoke,
    /// Asks for what matches `query`: rows for a dynamic prefix or a page the plugin filters,
    /// subjects for a provider.
    Query,
    Cancel,
    /// Opens the panel `contribution` names. The request's `id` names the open panel from then
    /// on, in the views the plugin pushes and in the requests its rows make.
    Open,
    /// Closes the panel whose `open` had the id in `panel`.
    Close,
}

/// Tells a persistent plugin the host no longer waits for the request with this `id`, which
/// it may stop working on. Its answer, should one come, is dropped.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct CancelRequest {
    pub v: u32,
    pub method: Method,
    pub id: u64,
}

impl CancelRequest {
    pub fn new(id: u64) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            method: Method::Cancel,
            id,
        }
    }
}

/// A row the host owns, passed to a plugin as what it acts on.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Subject {
    Folder { path: PathBuf },
}

/// What the host knows of the window a request comes from.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct Context {
    pub project: Option<ProjectInfo>,
    /// The active tab's directory.
    pub cwd: Option<PathBuf>,
    pub working_directory: PathBuf,
    /// `macos` or `linux`.
    pub platform: String,
    pub projects: Vec<ProjectInfo>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct ProjectInfo {
    pub root: PathBuf,
    pub name: String,
}

/// A plugin's answer to the request with the same `id`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Response {
    pub id: u64,
    #[serde(flatten)]
    pub answer: Answer,
    /// Who narrows a page of `rows` as the user types.
    #[serde(default, skip_serializing_if = "Filter::is_host")]
    pub filter: Filter,
}

impl Response {
    pub fn new(id: u64, answer: Answer) -> Self {
        Self {
            id,
            answer,
            filter: Filter::Host,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Filter {
    /// The host ranks the rows it has against what is typed.
    #[default]
    Host,
    /// The host sends a `query` with what is typed, once typing pauses, and shows the rows the
    /// plugin answers with in its order. For lists too large to send whole.
    Plugin,
}

impl Filter {
    fn is_host(&self) -> bool {
        *self == Filter::Host
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// Run these, closing the palette unless they fill it or report an error.
    Effects(Vec<Effect>),
    /// Show these as a page the user filters by typing.
    Rows(Vec<Row>),
    /// A provider's finds, best first, offered as rows the host owns.
    Subjects(Vec<Subject>),
    /// Shown in the palette's error line.
    Error(String),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Row {
    pub label: String,
    /// Shown dimmed after the label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Words that match typing without being shown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
    /// Echoed back in the request when `enter` invokes the plugin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    pub enter: Enter,
    /// What ⌘↵ does, when it does something else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt: Option<Alternative>,
}

/// A row's second action.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Alternative {
    /// Shown after the chord below the selected row.
    pub hint: String,
    pub enter: Enter,
}

/// What picking a page row does.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
pub enum Enter {
    Effects(Vec<Effect>),
    Invoke { invoke: String },
}

/// What the host does with an answer. The vocabulary is closed: plugins never touch the UI.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    OpenProject {
        path: PathBuf,
    },
    OpenTab {
        title: String,
        command: Option<String>,
        cwd: Option<PathBuf>,
    },
    OpenTray {
        command: String,
        cwd: Option<PathBuf>,
    },
    SwitchProject {
        root: PathBuf,
    },
    /// Moves the active project to `path`, and the focused shell with it if it is at its prompt.
    MoveProject {
        path: PathBuf,
    },
    /// A built-in command by its id, such as `new_shell`.
    RunCommand {
        id: String,
    },
    /// Puts `text` in the palette's input, keeping it open.
    Fill {
        text: String,
    },
    OpenUrl {
        url: String,
    },
    Error {
        message: String,
    },
    Close,
}

/// A view a persistent plugin pushes for an open panel, unasked and whole, on a line of its own.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct PanelUpdate {
    /// The id of the panel's `open` request.
    pub panel: u64,
    pub view: PanelView,
}

/// What an open panel shows. The host draws it, so the vocabulary is closed, as effects are.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct PanelView {
    /// A line under the panel's title, such as the branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<PanelSection>,
    /// Text shown below the rows, such as the selected file's diff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<PanelDetail>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct PanelDetail {
    pub title: String,
    /// Drawn in a monospace font, unwrapped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<StyledLine>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct StyledLine {
    pub text: String,
    /// Styles of byte ranges of `text`, in order and apart.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub styles: Vec<TextStyle>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct TextStyle {
    pub start: usize,
    pub end: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fg: Option<TextColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<TextColor>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub italic: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

/// A colour of the 256-colour terminal palette, which the host takes from its theme, or an
/// RGB triple.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum TextColor {
    Palette(u8),
    Rgb([u8; 3]),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct PanelSection {
    pub title: String,
    /// A button beside the title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<PanelButton>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<PanelRow>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct PanelButton {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    pub enter: Enter,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct PanelRow {
    /// Unique in its section, so the host keeps the row's place across views.
    pub key: String,
    pub label: String,
    /// Shown dimmed after the label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// A short marker before the label, such as a file's status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<Badge>,
    /// How far the row is indented, for trees.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub depth: u16,
    /// Echoed back in the request when `enter` invokes the plugin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    /// What ↵ on the row does, and clicking it unless it has `select`, or its badge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enter: Option<Enter>,
    /// What selecting the row, by a click or ↑ and ↓, does, such as showing its diff as the
    /// view's `detail`. An invoke is sent `columns`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select: Option<Enter>,
}

fn is_zero(depth: &u16) -> bool {
    *depth == 0
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Badge {
    pub text: String,
    #[serde(default)]
    pub tone: Tone,
}

/// A badge's colour, which the host picks from its theme.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    #[default]
    Plain,
    Added,
    Changed,
    Removed,
    Conflict,
}

/// Pushes `update` on stdout, a line of its own between `serve`'s answers.
pub fn push(update: &PanelUpdate) -> io::Result<()> {
    let line = serde_json::to_string(update)?;
    // `Stdout::write_fmt` holds its lock for the whole line, as `serve`'s answers do.
    let mut stdout = io::stdout();
    writeln!(stdout, "{line}")?;
    stdout.flush()
}

/// The JSON schema of `plugin.toml`.
pub fn schema() -> String {
    format!("{:#}\n", schemars::schema_for!(Manifest).as_value())
}

/// Answers each request on stdin with `answer` until stdin closes, which suits both modes. Each
/// request runs on its own thread, so a slow one holds up none of the others. A `cancel` line
/// fires the request's `Cancel`, which ends the command it runs through `command::output`.
pub fn serve(answer: impl Fn(&Request, &Cancel) -> Answer + Sync) -> io::Result<()> {
    serve_lines(io::stdin().lock(), io::stdout(), answer)
}

/// `serve`, reading requests from `input` and writing answers to `output`.
fn serve_lines(
    input: impl BufRead,
    output: impl Write + Send,
    answer: impl Fn(&Request, &Cancel) -> Answer + Sync,
) -> io::Result<()> {
    let output = Mutex::new(output);
    let respond = |response: Response| -> io::Result<()> {
        let line = serde_json::to_string(&response)?;
        let mut output = output.lock().unwrap_or_else(PoisonError::into_inner);
        writeln!(output, "{line}")?;
        output.flush()
    };
    let running = Mutex::new(HashMap::<u64, Cancel>::new());
    let running = &running;
    std::thread::scope(|scope| {
        for line in input.lines() {
            let Ok(value) = serde_json::from_str::<Value>(&line?) else {
                continue;
            };
            let id = value.get("id").and_then(Value::as_u64).unwrap_or_default();
            if value.get("method") == Some(&Value::from("cancel")) {
                if let Some(cancel) = lock(running).get(&id)
                    && let Err(error) = cancel.cancel()
                {
                    eprintln!("cancel request {id}: {error}");
                }
                continue;
            }
            let cancel = Cancel::default();
            lock(running).insert(id, cancel.clone());
            let (answer, respond) = (&answer, &respond);
            scope.spawn(move || {
                let answer = match serde_json::from_value::<Request>(value) {
                    Ok(request) => answer(&request, &cancel),
                    Err(error) => Answer::Error(format!("Unreadable request: {error}")),
                };
                lock(running).remove(&id);
                if let Err(error) = respond(Response::new(id, answer)) {
                    eprintln!("answer request {id}: {error}");
                }
            });
        }
        Ok(())
    })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Drops CSI sequences such as colours, which is all the commands plugins and their host run
/// print.
pub fn strip_escapes(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(char) = chars.next() {
        if char != '\x1b' {
            plain.push(char);
        } else if chars.next() == Some('[') {
            for char in chars.by_ref() {
                if ('@'..='~').contains(&char) {
                    break;
                }
            }
        }
    }
    plain
}

/// The path with `~` for the home folder.
pub fn abbreviate_home(path: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home
        .as_deref()
        .and_then(|home| path.strip_prefix(home).ok())
    {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use nix::sys::signal::kill;
    use nix::unistd::Pid;

    use super::*;

    #[test]
    fn the_worktrunk_manifest_parses() {
        let manifest: Manifest = toml::from_str(
            r#"
name = "worktrunk"
description = "Git worktrees through Worktrunk's `wt`"
exec = "benches-worktrunk"
requires = ["wt"]

[[command]]
id = "open"
label = "Open worktree…"
when = "project"
invoke = "list"
loading = "Loading worktrees…"

[[command]]
id = "create"
label = "Create worktree…"
when = "project"
fill = "wt "

[[prefix]]
id = "create"
prefix = "wt "
arg = '^[^-\s]\S*$'
label = "Create worktree “{arg}”"
when = "project"
busy = "Creating worktree…"
timeout = "120s"

[[prefix]]
id = "list"
prefix = "wts"
arg = '^(| .*)$'
label = "Open a worktree of {project.name}"
label_with_arg = "Open a worktree of {project.name} matching “{arg}”"
when = "project"

[[row_action]]
id = "list"
subject = "folder"
chord = "mod+enter"
hint = "worktrees"
"#,
        )
        .unwrap();
        assert_eq!(manifest.commands.len(), 2);
        assert_eq!(manifest.commands[0].invoke.as_deref(), Some("list"));
        assert_eq!(manifest.prefixes[1].when, Some(When::Project));
        assert_eq!(manifest.row_actions[0].subject, SubjectKind::Folder);
    }

    #[test]
    fn commands_and_prefixes_may_need_files_in_the_project() {
        let manifest: Manifest = toml::from_str(
            r#"
name = "just"
exec = "benches-just"

[[command]]
id = "recipes"
label = "Run just recipe…"
invoke = "recipes"
files = ["justfile", "Justfile", ".justfile"]

[[command]]
id = "anywhere"
label = "Anywhere"
fill = "just "

[[prefix]]
id = "run"
prefix = "just "
label = "Run just {arg}"
files = ["justfile"]
"#,
        )
        .unwrap();
        let commands = &manifest.commands;
        assert_eq!(commands[0].files, ["justfile", "Justfile", ".justfile"]);
        assert!(commands[1].files.is_empty());
        assert_eq!(manifest.prefixes[0].files, ["justfile"]);
    }

    #[test]
    fn a_prefix_may_run_its_command_in_the_drawer() {
        let manifest: Manifest = toml::from_str(
            r#"
name = "just"
exec = "benches-just"

[[prefix]]
id = "run"
prefix = "just "
arg = '^\S.*$'
label = "Run “just {arg}”"
tray = "just {arg}"
"#,
        )
        .unwrap();
        assert_eq!(manifest.prefixes[0].tray.as_deref(), Some("just {arg}"));
    }

    #[test]
    fn unknown_manifest_keys_are_errors() {
        let error =
            toml::from_str::<Manifest>("name = \"x\"\nexec = \"x\"\nsandbox = true").unwrap_err();
        assert!(error.to_string().contains("sandbox"), "{error}");
    }

    #[test]
    fn plugins_run_once_per_request_unless_persistent() {
        let parse =
            |rest| toml::from_str::<Manifest>(&format!("name = \"x\"\nexec = \"x\"\n{rest}"));
        assert_eq!(parse("").unwrap().mode, Mode::Oneshot);
        assert_eq!(
            parse("mode = \"persistent\"").unwrap().mode,
            Mode::Persistent
        );
        assert!(parse("mode = \"forever\"").is_err());
        assert_eq!(
            serde_json::to_string(&CancelRequest::new(7)).unwrap(),
            r#"{"v":1,"method":"cancel","id":7}"#
        );
    }

    #[test]
    fn requests_and_responses_read_as_the_docs_show() {
        let request = Request {
            arg: Some("feature-x".to_owned()),
            ..Request::new(7, "create")
        };
        let line = serde_json::to_string(&request).unwrap();
        assert!(
            line.starts_with(r#"{"v":1,"id":7,"method":"invoke","contribution":"create","arg":"feature-x","subject":null,"context":{"#),
            "{line}"
        );
        let subject = serde_json::to_value(Subject::Folder {
            path: PathBuf::from("/dev/site"),
        })
        .unwrap();
        assert_eq!(
            subject,
            serde_json::json!({"folder": {"path": "/dev/site"}})
        );

        let parse = |line: &str| serde_json::from_str::<Response>(line).unwrap();
        assert_eq!(
            parse(
                r#"{"id":7,"effects":[{"open_project":{"path":"/dev/site.feature-x"}},"close"]}"#
            ),
            Response::new(
                7,
                Answer::Effects(vec![
                    Effect::OpenProject {
                        path: PathBuf::from("/dev/site.feature-x")
                    },
                    Effect::Close
                ]),
            )
        );
        assert_eq!(
            parse(r#"{"id":7,"error":"✗ Branch feature-x already exists"}"#).answer,
            Answer::Error("✗ Branch feature-x already exists".to_owned())
        );
        let rows = parse(
            r#"{"id":9,"rows":[
                {"label":"main  ~/dev/site","data":{"path":"/dev/site"},"enter":[{"open_project":{"path":"/dev/site"}}]},
                {"label":"feature","keywords":["/dev/site.feature"],"enter":{"invoke":"open"}}
            ]}"#,
        );
        assert_eq!(rows.filter, Filter::Host);
        let Answer::Rows(rows) = rows.answer else {
            panic!("not rows");
        };
        assert_eq!(
            parse(r#"{"id":9,"rows":[],"filter":"plugin"}"#).filter,
            Filter::Plugin
        );
        assert_eq!(rows[0].data, Some(serde_json::json!({"path": "/dev/site"})));
        assert_eq!(
            rows[1].enter,
            Enter::Invoke {
                invoke: "open".to_owned()
            }
        );
    }

    #[test]
    fn a_tray_command_runs_in_the_folder_it_names_if_any() {
        let parse = |line: &str| serde_json::from_str::<Effect>(line).unwrap();
        assert_eq!(
            parse(r#"{"open_tray":{"command":"pnpm dev"}}"#),
            Effect::OpenTray {
                command: "pnpm dev".to_owned(),
                cwd: None,
            }
        );
        assert_eq!(
            parse(r#"{"open_tray":{"command":"pnpm dev","cwd":"/dev/site/web"}}"#),
            Effect::OpenTray {
                command: "pnpm dev".to_owned(),
                cwd: Some(PathBuf::from("/dev/site/web")),
            }
        );
    }

    #[test]
    fn serve_answers_every_request_by_id_but_not_cancels() {
        let request = |id: u64, contribution: &str| {
            serde_json::to_string(&Request::new(id, contribution)).unwrap()
        };
        let cancel = serde_json::to_string(&CancelRequest::new(1)).unwrap();
        let input = [
            request(1, "slow"),
            cancel,
            "a banner".to_owned(),
            r#"{"id":3}"#.to_owned(),
            request(2, "quick"),
        ]
        .join("\n");
        let mut output = Vec::new();
        serve_lines(input.as_bytes(), &mut output, |request, _| {
            if request.contribution == "slow" {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Answer::Error(request.contribution.clone())
        })
        .unwrap();
        let responses: Vec<Response> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(responses.len(), 3, "{responses:?}");
        assert!(
            matches!(&responses[2], Response { id: 1, answer: Answer::Error(text), .. } if text == "slow")
        );
        let unreadable = responses.iter().find(|response| response.id == 3).unwrap();
        assert!(
            matches!(&unreadable.answer, Answer::Error(text) if text.starts_with("Unreadable request")),
            "{unreadable:?}"
        );
    }

    #[test]
    fn a_cancel_ends_the_commands_its_request_runs() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let request = serde_json::to_string(&Request::new(1, "slow")).unwrap();
        let cancel = serde_json::to_string(&CancelRequest::new(1)).unwrap();
        // The request reads the cancel line only once its command has started.
        let (input, mut writer) = std::io::pipe().unwrap();
        writeln!(writer, "{request}").unwrap();
        let started = std::time::Instant::now();
        let mut output = Vec::new();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !pid_file.exists() {
                    std::thread::sleep(Duration::from_millis(10));
                }
                writeln!(writer, "{cancel}").unwrap();
                drop(writer);
            });
            serve_lines(io::BufReader::new(input), &mut output, |_, cancel| {
                let script = format!("sleep 30 & echo $! > '{}'; wait", pid_file.display());
                let mut sh = std::process::Command::new("sh");
                match command::output(sh.args(["-c", &script]), &[], None, cancel) {
                    Ok(output) => Answer::Error(format!("finished: {output:?}")),
                    Err(error) => Answer::Error(error.to_string()),
                }
            })
            .unwrap();
        });
        assert!(started.elapsed() < Duration::from_secs(10));
        let response: Response = serde_json::from_slice(&output).unwrap();
        assert_eq!(response.answer, Answer::Error("cancelled".to_owned()));
        let sleep: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while kill(Pid::from_raw(sleep), None).is_ok() {
            assert!(
                std::time::Instant::now() < deadline,
                "sleep outlived its cancel"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn the_home_folder_is_abbreviated_to_a_tilde() {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        assert_eq!(abbreviate_home(&home), "~");
        assert_eq!(abbreviate_home(&home.join("dev/site")), "~/dev/site");
        assert_eq!(abbreviate_home(Path::new("/dev/site")), "/dev/site");
    }

    #[test]
    fn escapes_are_stripped() {
        assert_eq!(strip_escapes("\x1b[31m✗ no\x1b[0m\n"), "✗ no\n");
    }

    #[test]
    fn the_committed_schema_is_current() {
        let committed = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../schema/plugin.schema.json"
        ));
        assert!(
            committed == schema(),
            "schema/plugin.schema.json is out of date; run `cargo run -- plugin schema > schema/plugin.schema.json`"
        );
    }

    #[test]
    fn the_docs_describe_every_manifest_setting() {
        let page = include_str!("../../../docs/plugins/reference.md");
        let schema: Value = serde_json::from_str(&schema()).unwrap();
        let tables = schema["$defs"]
            .as_object()
            .into_iter()
            .flat_map(|defs| defs.values());
        let missing: Vec<&String> = std::iter::once(&schema)
            .chain(tables)
            .filter_map(|table| table["properties"].as_object())
            .flat_map(|properties| properties.keys())
            .filter(|key| {
                !page
                    .lines()
                    .any(|line| line.starts_with(&format!("| `{key}` |")))
            })
            .collect();
        assert!(
            missing.is_empty(),
            "docs/plugins/reference.md has no table row for {missing:?}"
        );
    }
}
