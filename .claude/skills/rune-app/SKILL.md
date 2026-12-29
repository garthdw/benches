---
name: rune-app
description: Rune app structure as used by Benches - AppSpec, App hooks, the view/poll loop, Waker, Tx, timers, layout builders. Use when changing main.rs, State, the view, poll, or wiring background threads into the UI, instead of reading the Rune source.
---

# Rune app structure

Verified against Rune rev `c2f0b1c` (the pin in `Cargo.toml`). If the pin has moved, check anything you rely on.
Source, when this isn't enough: `~/.cargo/git/checkouts/rune-c9b805e9ed8a3730/c2f0b1c/crates/`. `rune` there is a facade that re-exports the split crates; use the file map at the end. Many builders are macro-generated, so `rg 'fn on_focus'` can miss one: search `docs/api-index.md` at the checkout's root, which lists every public `El`, `Cx`, `Tx`, `App` and `AppSpec` method with its source file and line (and marks `[cfg(feature = ...)]` stubs).

## Feature set

Benches depends on `rune` with `default-features = false` and lists what it needs in `Cargo.toml` (its comment says why each is there). Subsystems left out compile as inert stubs, so a missing feature shows up at run time, not as a build error (the "Lean builds" table in `rune/README.md` says what each one's absence does):

- `text-edit` is required: without it `TextEdit` is a stub, `EDIT_HOOK` stays unregistered and `text_input` (the command centre's and find bar's fields) takes no typing. `KeyEvent`, `Key` and `Mods` come from `rune-core` either way.
- `desktop-shell` (pulled in by `native-file-dialog`) backs native menus, file dialogs, `Tx::open_paths_with`, `quick_look_path`, `trash_paths` and power events; without it those return `Unsupported` or do nothing.
- `macos-standard-menus` is off: see "Native menus" in `references/app-spec-and-hooks.md`.
- Before adding an API, check its `api-index.md` entry for a `[cfg(feature = ...)]` stub and enable the feature if needed.

## The loop

- `view(&S, &mut Cx<S>) -> El` is pure. It re-runs after a handler or `poll` reports a change.
- `poll(&mut S, now_secs, &mut Tx) -> bool` runs at the start of every frame, except loop-only frames (only `El` loop animations ticking), which on macOS, Linux and Windows skip `poll`, view and layout. Return true **only** if visible state changed: false means no view re-run and no frame. An idle window draws nothing.
- Background threads call the `Waker` from `setup` (`Arc<dyn Fn() + Send + Sync>`) after publishing data. `poll` then picks it up. Benches publishes `Arc<Grid>` behind a mutex and compares `generation`. The `Waker` posts the same event as `AppHandle::wake`; there is no urgent `Waker`, so for a macOS frame that skips the display-link wait once, `poll` can call `tx.request_urgent_frame()` (see `references/tx.md`).
- `Live<T>` (`rune::Live`, `LiveText`) is the lighter path for values bound to elements (`live_offset`, `live_trim` and so on): `Live::set` from any thread returns whether the bit pattern changed (equal values do nothing), wakes a frame, and bound elements update with no view commit. Values `poll` or a handler publishes land in that same frame (`latch_live`; `Runtime::live_pending()` is true while a visible window has one unsampled). Hidden windows keep the wake until shown.
- `rune::Latest<T>` runs debounced, latest-wins queries on a bounded worker pool and wakes `poll` once with the newest answer; `rune::task::spawn` and `task::serve` run one-off jobs and long-lived services. Benches uses its own threads and channels instead. On Linux, `AppHandle::register_io_source` watches a non-blocking fd from the UI thread's event loop; macOS returns `IoSourceError::Unsupported`.
- A window going off screen or back wakes `poll` once (after the first frame), so `poll` can read `tx.window_visible()` and pause work no one sees. `App::on_visibility` hears the same change.
- `Tx` requests made in `poll` are honoured. `tx.copy(..)` from `poll` reaches the clipboard, since `latch_requests` runs for polls including hidden ones.
- A `Compositor` only gets `&State` at draw time. It can't write back to state without interior mutability or a channel.

After any handler not marked `live_only`, `poll` runs again in the same frame before the view commits (up to 4 rounds, `MAX_POLL_ROUNDS`), so `poll` sees a handler's change at once. A test that reads state after `press` sees what that `poll` left, not the handler's raw result. A `live_only` handler that leaves work for `poll` calls `tx.request_poll()`.

## References

| Task | Reference |
|---|---|
| `AppSpec` literal, `App` builder hooks (`on_focus`, `on_modifiers`, `on_key_capture`, `on_rest`/`rest_after`, `on_power`, `on_placement`, `on_ready`, quit consent, `on_quit_cleanup`, panic recovery and `panic_boundary`, ...), GPU release when minimised, shortcut inhibition, immediate input dispatch, frame caps, present mode, GPU power preference, menu items and the About panel, macOS launch order | [references/app-spec-and-hooks.md](references/app-spec-and-hooks.md) |
| `Tx`: timers and keyed wakes, urgent frames and frame holds, `live_only`, visibility, focus requests, `key_fallback`, scroll reads, window focus and limits, shortcut inhibition, quit, relaunch and quit consent, opening paths in other apps, Quick Look | [references/tx.md](references/tx.md) |
| Building views: constructors, builders, layout and centring traps, layout reads (`Cx::layout`), theme, `Cx`, `El` handlers, accessibility labels, performance rules | [references/views.md](references/views.md) |

## File map (under the checkout's `crates/`)

`App`, windows, menus' app side and the event loop live in `rune-host`; `El`, `Tx`, `Cx`, file dialogs and opening paths in `rune-el`; the runtime (frame loop, live latching, layout seed, panic recovery) in `rune-runtime`; native menu backends in `rune-shell`; foundation types (`Live`, `Waker`, `tok`, keys) in `rune-core`; text in Rune's own `rune-text` (no parley). The native windows on every desktop OS come from `rune-window` (AppKit, Win32, Wayland, X11; no winit), which `rune-host` aliases as `winit`, so `winit::` in its sources means `rune-window`.

| Topic | Path |
|---|---|
| `AppSpec`, CLI wiring | `rune-host/src/app/spec.rs`; flags in `rune-devtools/src/tooling/args.rs`, parsed into `rune-host/src/app/args.rs` |
| `App` hooks | `rune-host/src/app/{hooks,options,observability,quit_request,settle,run,pacing}.rs`, `rune-host/src/app/options/{window_policy,gpu}.rs`, `rune-host/src/quit/cleanup.rs` (`QuitCleanup`), `rune-host/src/quit/request.rs` (the quit-consent state machine), `rune-host/src/quit.rs` (`quitting`, `spawn_relaunch`), `QuitReason` in `rune-el/src/quit.rs`; present mode in `rune-host/src/app/config.rs` and `rune-host/src/window/surface/policy.rs`; `RuntimeConfig`, which hands the shared hooks to every host, in `rune-runtime/src/runtime/api/config.rs`; `runtime_slot` in `rune-runtime/src/runtime/rest/companion.rs`, the thread rest/trim hooks in `rune-core/src/rest_hooks.rs`, `REST_AFTER` in `rune-core/src/runtime_pods.rs`; `panic_boundary` in `rune-runtime/src/runtime/panic_recovery/boundary.rs`; `rune-host/src/window/{placement,geometry,keyboard_dispatch,pointer_dispatch}.rs`, `rune-host/src/window/placement/visibility.rs` (off-screen saved positions) |
| `Tx` | `rune-el/src/el/tx.rs` (wakes, `request_poll`, urgent frame, `hold_frame`, `live_only`), `rune-el/src/el/tx/wake.rs` (`WakeKey`), `rune-el/src/el/tx/{window,focus,keys,cold,press,scroll,hover}.rs`, `rune-el/src/el/tx/quit.rs` (quit, relaunch, `request_*`, `cancel_quit`), `read_scroll_offset` in `rune-el/src/el/tx/pick.rs`; `KeyFallback` in `rune-el/src/input/physical_input.rs`; `tx.copy` in `rune-el/src/clipboard/tx.rs`; `open_paths_with`, `quick_look_path` in `rune-el/src/open_path.rs`, `trash_paths` in `rune-el/src/open_path/trash.rs` |
| `Live`, `LiveText`, `Waker`, `tok`, `Tracked`/`TrackedToken`, `Selector` | `rune-core/src/{live,lib,tok,tracked,selector}.rs` |
| Live wakes | `rune-runtime/src/runtime/motion/live_latch.rs`, `rune-runtime/src/runtime/motion/live_latch/latch.rs`; `latch_live` calls in `rune-runtime/src/runtime/frame/motion.rs` and `frame/motion/cold.rs`; `latch_requests` in `rune-runtime/src/runtime/frame/latch.rs`; `MAX_POLL_ROUNDS` in `rune-runtime/src/runtime/frame/drain.rs` |
| `TextEdit`, `Ime` | `rune-edit/src/`; the stub without `text-edit` in `rune-el/src/edit_stub/`; `KeyEvent`, `Key`, `Mods` in `rune-core/src/keys.rs` |
| `El` builders and handlers | `rune-el/src/el.rs`, `rune-el/src/el/{layout,layout_watch,handlers,drop,focus,scroll,pixel_snap}.rs`, `rune-el/src/el/layout/{place,pointer,spacing}.rs`, truncation in `rune-el/src/el/text/wrap.rs`, `rune-el/src/el/handlers/{press_drag,into_press}.rs`; `on_wheel` in `rune-el/src/input/canvas_input.rs` |
| `Cx` | `rune-el/src/runtime/cx.rs`, `rune-el/src/runtime/cx/window.rs`; `layout`, `layout_size` in `rune-el/src/runtime/layout_read/cx_reads.rs` |
| `App::layout_seed`, `LayoutSeed` | `rune-host/src/app/options.rs`, `rune-runtime/src/runtime/layout_seed.rs` |
| `WindowHandle`, `WindowSpec`, `WindowOptions`, `open_window` | `rune-host/src/window/handle.rs` (`outer_size`, `set_outer_frame`, `zoom` in `handle/frame.rs`; `set_size_limits`, `with_raw_handle` in `handle/requests.rs`), `rune-host/src/window/spec.rs`, `rune-host/src/window/spec/{erased,options}.rs` |
| File dialogs (`⌘N`'s `open_folder`, `open_folders`) | `rune-el/src/file_dialog.rs`, `rune-el/src/file_dialog/tx.rs` |
| Native menus: `MenuItem`, `App::menu_item`; macOS default and standard items; Linux global menu; `AboutPanel` | `MenuItem` in `rune-host/src/app/menu/items.rs`, `App::menu_item` in `rune-host/src/app/menu.rs`; backends in `rune-shell/src/native_menu/` (`hooks.rs` for `register_native_menu`, `{standard,standard_macos,default_macos,about_panel,plan}.rs`, `linux/`, `win32/`); the macOS default menu itself in `rune-window/src/macos/menu.rs` (`initialize_default_menu`); the automatic install in `rune-host/src/window/event_loop.rs` |
| Layout reads, their pass limits | `rune-el/src/runtime/layout_read.rs` (module docs, `PASSES`, `ECHOES`), `rune-runtime/src/runtime/layout_read.rs` and `layout_read/resolve.rs`, the recommit after a scroll in `rune-runtime/src/runtime/frame/motion/cold.rs` |
| Off-thread helpers | `rune-core/src/latest.rs` (`Latest`), `rune-core/src/task.rs` (`spawn`, `serve`), `rune-host/src/app/io_source.rs` (`register_io_source`) |
| Full docs | `rune/README.md` (layout differences from CSS, key routing, launch marks, script and clip flags; some of it lags the code, such as parley for text), `rune/examples/`, the checkout's `examples/`; performance rules in the checkout's `AGENTS.md` |
| Worked examples of tabs, split views, menus and popovers | `rune-kit-core/src/`, indexed by `rune-kit/README.md`. Benches uses `rune-kit`'s controls only in the settings window (`settings.rs`); elsewhere it draws its own chrome from `tok::theme`, so read it for how a control is built |
