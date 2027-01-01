use std::sync::Arc;
use std::time::Duration;

use benches_model::fleet::{Fleet, WindowId};
use benches_model::keymap::Command;
use benches_model::state::State;
pub(crate) use benches_model::test_support::*;
use rune::{Env, Key, KeyEvent, Mods, Runtime};

use crate::app::{on_key, poll};
use crate::scenes::{show_crowded_scene, show_workspace_scene};
use crate::view::view;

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

pub(crate) fn second_window(fleet: &Fleet, window: WindowId) -> Runtime<State> {
    let state = State {
        fleet: fleet.clone(),
        window,
        ..State::default()
    };
    state.fleet.windows.register(window, Arc::new(|| {}));
    runtime_with(state)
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
