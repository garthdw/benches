use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use libghostty_vt::color::Rgb;
use libghostty_vt::{Terminal, key, mouse};
use nix::sys::signal::kill;
use nix::unistd::Pid;

use crate::grid::{Metrics, Surface, new_terminal};
use crate::terminal_input::{PointerInput, PointerPhase, WheelInput};

pub fn scrolled_terminal() -> Terminal<'static> {
    let mut terminal = new_terminal(20, 5).unwrap();
    for line in 0..30 {
        terminal.vt_write(format!("line{line}\r\n").as_bytes());
    }
    terminal
}

pub fn fractional_metrics(scale: f32) -> Metrics {
    Metrics {
        cell_width: 9,
        cell_height: 19,
        padding: 12.0 * scale,
        scale,
    }
}

pub const THEME_RED: Rgb = Rgb {
    r: 0xff,
    g: 0,
    b: 0,
};
pub const THEME_BLUE: Rgb = Rgb {
    r: 0,
    g: 0,
    b: 0xff,
};

pub const TEST_SURFACE: Surface = Surface {
    cols: 20,
    rows: 5,
    metrics: Metrics {
        cell_width: 10,
        cell_height: 20,
        padding: 0.0,
        scale: 1.0,
    },
};

pub fn pointer_at(phase: PointerPhase, column: u16, row: u16) -> PointerInput {
    PointerInput {
        phase,
        button: Some(mouse::Button::Left),
        x: f32::from(column) * 10.0 + 5.0,
        y: f32::from(row) * 20.0 + 10.0,
        mods: key::Mods::empty(),
        focuses: false,
    }
}

pub fn wheel_by(dy: f32) -> WheelInput {
    WheelInput {
        dx: 0.0,
        dy,
        x: 5.0,
        y: 10.0,
        mods: key::Mods::empty(),
    }
}

/// Writes an executable script. Another process writes it: a child forked meanwhile by one of
/// this process's threads would hold a write fd until it execs, and Linux refuses to run a file
/// open for writing (ETXTBSY), even under another name.
pub fn write_executable(path: &std::path::Path, contents: &str) {
    let written = std::process::Command::new("/bin/sh")
        .args(["-c", r#"printf '%s' "$1" > "$0" && chmod 755 "$0""#])
        .arg(path)
        .arg(contents)
        .status()
        .unwrap();
    assert!(
        written.success(),
        "{} not written: {written}",
        path.display()
    );
}

/// A plugins folder holding one plugin, `stub`, with `manifest` as its `plugin.toml` and
/// `script` as its `run` executable, a `/bin/sh` script.
pub fn stub_plugin(manifest: &str, script: &str) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let plugin = directory.path().join("stub");
    std::fs::create_dir(&plugin).unwrap();
    std::fs::write(plugin.join("plugin.toml"), manifest).unwrap();
    write_executable(&plugin.join("run"), &format!("#!/bin/sh\n{script}\n"));
    directory
}

/// `program` as found on `PATH`, which on NixOS is the only place a shell such as bash lives.
/// Says so when it's missing, as the caller then skips its checks.
pub fn installed(program: &str) -> Option<PathBuf> {
    let found = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|directory| directory.join(program))
        .find(|path| {
            use std::os::unix::fs::PermissionsExt;
            path.metadata().is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        });
    if found.is_none() {
        eprintln!("skipped: no {program} on PATH");
    }
    found
}

pub fn wait_until<T>(
    timeout: Duration,
    describe: impl Fn() -> String,
    mut found: impl FnMut() -> Option<T>,
) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = found() {
            return value;
        }
        assert!(Instant::now() < deadline, "{}", describe());
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The pid a test command wrote to `file`.
pub fn wait_for_pid(file: &Path) -> i32 {
    wait_until(
        Duration::from_secs(15),
        || format!("no pid in {}", file.display()),
        || std::fs::read_to_string(file).ok()?.trim().parse().ok(),
    )
}

/// Waits for `pid` to be reaped, as a zombie still answers `kill`.
pub fn wait_for_pid_exit(pid: i32, timeout: Duration, what: &str) {
    wait_until(
        timeout,
        || format!("{what} is still running"),
        || kill(Pid::from_raw(pid), None).is_err().then_some(()),
    );
}
