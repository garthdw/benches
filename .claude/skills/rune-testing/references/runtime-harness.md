# Unit tests with `Runtime`

No window or GPU is needed.

```rust
let env = Env { system_dark: true, scale: 2.0 };
let mut rt = Runtime::new(State::default(), view, (960.0, 640.0), env);
rt.on_key = Some(|_, _, _| true);   // Runtime::new does not wire the AppSpec hooks
rt.frame(0.0);                      // frame(dt) advances the clock by dt, not to dt
let (x, y) = rt.find("chrome").unwrap();
rt.pointer_down(x, y);
rt.pointer_up(x, y);
rt.frame(1.0 / 60.0);               // input is queued: run a frame before asserting
rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
rt.frame(1.0 / 60.0);
```

`Runtime<S>` is a thin `#[repr(C)]` wrapper over the non-generic `RuntimeCore`. Only `state`, `poll` and `on_key` are documented public fields after it. `App::on_focus`, `on_modifiers`, `on_visibility` and `on_ime` go into `hooks`, filled only by `Runtime::configure(RuntimeConfig)`; since Rune split into crates both are `pub` but `#[doc(hidden)]`, so not API for Benches to lean on. So with `Runtime::new`, `window_focus(false)` and modifier changes through `physical_input` reach no app hook. Benches tests call the hook directly: `runtime.update(|state, tx| on_window_focus(state, false, tx))`, `runtime.update(|state, _| modifiers_changed(state, mods))`, or `on_ime(&mut state, &ime, &mut tx)`. The public `App::headless_runtime(self, size, env)` does apply every hook, but takes its state from the `App`'s `init` and runs `setup`, so `runtime_with` in `src/test_support.rs` doesn't use it: it sets `state.started` (so the first `poll` spawns no shell), wires `poll` and `on_key` and runs the first frame.

What only `App::headless_runtime` adds:

- `setup`'s waker routes through the `AppHandle` queue, and each `frame` first drains `AppHandle::update`/`update_if`/`update_urgent` and wakes. Shared windows from `AppHandle::open_shared_window` are hosted too.
- The main window's `on_close_request`, `on_quit_request(_with_reason)`, `on_close` and `on_quit` (Benches' `windows.rs` hooks), driven by `request_close() -> CloseResponse` and `request_quit(QuitReason) -> QuitResponse`, inspected with `window_closed()`, `quitted()`, `quit_reason()`. On a `Runtime::new` runtime such as `runtime_with`'s these methods exist but run no hook and just accept, so Benches' tests keep calling `on_close_request`/`on_close` directly.
- `App::on_ready` is dropped; `App::headless_runtime_with_on_ready(size, env)` runs it once after the first `frame`, and `AppHandle` updates it sends apply on the next `frame`.

Driving input (points, window space):

- Click by key: `click(key)`, or `try_click(key) -> Result<(), ClickError>` (`NotFound`, `ZeroSize`, `NotVisible`; `#[non_exhaustive]`). It runs `settle_all()` (lands running animations, hover fades included), a 1/60 s frame, moves, presses and releases at the centre of the key's visible part (inside its clips and the viewport, so a row half-scrolled out of a list still gets hit), then another 1/60 s frame. Benches' `test_support::click` does none of the settling or clipping, so keep it where a test watches an animation mid-flight.
- Pointer: `pointer_move, pointer_down, pointer_up, pointer_leave, button_down(x, y, PointerButton), button_up`.
- Wheel: `wheel(x, y, dy)`, or `wheel_event(WheelEvent::new(dx, dy).at(x, y).mods(m).phase(p).precise(true))`.
- Keys: `key, repeat_key, key_up, physical_input(PhysicalInput)`, `physical_key_input(event, key, base)` and `_with_fallback` (Benches' minimize tests). `physical_key_input_with_modifier(event, Option<KeyEvent>, base, Option<Modifier>) -> bool` takes `None` for a bare modifier press or release and a logical override such as `Modifier::AltGraph`; it returns whether a frame is needed. `held_mods()` reads the modifiers held so far. `dead_key(event, PhysicalKeyCode, base, preedit)` queues a macOS Option dead key (`Key::Dead`): key handlers see it first, and the preedit applies only if none claims it.
- Text: `ime(Ime), finish_composition(), paste(text), paste_content(content)`. `finish_composition` is what window deactivation does: an open composition becomes text (see `rune-input`).
- Gestures: `magnify_event, rotate_event, smart_magnify`.
- Window: `window_focus(bool)` reaches `El::on_window_focus` handlers, but not `App::on_focus` (above); `window_focused()` reads it back. `set_window_origin((x, y)) -> bool` moves the window in screen points (`window_origin()` reads it) and queues `El::on_screen_layout` for the next frame (true if any was queued).
- Cheap stepping: `step_headless(dt) -> bool` runs the whole frame pipeline (timers, polls, input, commits, layout, hover) without painting, returning whether anything changed or another frame is wanted (true while a wake is already due, false when only later ones remain).
- State from outside a handler: `update(|state, tx| …)` runs now and the next frame commits it; after mutating `rt.state` directly, or calling an app function such as `poll_page` with a throwaway `Tx`, call `invalidate()`, or the next frame may not re-run the view.
- Clipboard: a test runtime never touches the OS clipboard; a `tx.copy` is left in `rt.copy_request`. `let clipboard = rune::clipboard::memory(); rt.use_clipboard(&clipboard);` makes copies land there (`clipboard.text()`) and answers reads from `clipboard.set_text(…)`.

Inspect with:

- `find(key) -> Option<(f32, f32)>`: element centre in points, `None` once exiting.
- `presented(key) -> Option<([x, y, w, h], opacity)>`: drawn rect as of the last frame, exiting elements included.
- Both take a key or a key path such as `card-2/title`, skipping unkeyed wrappers between the keys.
- `pointer()`, `cursor()`, `pressing()`, `has_focus()`, `has_pending_input()`, `wake_deadline()`. `animating_reasons()` names what kept the last `frame` returning `true` (`"tracks"`, `"scroll"`, …), for a test that never settles.
- `overflow_warnings() -> Vec<OverflowWarning>` (`path`, `kind`: `Escape`, `UnwrappedText` or `UnbreakableWord`, `overflow_pt`, `message`): computed on demand from the committed tree, the same messages `--tree` lists. `default_width_warnings()` separately flags text fields left at the 280 pt default in wide containers.
- `stats.commits`: view re-runs. Unchanged across a `frame` means a paint-only frame. `live_pending()` is true while a live source has an update waiting.
- `file_dialog()` shows the pending `Tx::open_file`/`save_file`/`open_folder` request; `resolve_file_dialog(Some(path))` or `None` (cancel) answers it, and the callback runs on the next frame. Errors if none is open.

`pointer_move` then one `frame` is enough for hover state. `El::hover_delays` elements also need frames past their delay.

Function-pointer hooks can't capture, so count calls with a `static` atomic, as the `app.rs` tests do.
