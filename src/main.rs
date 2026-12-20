mod app;
mod drag;
mod find;
mod input;
mod jump;
mod keymap;
mod palette;
mod panel;
mod plugins;
mod render;
mod reorder;
mod scenes;
mod secure_input;
mod session;
mod split;
#[cfg(test)]
mod test_support;
mod view;
mod windows;
mod workspace;

use anyhow::Context;
use app::window_app;
use benches_core::{LogErr, config};
use windows::{Fleet, MAIN_WINDOW};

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

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match args.split_first() {
        Some((name, args)) if name == "config" => Some(
            config::Paths::from_env()
                .context("HOME is not set")
                .and_then(|paths| config::command(args, &paths, &mut std::io::stdout())),
        ),
        Some((name, args)) if name == "plugin" => Some(plugins::cli_command(
            args,
            config::Paths::from_env().as_ref(),
            &mut std::io::stdout(),
        )),
        _ => None,
    };
    if let Some(result) = command {
        if let Err(error) = result {
            eprintln!("benches: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    log_to_file_without_terminal().log_err("log file");
    let fleet = Fleet::default();
    let paths = config::Paths::from_env();
    let launch = windows::load_config(paths.as_ref());
    let transparent = launch.0.background_opacity < 1.0;
    let app = window_app(&fleet, MAIN_WINDOW, transparent, move |state| {
        state.paths = paths;
        windows::start_config(state, launch);
    });
    let handle = app.handle();
    benches_platform::notify::start(move |session| match session {
        Some(session) => handle.update(move |state, _| state.fleet.reveal(session)),
        None => handle.open(),
    });
    app.run();
}
