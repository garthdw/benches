//! The `config` and `plugin` CLI subcommands, run before the app starts.

use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use benches_core::config::{self, Paths};
use benches_core::plugins;
use benches_core::process::Cancel;
use benches_model::config::load_config;
use benches_model::contributions::{fill_in, find_plugins, plugin_dirs};
use benches_model::workspace::Project;
use benches_plugin::{Context, Manifest, Method, ProjectInfo, Request, Subject};

use crate::state::default_config;

const PLUGIN_USAGE: &str = "usage: benches plugin schema
       benches plugin invoke NAME CONTRIBUTION [--arg TEXT] [--query TEXT] [--project DIR]
           [--subject DIR]";

/// `benches config init|migrate|schema`.
pub(crate) fn config_command(args: &[String], paths: &Paths, out: &mut impl Write) -> Result<()> {
    match args {
        [name] if name == "init" => config::init(paths),
        [name] if name == "migrate" => config::migrate(paths),
        [name] if name == "schema" => write!(out, "{}", config::schema()).context("print schema"),
        _ => bail!("usage: benches config init|migrate|schema"),
    }
}

/// `benches plugin schema|invoke`.
pub(crate) fn plugin_command(
    args: &[String],
    paths: Option<&Paths>,
    out: &mut impl Write,
) -> Result<()> {
    match args {
        [name] if name == "schema" => {
            write!(out, "{}", benches_plugin::schema()).context("print schema")
        }
        [name, args @ ..] if name == "invoke" => {
            invoke_from_cli(args, paths.context("HOME is not set")?, out)
        }
        _ => bail!(PLUGIN_USAGE),
    }
}

/// Sends a plugin one request from the project in `--project`, else the current folder, finding
/// and running it as the app does, and prints its answer.
fn invoke_from_cli(args: &[String], paths: &Paths, out: &mut impl Write) -> Result<()> {
    let [name, contribution, flags @ ..] = args else {
        bail!(PLUGIN_USAGE)
    };
    let (mut arg, mut query, mut project, mut subject) = (None, None, None, None);
    for pair in flags.chunks(2) {
        let [flag, value] = pair else {
            bail!(PLUGIN_USAGE)
        };
        let slot = match flag.as_str() {
            "--arg" => &mut arg,
            "--query" => &mut query,
            "--project" => &mut project,
            "--subject" => &mut subject,
            _ => bail!(PLUGIN_USAGE),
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

    let (config, error) = load_config(Some(paths), default_config());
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use benches_plugin::{Answer, Response};

    use super::*;
    use crate::plugins::tests::{MANIFEST, SCRIPT};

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
    fn run_plugin(paths: &Paths, args: &[&str]) -> (Result<()>, String) {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let mut out = Vec::new();
        let result = plugin_command(&args, Some(paths), &mut out);
        (result, String::from_utf8(out).unwrap())
    }

    fn user_request(paths: &Paths) -> Request {
        let request = std::fs::read_to_string(paths.plugins().join("stub/request.json")).unwrap();
        serde_json::from_str(&request).unwrap()
    }

    #[test]
    fn config_command_dispatches_schema_and_rejects_bad_usage() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        let mut out = Vec::new();
        config_command(&["schema".to_owned()], &paths, &mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), config::schema());
        let error = config_command(&["bogus".to_owned()], &paths, &mut Vec::new()).unwrap_err();
        assert!(format!("{error:#}").starts_with("usage: "), "{error:#}");
    }

    #[test]
    fn plugin_invoke_prints_the_answer_to_a_request_from_the_project() {
        let (_root, paths) = user_plugin(MANIFEST, SCRIPT);
        let project = tempfile::tempdir().unwrap();
        let project_dir = project.path().to_str().unwrap();
        let (result, out) = run_plugin(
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

        let (result, out) = run_plugin(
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
        let (result, out) = run_plugin(&paths, &["invoke", "stub", "fail"]);
        result.unwrap();
        assert!(out.contains("\"error\": \"✗ no such thing\""), "{out}");
    }

    #[test]
    fn plugin_invoke_sends_a_folder_subject() {
        let (_root, paths) = user_plugin(MANIFEST, SCRIPT);
        let folder = tempfile::tempdir().unwrap();
        let folder_path = folder.path().to_str().unwrap();
        let (result, _) = run_plugin(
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
        let (result, _) = run_plugin(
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
        let (result, out) = run_plugin(&paths, &["invoke", "stub", "slow"]);
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("took longer than 300ms"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(15));
        assert!(out.is_empty(), "{out}");
    }

    #[test]
    fn plugin_invoke_says_why_it_found_no_plugin_to_run() {
        let (root, paths) = user_plugin(MANIFEST, SCRIPT);
        let error = |args: &[&str]| format!("{:#}", run_plugin(&paths, args).0.unwrap_err());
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
        let (result, out) = run_plugin(&paths, &["invoke", "stub", "run", "--arg", "test"]);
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
        let error = run_plugin(&paths, &["invoke", "stub", "list"])
            .0
            .unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains("benches-no-such-command"), "{error}");
    }
}
