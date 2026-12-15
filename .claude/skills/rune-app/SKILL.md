---
name: rune-app
description: Rune app structure as used by Benches - AppSpec, App hooks, the view/poll loop, Waker, Tx, timers, layout builders. Use when changing main.rs, State, the view, poll, or wiring background threads into the UI, instead of reading the Rune source.
---

# Rune app structure

Verified against Rune rev `3b71da0` (the pin in `Cargo.toml`). If the pin has moved, check anything you rely on.
Source, when this isn't enough: `~/.cargo/git/checkouts/rune-c9b805e9ed8a3730/3b71da0/crates/rune`. Use the file map at the end. Many builders are macro-generated, so `rg 'fn on_focus'` can miss one: search `docs/api-index.md` at the checkout's root, which lists every public `El`, `Cx`, `Tx`, `App` and `AppSpec` method with its source line.

## The loop

- `view(&S, &mut Cx<S>) -> El` is pure. It re-runs after a handler or `poll` reports a change.
- `poll(&mut S, now_secs, &mut Tx) -> bool` runs at the start of every frame, except loop-only frames (only `El` loop animations ticking), which on macOS, Linux and Windows skip `poll`, view and layout. Return true **only** if visible state changed: false means no view re-run and no frame. An idle window draws nothing.
- Background threads call the `Waker` from `setup` (`Arc<dyn Fn() + Send + Sync>`) after publishing data. `poll` then picks it up. Benches publishes `Arc<Grid>` behind a mutex and compares `generation`. The `Waker` posts the same event as `AppHandle::wake`; there is no urgent `Waker`, so for a macOS frame that skips the display-link wait once, `poll` can call `tx.request_urgent_frame()` (see `references/tx.md`).
- `Live<T>` (`rune::Live`, `LiveText`) is the lighter path for values bound to elements (`live_offset`, `live_trim` and so on): `Live::set` from any thread returns whether the bit pattern changed (equal values do nothing), wakes a frame, and bound elements update with no view commit. Values `poll` or a handler publishes land in that same frame (`latch_live`; `Runtime::live_pending()` is true while a visible window has one unsampled). Hidden windows keep the wake until shown.
- A window going off screen or back wakes `poll` once (after the first frame), so `poll` can read `tx.window_visible()` and pause work no one sees. `App::on_visibility` hears the same change.
- `Tx` requests made in `poll` are honoured. `tx.copy(..)` from `poll` reaches the clipboard, since `latch_requests` runs for polls including hidden ones.
- A `Compositor` only gets `&State` at draw time. It can't write back to state without interior mutability or a channel.

After any handler not marked `live_only`, `poll` runs again in the same frame before the view commits (up to 4 rounds, `MAX_POLL_ROUNDS`), so `poll` sees a handler's change at once. A test that reads state after `press` sees what that `poll` left, not the handler's raw result. A `live_only` handler that leaves work for `poll` calls `tx.request_poll()`.

## References

| Task | Reference |
|---|---|
| `AppSpec` literal, `App` builder hooks (`on_focus`, `on_modifiers`, `on_key_capture`, `on_power`, `on_placement`, `on_ready`, quit consent, `on_quit_cleanup`, ...), immediate input dispatch, frame caps, present mode, GPU power preference, menu items and the About panel, macOS launch order | [references/app-spec-and-hooks.md](references/app-spec-and-hooks.md) |
| `Tx`: timers and keyed wakes, urgent frames and frame holds, `live_only`, visibility, focus requests, `key_fallback`, scroll reads, window focus and limits, quit, relaunch and quit consent | [references/tx.md](references/tx.md) |
| Building views: constructors, builders, theme, `Cx`, `El` handlers, performance rules | [references/views.md](references/views.md) |

## File map (under `crates/rune/`)

Foundation, text, editing, rendering, frame pacing, clipboard, image and media code lives in sibling crates (`rune-core`, `rune-text`, `rune-edit`, `rune-gpu`, `rune-paint`, `rune-render`, `rune-present`, `rune-transfer`, `rune-image`, `rune-media`); `rune` re-exports what Benches uses. On macOS and Linux the native windows come from `rune-window` (AppKit, Wayland, X11; no winit), which `rune` aliases as `winit`, so `winit::` in its sources means `rune-window` there; only Windows still uses the vendored winit.

| Topic | Path |
|---|---|
| `AppSpec`, CLI wiring | `src/tooling.rs`, `src/tooling/args.rs` |
| `App` hooks | `src/app/{hooks,options,observability,quit_request,settle,run}.rs`, `src/quit/cleanup.rs` (`QuitCleanup`), `src/quit/request.rs` (the quit-consent state machine), `src/quit.rs` (`QuitReason`, `quitting`, `spawn_relaunch`); present mode in `src/app/config.rs` and `src/window/surface/policy.rs`; `runtime_slot` and the thread rest/trim hooks in `src/runtime/rest/companion.rs` (`src/app.rs` keeps `App` itself, `window`, `overlay`); `src/app/config.rs` (`RuntimeConfig`) hands them to every host; `src/window/{placement,geometry,keyboard_dispatch,pointer_dispatch}.rs`, `src/window/placement/visibility.rs` (off-screen saved positions) |
| `Tx` | `src/el/tx.rs` (wakes, urgent frame, `hold_frame`), `src/el/tx/wake.rs` (`WakeKey`), `src/el/tx/{window,focus,keys,cold,press,scroll}.rs`, `src/el/tx/quit.rs` (quit, relaunch, `request_*`, `cancel_quit`), `read_scroll_offset` in `src/el/tx/pick.rs`; `KeyFallback` in `src/input/physical_input.rs`; `tx.copy` in `src/clipboard/tx.rs` |
| `Live`, `LiveText`, `Waker`, `tok`, `Tracked`/`TrackedToken`, `Selector` | `../rune-core/src/{live,lib,tok,tracked,selector}.rs` |
| Live wakes | `src/runtime/motion/live_latch.rs`, `src/runtime/motion/live_latch/latch.rs`; `latch_live` calls in `src/runtime/frame/{step,motion}.rs` |
| `TextEdit`, `KeyEvent`, `Ime` | `../rune-edit/src/` |
| `El` builders and handlers | `src/el.rs`, `src/el/{layout,layout_watch,handlers,drop,focus,scroll,pixel_snap}.rs`, `src/el/handlers/{press_drag,into_press}.rs`; `on_wheel` in `src/input/canvas_input.rs` |
| `Cx` | `src/runtime/cx.rs`; `layout_size` in `src/runtime/layout_read.rs` |
| `App::layout_seed`, `LayoutSeed` | `src/runtime/layout_seed.rs` |
| `WindowHandle`, `WindowSpec`, `open_window` | `src/window/handle.rs` (`outer_size`, `set_outer_frame`, `zoom` in `src/window/handle/frame.rs`), `src/window/spec.rs`, `src/window/spec/erased.rs` |
| File dialogs (`⌘N`'s `open_folder`, `open_folders`) | `src/file_dialog.rs`, `src/file_dialog/tx.rs` |
| Native menus: `MenuItem`, `App::menu_item`; macOS default and standard items; Linux global menu; `AboutPanel` | `src/native_menu/mod.rs`; `src/native_menu/hooks.rs` (`register_native_menu`); `src/native_menu/{standard,standard_macos,default_macos,about_panel,plan,linux}.rs`; the macOS default menu itself in `../rune-window/src/macos/app.rs` (`initialize_default_menu`); the automatic install in `src/window/event_loop.rs` |
| Full docs | `README.md`, `examples/` |
