//! Benches' worktrunk plugin: lists and creates git worktrees with Worktrunk's `wt`, as
//! `plugin.toml` offers. See `docs/plugins.md` for the protocol.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::{Context, Result, anyhow, bail};
use benches_plugin::{
    Alternative, Answer, Cancel, Effect, Enter, Request, Row, Subject, abbreviate_home, command,
    serve, strip_escapes,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;

fn main() -> Result<()> {
    // Worktrunk's shell integration runs `WORKTRUNK_BIN` in place of `wt`.
    let program =
        std::env::var_os("WORKTRUNK_BIN").map_or_else(|| PathBuf::from("wt"), PathBuf::from);
    serve(|request, cancel| {
        let wt = Wt {
            program: &program,
            cancel,
        };
        answer(request, &wt).unwrap_or_else(|error| Answer::Error(format!("{error:#}")))
    })
    .context("serve requests")
}

/// How to run `wt`: as `program`, ended when the host cancels the request. Each request runs
/// it once, as a `Cancel` serves one command.
struct Wt<'a> {
    program: &'a Path,
    cancel: &'a Cancel,
}

impl Wt<'_> {
    fn run(&self, root: &Path, args: &[&str]) -> Result<Output> {
        let mut wt = Command::new(self.program);
        wt.args(args).current_dir(root);
        command::output(&mut wt, &[], None, self.cancel)
            .with_context(|| format!("run {} in {}", self.program.display(), root.display()))
    }
}

fn answer(request: &Request, wt: &Wt) -> Result<Answer> {
    match (request.contribution.as_str(), &request.subject) {
        // A jump folder needn't be a repository, so one without worktrees opens itself.
        ("list", Some(Subject::Folder { path })) => Ok(match rows(wt, path) {
            rows if rows.is_empty() => Answer::Effects(vec![open_project(path.clone())]),
            rows => Answer::Rows(rows),
        }),
        ("list", None) => {
            let root = project_root(request)?;
            match rows(wt, root) {
                rows if rows.is_empty() => bail!("No worktrees found in {}", abbreviate_home(root)),
                rows => Ok(Answer::Rows(rows)),
            }
        }
        ("create", _) => {
            let root = project_root(request)?;
            let branch = request.arg.as_deref().context("No branch to create")?;
            let path = create_worktree(wt, root, branch)?;
            Ok(Answer::Effects(vec![open_project(path)]))
        }
        (contribution, _) => bail!("worktrunk has no “{contribution}”"),
    }
}

fn project_root(request: &Request) -> Result<&Path> {
    let project = request
        .context
        .project
        .as_ref()
        .context("No project is open")?;
    Ok(&project.root)
}

fn open_project(path: PathBuf) -> Effect {
    Effect::OpenProject { path }
}

/// A worktree's branch and path, which Enter opens as a project and ⌘↵ moves the current project to. A folder that isn't a
/// repository has none, and nor does one `wt` fails on.
fn rows(wt: &Wt, root: &Path) -> Vec<Row> {
    let worktrees = worktrees(wt, root).unwrap_or_else(|error| {
        eprintln!("wt list: {error:#}");
        Vec::new()
    });
    worktrees
        .into_iter()
        .map(|worktree| Row {
            label: format!(
                "{}  {}",
                worktree.branch.as_deref().unwrap_or("(detached)"),
                abbreviate_home(&worktree.path)
            ),
            detail: None,
            keywords: Vec::new(),
            data: None,
            alt: Some(Alternative {
                hint: "move this project here".to_owned(),
                enter: Enter::Effects(vec![Effect::MoveProject {
                    path: worktree.path.clone(),
                }]),
            }),
            enter: Enter::Effects(vec![open_project(worktree.path)]),
        })
        .collect()
}

#[derive(Debug, PartialEq)]
struct Worktree {
    branch: Option<String>,
    path: PathBuf,
}

#[derive(Deserialize)]
struct WorktreeList {
    items: Vec<WorktreeItem>,
}

#[derive(Deserialize)]
struct WorktreeItem {
    branch: Option<String>,
    /// Absent for a branch with no worktree.
    worktree: Option<WorktreePath>,
}

#[derive(Deserialize)]
struct WorktreePath {
    path: PathBuf,
}

/// Lists the worktrees of the repository at `root` with `wt list`.
fn worktrees(wt: &Wt, root: &Path) -> Result<Vec<Worktree>> {
    let output = wt.run(root, &["list", "--format=json"])?;
    if !output.status.success() {
        return Ok(Vec::new());
    }
    let list: WorktreeList = first_json(&output.stdout).context("parse wt list")?;
    Ok(list
        .items
        .into_iter()
        .filter_map(|item| {
            Some(Worktree {
                branch: item.branch,
                path: item.worktree?.path,
            })
        })
        .collect())
}

#[derive(Deserialize)]
struct Created {
    path: PathBuf,
}

/// Creates `branch` and its worktree with `wt switch --create` in the repository at `root`, and
/// returns the worktree's path. `wt` runs the project's hooks first, so this can take a while.
fn create_worktree(wt: &Wt, root: &Path, branch: &str) -> Result<PathBuf> {
    let args = ["switch", "--create", "--no-cd", "--format=json", branch];
    let output = wt.run(root, &args)?;
    if !output.status.success() {
        return Err(anyhow!(failure_reason(&output.stderr)));
    }
    let created: Created = first_json(&output.stdout).context("parse wt switch")?;
    Ok(created.path)
}

/// The first JSON value in `output`, which a hook may precede with lines of its own.
fn first_json<T: DeserializeOwned>(output: &[u8]) -> Result<T> {
    let output = String::from_utf8_lossy(output);
    let json = &output[output.find('{').unwrap_or(0)..];
    serde_json::Deserializer::from_str(json)
        .into_iter()
        .next()
        .context("no output")?
        .map_err(Into::into)
}

/// The `✗` line `wt` prints for a refusal, else the last line.
fn failure_reason(stderr: &[u8]) -> String {
    let plain = strip_escapes(&String::from_utf8_lossy(stderr));
    let lines = || plain.lines().map(str::trim).filter(|line| !line.is_empty());
    lines()
        .find(|line| line.starts_with('✗'))
        .or_else(|| lines().next_back())
        .unwrap_or("wt switch failed")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use benches_core::test_support::write_executable;
    use benches_plugin::{Context, Method, PROTOCOL_VERSION, ProjectInfo};

    use super::*;

    /// A stand-in for `wt` that runs `script` after recording its arguments and folder in
    /// `args` beside it.
    fn stub_wt(script: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("wt");
        let record = dir.path().join("args");
        write_executable(
            &wt,
            &format!(
                "#!/bin/sh\n{{ pwd; printf '%s\\n' \"$@\"; }} > '{}'\n{script}\n",
                record.display()
            ),
        );
        (dir, wt)
    }

    fn answer(request: &Request, program: &Path) -> Result<Answer> {
        super::answer(
            request,
            &Wt {
                program,
                cancel: &Cancel::default(),
            },
        )
    }

    fn recorded(dir: &tempfile::TempDir) -> String {
        std::fs::read_to_string(dir.path().join("args")).unwrap()
    }

    fn request(contribution: &str, arg: Option<&str>, subject: Option<Subject>) -> Request {
        Request {
            v: PROTOCOL_VERSION,
            id: 1,
            method: Method::Invoke,
            contribution: contribution.to_owned(),
            arg: arg.map(str::to_owned),
            subject,
            data: None,
            context: Context {
                project: Some(ProjectInfo {
                    root: PathBuf::from("/"),
                    name: "root".to_owned(),
                }),
                ..Context::default()
            },
        }
    }

    const LIST: &str = concat!(
        r#"{"schema":2,"repo":{},"items":["#,
        r#"{"branch":"main","head":{"sha":"a"},"worktree":{"path":"/dev/site","main":true}},"#,
        r#"{"branch":"feature","worktree":{"path":"/dev/site.feature"}},"#,
        r#"{"branch":null,"worktree":{"path":"/dev/site.detached"}},"#,
        r#"{"branch":"remote-only"}]}"#,
    );

    fn labels(answer: Answer) -> Vec<String> {
        let Answer::Rows(rows) = answer else {
            panic!("not rows: {answer:?}");
        };
        rows.into_iter().map(|row| row.label).collect()
    }

    #[test]
    fn list_shows_each_worktree_with_its_branch_and_path() {
        let (dir, wt) = stub_wt(&format!("echo '{LIST}'"));
        let answer = answer(&request("list", None, None), &wt).unwrap();
        let Answer::Rows(rows) = &answer else {
            panic!("not rows: {answer:?}");
        };
        assert_eq!(
            rows[1].enter,
            Enter::Effects(vec![open_project(PathBuf::from("/dev/site.feature"))])
        );
        assert_eq!(
            rows[1].alt.as_ref().map(|alt| &alt.enter),
            Some(&Enter::Effects(vec![Effect::MoveProject {
                path: PathBuf::from("/dev/site.feature")
            }]))
        );
        assert_eq!(
            labels(answer),
            [
                "main  /dev/site",
                "feature  /dev/site.feature",
                "(detached)  /dev/site.detached"
            ]
        );
        assert_eq!(recorded(&dir), "/\nlist\n--format=json\n");
    }

    #[test]
    fn list_on_a_folder_runs_wt_there() {
        let (dir, wt) = stub_wt(&format!("echo '{LIST}'"));
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().canonicalize().unwrap();
        let subject = Subject::Folder {
            path: folder.clone(),
        };
        let answer = answer(&request("list", None, Some(subject)), &wt).unwrap();
        assert_eq!(labels(answer).len(), 3);
        assert!(recorded(&dir).starts_with(&format!("{}\n", folder.display())));
    }

    #[test]
    fn a_folder_that_is_not_a_repository_opens_itself() {
        let (_dir, wt) = stub_wt("echo 'not a repository' >&2; exit 1");
        let subject = Subject::Folder {
            path: PathBuf::from("/"),
        };
        assert_eq!(
            answer(&request("list", None, Some(subject)), &wt).unwrap(),
            Answer::Effects(vec![open_project(PathBuf::from("/"))])
        );
    }

    #[test]
    fn a_project_without_worktrees_says_so() {
        for script in ["exit 1", r#"echo '{"items":[]}'"#, "echo garbage"] {
            let (_dir, wt) = stub_wt(script);
            let error = answer(&request("list", None, None), &wt).unwrap_err();
            assert_eq!(error.to_string(), "No worktrees found in /", "{script}");
        }
    }

    #[test]
    fn creating_a_worktree_runs_wt_switch_create_and_opens_its_path() {
        let (dir, wt) = stub_wt(
            r#"echo 'hook output'; echo '{"action":"created","path":"/dev/site.new-branch"}'"#,
        );
        let answer = answer(&request("create", Some("new-branch"), None), &wt).unwrap();
        assert_eq!(
            answer,
            Answer::Effects(vec![open_project(PathBuf::from("/dev/site.new-branch"))])
        );
        assert_eq!(
            recorded(&dir),
            "/\nswitch\n--create\n--no-cd\n--format=json\nnew-branch\n"
        );
    }

    #[test]
    fn a_refused_worktree_reports_wts_reason() {
        let (_dir, wt) = stub_wt(
            "printf '\\033[31m✗ Branch x already exists\\033[0m\\n↳ run without --create\\n' >&2; exit 1",
        );
        let error = answer(&request("create", Some("x"), None), &wt).unwrap_err();
        assert_eq!(format!("{error:#}"), "✗ Branch x already exists");
        let (_dir, wt) = stub_wt("echo 'first' >&2; echo 'last' >&2; exit 1");
        let error = answer(&request("create", Some("x"), None), &wt).unwrap_err();
        assert_eq!(format!("{error:#}"), "last");
    }

    #[test]
    fn a_missing_wt_is_named_in_the_error() {
        let error = answer(
            &request("create", Some("x"), None),
            Path::new("/no/such/wt"),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("/no/such/wt"), "{error:#}");
    }

    #[test]
    fn the_manifest_passes_the_hosts_checks() {
        let plugins = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let (found, errors) = benches_core::plugins::discover(&[plugins.to_owned()], &[]);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(found.iter().any(|plugin| plugin.name() == "worktrunk"));
    }

    #[test]
    fn a_request_without_a_project_or_for_another_contribution_is_refused() {
        let (_dir, wt) = stub_wt("exit 0");
        let mut without_project = request("list", None, None);
        without_project.context.project = None;
        let error = answer(&without_project, &wt).unwrap_err();
        assert_eq!(error.to_string(), "No project is open");
        let error = answer(&request("remove", None, None), &wt).unwrap_err();
        assert_eq!(error.to_string(), "worktrunk has no “remove”");
    }
}
