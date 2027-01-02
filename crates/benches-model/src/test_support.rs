//! Helpers for the tests of this crate and the ones above it.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use benches_core::config::Config;
use benches_core::plugins::{self, Plugin};
pub use benches_core::test_support::{installed, wait_for_pid, wait_for_pid_exit, wait_until};
use rune::{Chord, ChordKey, ChordMod, Key, KeyEvent, KeyPlatform, Mods, Runtime, Waker};

use crate::keymap::Command;
use crate::workspace::{Project, Workspace};

/// Defaults that start neither the developer's own shell nor its rc files, and don't wait long for
/// stale progress to drop.
pub fn test_config() -> Config {
    Config {
        shell: PathBuf::from("/bin/sh"),
        progress_timeout: Duration::from_secs(1),
        ..Config::default()
    }
}

pub fn click<S>(runtime: &mut Runtime<S>, key: &str) {
    let (x, y) = runtime.find(key).unwrap_or_else(|| panic!("no {key}"));
    runtime.pointer_down(x, y);
    runtime.pointer_up(x, y);
    runtime.frame(1.0 / 60.0);
}

pub fn settle<S>(runtime: &mut Runtime<S>) {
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
pub fn command() -> Mods {
    let mac = KeyPlatform::current() == KeyPlatform::Mac;
    held(!mac, false, false, mac)
}

/// The key event a US keyboard sends for `chord` here: `mod+shift+]` is ⌘ with "}" on macOS, and
/// `alt+2` is Alt with the text "2" on Linux, as Rune only makes a `Command` key under `cmd`.
pub fn chord_event(chord: &str) -> KeyEvent {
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

/// The key event for `command`'s shortcut on this platform.
pub fn command_event(config: &Config, command: Command) -> KeyEvent {
    chord_event(&command.chord(config).unwrap().to_string())
}

pub fn counting_waker() -> (Waker, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let waker: Waker = {
        let count = count.clone();
        Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
        })
    };
    (waker, count)
}

/// `benches_core::test_support::stub_plugin`, loaded from the folder that holds it.
pub fn load_stub(manifest: &str, script: &str) -> (tempfile::TempDir, Vec<Plugin>) {
    let directory = benches_core::test_support::stub_plugin(manifest, script);
    let (plugins, errors) = plugins::discover(&[directory.path().to_owned()], &[]);
    assert!(errors.is_empty(), "{errors:?}");
    (directory, plugins)
}

/// Stands in for the login shell, so no real `wt` runs. It records its arguments and runs `body`.
pub fn stub_shell(body: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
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

pub fn one_project() -> Workspace {
    let mut workspace = Workspace::default();
    workspace.add_project(Project::new("/dev/benches".into(), Vec::new()));
    workspace
}
