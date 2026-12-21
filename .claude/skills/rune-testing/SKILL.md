---
name: rune-testing
description: Testing and verifying Rune apps in Benches - the headless Runtime harness, --snap/--tree/--script/--chrome flags, named scenes, --window-script replays in a real window, and what headless runs cannot prove. Use when writing UI tests or checking a rendering or input change, instead of reading the Rune source.
---

# Testing Rune apps

Verified against Rune rev `37278d5`. If the pin has moved, check anything you rely on.

## Benches specifics

- Rendering is checked by adding a scene that builds `Session::fixture(Grid::from_vt(bytes, cols, rows))`, then `--snap` and viewing the PNG. Fixture sessions have no process, and input goes nowhere.
- Real-process behaviour is tested through `Session::spawn` with a polling `wait_for_line`.
- App tests build their runtime with `src/test_support.rs`: `runtime_with`, `workspace_runtime`, `palette_runtime`, `press`, `press_command`, `click`, `hover`, `settle`, `frame_until`, `stub_shell`. Its `click(runtime, key)` is not Rune's `Runtime::click`, which also lands animations first ([references/runtime-harness.md](references/runtime-harness.md)). Core's `test_support` (feature `test-support`) is terminal-level (`scrolled_terminal`, `pointer_at`, `wheel_by`, `wait_until`) and has no `Runtime`.
- Benches must keep Rune's `text-edit` feature: it registers the edit hook, and without it every `text_input` test panics with `single_line_scroll dispatched without edit hook registered`.
- Write snapshots to the session scratchpad, not the repo.
- Text-field carets (the palette and find `text_input`s) blink only in a real window; test runtimes and headless runs draw them solid, so snapshots stay deterministic. A unit test can opt in with `rt.set_system_caret_blink(Some((on, off)))`. Benches' own terminal caret (`state.caret`) is unaffected.
- Rune's `[profile.test] opt-level = 2` (rustc 1.99.1 on aarch64 miscompiles a derived `PartialEq` at opt-level 1) doesn't reach Benches: profiles apply only from the root manifest. If you ever raise Benches' test opt-level, skip 1.
- `rune check --pins-only` (from `crates/rune-cli`) compares the Rune git pins, `[patch.crates-io]` and `Cargo.lock` against the patch list compiled in from its own checkout, so run it from the pinned one (`cargo run -p rune-cli -- check --pins-only --manifest-path …/benches/Cargo.toml` in the `~/.cargo/git/checkouts/rune-*/<short rev>` checkout, with `CARGO_TARGET_DIR` in the scratchpad). It reports patches that are missing and ones Rune doesn't make. At `37278d5` Rune's root manifest has no `[patch.crates-io]` (wgpu, wgpu-hal and naga are retired), so Benches has none either. `rune pins check` is an alias.

## What headless cannot prove

Say so explicitly when a change depends on any of these:

- Native menu key equivalents, and whether ⌘C or ⌘V reach `on_key`.
- Real IME behaviour: the AppKit backend's `interpretKeyEvents` (`crates/rune-window/src/macos/view_ime.rs`; Rune no longer uses winit on any desktop), dead keys, candidate window placement.
- OS clipboard round trips (headless runs never touch the OS clipboard; a test can opt into `rune::clipboard::memory()`, and a script's `clipboard` step seeds an in-memory one).
- Live resize feel, trackpad momentum, display-link pacing.
- Wall-clock timing against a real PTY, since headless time is virtual.

For these, run the real app and state what was and wasn't checked.

`--window-script` replays script input in a real window on the wall clock, so it can exercise real PTY timing and frame pacing; at `3b71da0` it replayed `type`, `key`, `ime` preedit and commit, ⌘T and `wheel` on the AppKit backend (not rechecked live at `37278d5`; the events it refuses are unchanged). It injects events where the system's would arrive, so it proves nothing about menu key equivalents, IME, the OS clipboard or the system pointer path. A real window reads the real config and saved layout, and restores projects whose tabs may run `claude`: isolate it (see [references/headless-cli.md](references/headless-cli.md)). `RUNE_DISABLE_A11Y=1` (also `true`, `on`, `yes`) skips the OS accessibility adapters in real windows, so assistive tools can't latch accessibility on; `Runtime::accessibility_tree` still reports the tree.

An unfocused window goes cold and draws whole frames, re-arming partial damage only while partial frames keep arriving within 250 ms of each other (`UNFOCUSED_ACTIVE_PARTIAL_MAX_INTERVAL`, at least 4 Hz); slower redraws such as a caret blink stay whole. A script's `{"focus": true}` reaches the app's hooks but not the renderer, so a window opened with `RUNE_OPEN_INACTIVE=1` and never really focused follows the unfocused rules: don't take partial-redraw measurements there as a focused window's.

## References

| Task | Reference |
|---|---|
| Unit tests: `Runtime::new`, driving pointer, wheel, key and IME input, inspecting elements | [references/runtime-harness.md](references/runtime-harness.md) |
| `--snap`, `--scene`, `--chrome`, `--tree`, frame dumps, `--script` event forms, `--window-script` and `--inspect-socket` | [references/headless-cli.md](references/headless-cli.md) |

## File map (under `crates/`)

`rune` is now a facade: the runtime lives in `rune-runtime`, app and window hosting in `rune-host`, and the headless CLI tooling in `rune-devtools` (re-exported as `rune::tooling`). Rune's `headless` feature (snapshots, the stepper) is implied by `devtools`, and `tooling` implies `devtools`, `headless` and `uber-shaders`. `frame-profile` (`RUNE_FRAME_LOG`) no longer implies `tooling`: a release or perf build that also needs the headless flags enables `tooling` too.

| Topic | Path |
|---|---|
| Flags | `rune-host/src/app/flags.rs` (the table and `dev_tooling_enabled`), `rune-devtools/src/tooling/args.rs` (parsing), `rune-host/src/app/tooling_hooks.rs` (which combine) |
| Headless run | `rune-devtools/src/tooling/headless.rs`, `headless/{app,frame}.rs`, `headless/frame/settle.rs` (`--settle`), `headless/windows/target.rs` (`--window` script targeting) |
| Script parsing | `rune-devtools/src/tooling/script.rs`, `script/payloads.rs` (`paste`, `clipboard`), `key_names.rs` (names from `rune-el/src/input/key_table.rs`) |
| Script replay | `rune-devtools/src/tooling/events.rs` (`script_point`, `script_input`), `rune-devtools/src/tooling/window_hooks.rs` and `rune-host/src/window/host/window_script.rs` (`--window-script`) |
| Inspect socket | `rune-devtools/src/tooling/inspect_socket.rs`, `inspect_socket/protocol.rs`, `headless/inspect/`, `rune-host/src/window/host/inspect.rs`; client in `rune-cli/src/inspect/` |
| Public `Runtime` methods | `rune-runtime/src/runtime/api/*.rs`, `rune-runtime/src/runtime/input/api.rs`, forwarding to the non-generic `RuntimeCore`; `click`'s target point in `runtime/elements/queries.rs`; overflow checks in `runtime/elements/overflow.rs` |
| App hooks on a runtime | `rune-runtime/src/runtime/driver.rs` (`RuntimeHooks`), `rune-runtime/src/runtime/api/config.rs` (`Runtime::configure`), `rune-host/src/app/headless.rs` (`App::headless_runtime`, `headless_runtime_with_on_ready`), `rune-host/src/app/shared_runtime/headless.rs` (`AppHandle` queue, shared windows), `shared_runtime/headless_lifecycle.rs` (`request_close`, `request_quit`, `on_ready`), `rune-host/src/app/settle.rs` (`App::settle_ready`) |
| Scene helpers | `rune-runtime/src/runtime/frame/scene_setup.rs` (`scene_hover`, `scene_focus`), `rune-host/src/window/spec/shared.rs` (`scene_window`) |
| Runtime input | `rune-runtime/src/runtime/input/{keys,gesture,physical}.rs`, `runtime/input/pointer/{cursor,drag,press,wheel}.rs` |
| Example tests, public API | `rune/tests/integration/*.rs` (one `integration` binary), e.g. `hover_delays.rs`, `selection_copy_breaks.rs` |
| Example tests, in-crate | `rune/src/runtime/tests/app_ime.rs`, `rune/src/runtime/tests/input_clipboard.rs`; they set `rt.hooks`, which is `#[doc(hidden)]` and not for Benches |

`crates/rune-headless` holds unstyled widget primitives, not the headless test tooling. Its `rune_headless::split` holds and fails `#[rune::split]` points on the virtual clock; Benches has none.
