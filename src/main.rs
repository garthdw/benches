mod actions;
mod app;
mod cli;
mod commands;
mod docking;
mod drag;
mod find;
mod input;
mod palette;
mod palette_state;
mod panel;
mod plugins;
mod scenes;
mod secure_input;
mod state;
#[cfg(test)]
mod test_support;
mod view;
mod windows;

use std::io::Write;
use std::path::Path;

use anyhow::Context;
use app::window_app;
use benches_core::{LogErr, config};
use benches_model::config::load_config;
use benches_model::fleet::{Fleet, MAIN_WINDOW};
use benches_render::TerminalCompositor;
use state::WINDOW_SIZE;

/// Linux desktops find a window's icon through the desktop entry with this name, which
/// `scripts/install-linux` installs.
const APP_ID: &str = "dev.dewet.benches";

const HELP: &str = "\
Benches, a workspace where each project is a group of terminals

Usage: benches [--window-size WIDTHxHEIGHT]
       benches COMMAND

Without a command, benches opens the app.

Commands:
  config init       Write config.toml, with every setting commented out, and its schema
  config migrate    Refresh the schema of an existing config.toml
  config schema     Print the JSON schema of config.toml
  plugin schema     Print the JSON schema of a plugin's plugin.toml
  plugin invoke NAME CONTRIBUTION
                    Send a plugin one request, and print its answer
      --arg TEXT        The request's argument
      --query TEXT      Send a query request with this text
      --project DIR     The project folder, instead of the current folder
      --subject DIR     The folder that a row action acts on

Options:
  --window-size WIDTHxHEIGHT
                    The first window's size in points, such as 1600x1000
  -h, --help        Print this help
  -V, --version     Print the version

Documentation: https://docs.dewet.dev/benches/
";

/// Whether a flag with one of `names` is among `args`, other than as the value of an option.
fn has_flag(args: &[String], names: &[&str]) -> bool {
    let mut previous = "";
    args.iter().any(|arg| {
        let is_value = previous.starts_with("--");
        previous = arg;
        !is_value && names.contains(&arg.as_str())
    })
}

/// macOS reports the path the app was started by, so through a symlink, such as Homebrew's, both
/// Benches and Rune would look for the app bundle around the symlink. Starting again from the
/// symlink's target finds it.
fn leave_symlink() -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt;

    let exe = std::env::current_exe().context("find the app's executable")?;
    if !exe.is_symlink() {
        return Ok(());
    }
    let target = exe
        .canonicalize()
        .with_context(|| format!("follow {}", exe.display()))?;
    let error = std::process::Command::new(&target)
        .args(std::env::args_os().skip(1))
        .exec();
    Err(error).with_context(|| format!("start {}", target.display()))
}

/// An app launched from Finder or a desktop launcher has its stderr discarded or buried in the
/// system log, so send it to a file instead.
fn log_to_file_without_terminal() -> anyhow::Result<()> {
    use std::os::fd::AsRawFd;

    if !benches_platform::launched_without_terminal() {
        return Ok(());
    }
    let path = benches_platform::dirs::log_file(&|name| std::env::var_os(name))
        .context("HOME is unset")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    // SAFETY: both descriptors are open; dup2 leaves `file` free to close afterwards.
    if unsafe { libc::dup2(file.as_raw_fd(), libc::STDERR_FILENO) } < 0 {
        return Err(std::io::Error::last_os_error()).context("redirect stderr");
    }
    let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    eprintln!(
        "benches {} started at unix time {}, pid {}",
        env!("CARGO_PKG_VERSION"),
        started.as_secs(),
        std::process::id()
    );
    Ok(())
}

/// How long the UI thread may be blocked before the log says where. Long enough that slow frames
/// stay out of it, and short enough to catch a freeze that people notice.
const STALL_THRESHOLD: std::time::Duration = std::time::Duration::from_millis(500);

/// Logs the crashes of earlier runs, such as one in libghostty or a GPU driver, which end the app
/// before it can log anything itself.
fn log_crashes(dir: &Path) {
    for report in rune::take_crash_reports_in(dir) {
        eprint!("benches: an earlier run ended in a {}", report.details());
    }
}

fn exit_on_error<T>(result: anyhow::Result<T>) -> T {
    result.unwrap_or_else(|error| {
        eprintln!("benches: {error:#}");
        std::process::exit(1);
    })
}

/// The main window's size in points: `--window-size WIDTHxHEIGHT`, or the default.
fn window_size(args: &[String]) -> anyhow::Result<(f32, f32)> {
    let Some(flag) = args.iter().position(|arg| arg == "--window-size") else {
        return Ok(WINDOW_SIZE);
    };
    let value = args
        .get(flag + 1)
        .context("--window-size needs WIDTHxHEIGHT, in points")?;
    let points = |text: &str| text.parse::<f32>().ok().filter(|points| *points >= 1.0);
    value
        .split_once('x')
        .and_then(|(width, height)| Some((points(width)?, points(height)?)))
        .with_context(|| format!("--window-size {value}: expected WIDTHxHEIGHT, in points"))
}

fn main() {
    leave_symlink().log_err("leave symlink");
    let args: Vec<String> = std::env::args().skip(1).collect();
    if has_flag(&args, &["-h", "--help"]) {
        exit_on_error(
            std::io::stdout()
                .write_all(HELP.as_bytes())
                .context("print help"),
        );
        // Builds with Rune's headless flags print those too, and exit here.
        rune::extra_args();
        return;
    }
    if has_flag(&args, &["-V", "--version"]) {
        exit_on_error(
            writeln!(std::io::stdout(), "benches {}", env!("CARGO_PKG_VERSION"))
                .context("print version"),
        );
        return;
    }
    rune::set_app_id(APP_ID);
    #[cfg(debug_assertions)]
    if args.first().is_some_and(|name| name == "settings") {
        benches_settings::settings_app(
            config::Paths::from_env(),
            state::default_config(),
            Fleet::default(),
            MAIN_WINDOW,
        )
        .run();
        return;
    }
    let command = match args.split_first() {
        Some((name, args)) if name == "config" => Some(
            config::Paths::from_env()
                .context("HOME is not set")
                .and_then(|paths| cli::config_command(args, &paths, &mut std::io::stdout())),
        ),
        Some((name, args)) if name == "plugin" => Some(cli::plugin_command(
            args,
            config::Paths::from_env().as_ref(),
            &mut std::io::stdout(),
        )),
        _ => None,
    };
    if let Some(result) = command {
        exit_on_error(result);
        return;
    }
    let size = exit_on_error(window_size(&args));
    log_to_file_without_terminal().log_err("log file");
    // A debug build would take the installed app's reports.
    let crash_dir = (!cfg!(debug_assertions))
        .then(|| benches_platform::dirs::crash_dir(&|name| std::env::var_os(name)))
        .flatten();
    if let Some(dir) = &crash_dir {
        log_crashes(dir);
    }
    let fleet = Fleet::default();
    let paths = config::Paths::from_env();
    let launch = load_config(paths.as_ref(), state::default_config());
    let config = launch.0.clone();
    let compositor = TerminalCompositor::prewarmed(&config.font);
    let mut app = window_app(
        &fleet,
        MAIN_WINDOW,
        size,
        &config,
        compositor,
        move |state| {
            state.paths = paths;
            windows::start_config(state, launch);
        },
    );
    app = app
        .stall_watchdog(STALL_THRESHOLD)
        .on_stall(|report| eprint!("benches: UI {}", report.details()));
    if let Some(dir) = crash_dir {
        app = app.capture_crashes(dir);
    }
    let handle = app.handle();
    benches_platform::notify::start(move |session| match session {
        Some(session) => handle.update(move |state, _| state.fleet.windows.reveal(session)),
        None => handle.open(),
    });
    benches_platform::repeat_held_keys();
    app.run();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(args: &[&str]) -> anyhow::Result<(f32, f32)> {
        window_size(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn window_size_defaults_without_the_flag() {
        assert_eq!(size(&["--snap", "out.png"]).ok(), Some(WINDOW_SIZE));
    }

    #[test]
    fn window_size_reads_width_and_height_in_points() {
        assert_eq!(
            size(&["--window-size", "1200x800"]).ok(),
            Some((1200.0, 800.0))
        );
    }

    #[test]
    fn window_size_rejects_a_missing_or_malformed_value() {
        for args in [
            &["--window-size"][..],
            &["--window-size", "1200"],
            &["--window-size", "0x800"],
            &["--window-size", "wide x tall"],
        ] {
            assert!(size(args).is_err(), "{args:?}");
        }
    }
}
