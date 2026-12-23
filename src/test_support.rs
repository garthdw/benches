use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use benches_core::config::Config;
use benches_core::plugins::{self, Plugin};
pub(crate) use benches_core::test_support::{wait_for_pid, wait_for_pid_exit, wait_until};
use rune::{Chord, ChordKey, ChordMod, Env, Key, KeyEvent, KeyPlatform, Mods, Runtime, Waker};

use crate::app::{State, on_key, poll};
use crate::keymap::Command;
use crate::scenes::{show_crowded_scene, show_workspace_scene};
use crate::view::view;
use crate::windows::{Fleet, WindowId};
use crate::workspace::{Project, Workspace};

// `started` keeps the first poll from spawning a real shell.
pub(crate) fn runtime_with(state: State) -> Runtime<State> {
    runtime_sized(state, (960.0, 640.0))
}

pub(crate) fn runtime_sized(mut state: State, size: (f32, f32)) -> Runtime<State> {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    state.started = true;
    let mut runtime = Runtime::new(state, view, size, env);
    runtime.poll = Some(poll);
    runtime.on_key = Some(on_key);
    // As a window opened in front, so a click isn't taken for the one that brings it forward.
    runtime.window_focus(true);
    runtime.frame(0.0);
    runtime
}

pub(crate) fn workspace_state() -> State {
    let mut state = State::default();
    show_workspace_scene(&mut state);
    state
}

pub(crate) fn workspace_runtime() -> Runtime<State> {
    runtime_with(workspace_state())
}

pub(crate) fn crowded_runtime(size: (f32, f32)) -> Runtime<State> {
    let mut state = State::default();
    show_crowded_scene(&mut state);
    let mut runtime = runtime_sized(state, size);
    settle(&mut runtime);
    runtime
}

pub(crate) fn palette_runtime() -> Runtime<State> {
    let mut runtime = workspace_runtime();
    press_command(&mut runtime, Command::Palette);
    runtime.frame(2.0 / 60.0);
    runtime
}

pub(crate) fn press(runtime: &mut Runtime<State>, key: Key, mods: Mods) {
    runtime.key(KeyEvent { key, mods });
    runtime.frame(1.0 / 60.0);
}

pub(crate) fn click<S>(runtime: &mut Runtime<S>, key: &str) {
    let (x, y) = runtime.find(key).unwrap_or_else(|| panic!("no {key}"));
    runtime.pointer_down(x, y);
    runtime.pointer_up(x, y);
    runtime.frame(1.0 / 60.0);
}

pub(crate) fn click_outside_palette(runtime: &mut Runtime<State>) {
    runtime.pointer_down(4.0, 600.0);
    runtime.pointer_up(4.0, 600.0);
    runtime.frame(3.0 / 60.0);
    runtime.frame(4.0 / 60.0);
}

pub(crate) fn drag_item(runtime: &mut Runtime<State>, key: &str, to: (f32, f32)) {
    let (x, y) = runtime.find(key).unwrap();
    runtime.pointer_down(x, y);
    runtime.pointer_move((x + to.0) / 2.0, (y + to.1) / 2.0);
    runtime.pointer_move(to.0, to.1);
    runtime.pointer_up(to.0, to.1);
    runtime.frame(2.0 / 60.0);
}

pub(crate) fn hover(runtime: &mut Runtime<State>, key: &str) {
    let (x, y) = runtime.find(key).unwrap();
    runtime.pointer_move(x, y);
    runtime.frame(1.0 / 60.0);
}

pub(crate) fn settle<S>(runtime: &mut Runtime<S>) {
    for frame in 2..120 {
        runtime.frame(frame as f64 / 60.0);
    }
}

/// The modifiers the keyboard reports for these keys here: Rune sets `cmd` with ⌘ on macOS and
/// with Ctrl elsewhere.
fn held(ctrl: bool, alt: bool, shift: bool, logo: bool) -> Mods {
    let cmd = if KeyPlatform::current() == KeyPlatform::Mac {
        logo
    } else {
        ctrl
    };
    Mods {
        shift,
        cmd,
        alt,
        ctrl,
        logo,
    }
}

/// The primary modifier held alone: ⌘ on macOS, Ctrl elsewhere.
pub(crate) fn command() -> Mods {
    let mac = KeyPlatform::current() == KeyPlatform::Mac;
    held(!mac, false, false, mac)
}

/// The key event a US keyboard sends for `chord` here: `mod+shift+]` is ⌘ with "}" on macOS, and
/// `alt+2` is Alt with the text "2" on Linux, as Rune only makes a `Command` key under `cmd`.
pub(crate) fn chord_event(chord: &str) -> KeyEvent {
    let chord = Chord::parse(chord).unwrap();
    let platform = KeyPlatform::current();
    let has = |modifier| chord.mods_on(platform).contains(&modifier);
    let primary = has(ChordMod::Primary);
    let mac = platform == KeyPlatform::Mac;
    let mods = held(
        has(ChordMod::Ctrl) || (primary && !mac),
        has(ChordMod::Alt),
        has(ChordMod::Shift),
        has(ChordMod::Super) || (primary && mac),
    );
    let key = match chord.key() {
        ChordKey::Char(character) => {
            let typed = if mods.shift {
                us_shifted(character)
            } else {
                character
            };
            if mods.cmd {
                Key::Command(typed.to_ascii_lowercase())
            } else {
                Key::Text(typed.to_string())
            }
        }
        ChordKey::Enter => Key::Enter,
        ChordKey::Up => Key::Up,
        ChordKey::Down => Key::Down,
        ChordKey::PageUp => Key::PageUp,
        ChordKey::PageDown => Key::PageDown,
        ChordKey::Home => Key::Home,
        ChordKey::End => Key::End,
        key => panic!("no test key for {key:?}"),
    };
    KeyEvent { key, mods }
}

/// The character Shift and `character` type on a US layout.
fn us_shifted(character: char) -> char {
    let (plain, shifted) = ("`1234567890-=[]\\;',./", "~!@#$%^&*()_+{}|:\"<>?");
    plain
        .chars()
        .zip(shifted.chars())
        .find(|&(key, _)| key == character)
        .map_or(character.to_ascii_uppercase(), |(_, typed)| typed)
}

pub(crate) fn press_chord(runtime: &mut Runtime<State>, chord: &str) {
    runtime.key(chord_event(chord));
    runtime.frame(1.0 / 60.0);
}

/// Presses `command`'s shortcut on this platform.
pub(crate) fn press_command(runtime: &mut Runtime<State>, command: Command) {
    let event = command_event(&runtime.state.config, command);
    runtime.key(event);
    runtime.frame(1.0 / 60.0);
}

/// The key event for `command`'s shortcut on this platform.
pub(crate) fn command_event(config: &Config, command: Command) -> KeyEvent {
    chord_event(&command.chord(config).unwrap().to_string())
}

pub(crate) fn counting_waker() -> (Waker, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let waker: Waker = {
        let count = count.clone();
        Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
        })
    };
    (waker, count)
}

pub(crate) fn second_window(fleet: &Fleet, window: WindowId) -> Runtime<State> {
    let state = State {
        fleet: fleet.clone(),
        window,
        ..State::default()
    };
    state.fleet.register(window, Arc::new(|| {}));
    runtime_with(state)
}

/// `benches_core::test_support::stub_plugin`, loaded from the folder that holds it.
pub(crate) fn load_stub(manifest: &str, script: &str) -> (tempfile::TempDir, Vec<Plugin>) {
    let directory = benches_core::test_support::stub_plugin(manifest, script);
    let (plugins, errors) = plugins::discover(&[directory.path().to_owned()], &[]);
    assert!(errors.is_empty(), "{errors:?}");
    (directory, plugins)
}

/// Stands in for the login shell, so no real `wt` runs. It records its arguments and runs `body`.
pub(crate) fn stub_shell(body: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let record = directory.path().join("args");
    let shell = directory.path().join("stub-shell");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\n{body}\n",
        record.display()
    );
    benches_core::test_support::write_executable(&shell, &script);
    (directory, shell, record)
}

/// `program` as found on `PATH`, which on NixOS is the only place a shell such as bash lives.
/// Says so when it's missing, as the caller then skips its checks.
pub(crate) fn installed(program: &str) -> Option<PathBuf> {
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

/// Runs frames until `done`, so polls pick up what live sessions do, and returns the last
/// frame's number for a test that runs more after it.
pub(crate) fn frame_until(
    runtime: &mut Runtime<State>,
    waiting_for: &str,
    done: impl Fn(&Runtime<State>) -> bool,
) -> f64 {
    let mut frame = 1.0;
    wait_until(
        Duration::from_secs(15),
        || format!("timed out waiting for {waiting_for}"),
        || {
            if done(runtime) {
                return Some(frame);
            }
            frame += 1.0;
            runtime.frame(frame / 60.0);
            None
        },
    )
}

pub(crate) fn one_project() -> Workspace {
    let mut workspace = Workspace::default();
    workspace.add_project(Project::new("/dev/benches".into(), Vec::new()));
    workspace
}
