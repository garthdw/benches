# Entry point and hooks

```rust
let spec = AppSpec::<State> {
    scenes: &[("fixture", |s| /* mutate initial state */)],
    setup: Some(|s, waker| s.waker = Some(waker)),
    poll: Some(poll),
    on_key: Some(on_key),
    ..AppSpec::new("Benches", (960.0, 640.0), State::default, view)
};
App::new(spec).compositor(render::TerminalCompositor::default()).run();
```

`AppSpec` fields: `title, size, min_size, init, view, scenes, fonts, families, setup, poll, on_key`. Always finish a literal with `..AppSpec::new(..)`. `App::init(impl FnOnce() -> S)` replaces the spec's `fn` init with a closure, as `window_app` does to carry the fleet and window id.

Other hooks are builder methods on `App`, not spec fields. `RuntimeConfig` copies `on_focus`, `on_key_capture`, `on_modifiers`, `on_visibility` and `on_ime` into every host's runtime (native window, overlay, headless, web), so each hook that applies there fires. All are plain `fn` unless noted:

| Hook | Signature | Notes |
|---|---|---|
| `on_focus` | `fn(&mut S, bool, &mut Tx)` | Native window focus; also fires while hidden |
| `on_modifiers` | `fn(&mut S, Mods, &mut Tx)` | Every change to Shift, Control, Option or ⌘ (`cmd` and `logo` on macOS), regardless of focus. Cannot consume. None held after blur |
| `on_visibility` | `fn(&mut S, bool, &mut Tx)` | Window shown or hidden (minimised, covered whole), once per change after the first frame. The same change also wakes `poll` once; `tx.window_visible()` reads it there |
| `on_rest` | `fn(&mut S, &mut Tx) -> bool` | The window drew nothing for 10 s (1 s under memory pressure), or was hidden. For dropping the app's caches of what isn't on screen; return whether view state changed (normally false) |
| `on_ime` | `fn(&mut S, &Ime, &mut Tx) -> bool` | See `rune-input` |
| `on_key_capture` | `fn(&mut S, &KeyEvent, &mut Tx) -> bool` | Hears every key going down before anything focused (a field, `El::on_key`, focus navigation, a modal's Escape); true takes it. Keys mid-composition stay the IME's. `tx.text_focused()` says a typing field has focus, so leave it letters, arrows, Home/End and ⌘A/C/V/X/Z. The spec's `on_key` instead hears keys only when nothing is focused or the focused control passed them on. Benches doesn't use it |
| `on_power` | `fn(&mut S, PowerEvent, &mut Tx)` | `WillSleep`, `DidWake { user }` (false for a dark wake), `ScreenLocked`, `ScreenUnlocked`, and on macOS only `SessionActive`/`SessionInactive` (Fast User Switching); every live window, hidden ones included. Linux needs the `dbus` feature and logind |
| `on_placement` | `fn(&mut S, WindowPlacement, &mut Tx) -> bool` | Move, resize, scale, maximise/minimise/full-screen, coalesced at idle; first settled placement once after showing. Pair with `App::window_placement(saved)` to restore; a saved position whose top strip no connected display shows is dropped (size and maximised/full-screen kept), but `WindowOptions::position`, which Benches sets for a torn-off window, isn't checked. Not on Wayland or headless. `on_window_geometry` (same shape, `WindowGeometry`) reports applied size, scale, output and maximised/full-screen state. Benches restores no window frame |
| `on_close_request` | `fn(&mut S, &mut Tx) -> CloseResponse` | A user's close (close button, Window › Close, an unhandled ⌘W) before `on_close`; `CloseResponse::Defer` keeps the window open to ask first. Programmatic closes and quit skip it. Benches asks here while a program runs |
| `on_quit_request`, `on_quit_request_with_reason` | `fn(&mut S, [QuitReason,] &mut Tx) -> QuitResponse` | macOS ⌘Q/Dock/logout before quitting; `Defer` to ask. `QuitReason::SessionEnd` (logout, restart, shutdown) vs `User`; the last one set wins. Benches uses `on_quit_request_with_reason` |
| `on_close`, `on_quit` | `fn(&mut S, &mut Tx)` | `on_close` runs for the close button, `Tx::close_window`, `AppHandle::close` and macOS Quit; its `tx.quit()` quits. `Tx::quit` runs every window's `on_quit` and no `on_close` |
| `on_quit_cleanup(timeout, f)` | `Duration`, `fn(&mut S, QuitCleanup, &mut Tx)` | Runs once after `on_quit` for an accepted interactive quit (`Tx::quit`, `relaunch`, ⌘Q/Dock, closing the last main window). Move the `QuitCleanup` token to a worker and `finish()` or drop it; the loop stays alive until every window's token is done or the largest `timeout` passes. Windows hide meanwhile unless `keep_visible_during_quit_cleanup(true)`. Skipped for `QuitReason::SessionEnd`; reopen is suppressed while it runs. Benches doesn't use it: `on_quit` shuts sessions down synchronously (`workspace.shutdown(QUIT_TIMEOUT)`) |
| `on_reopen` | `fn(&mut S, bool, &mut Tx) -> bool` | |
| `on_open_url` | `fn(&mut S, &str, &mut Tx)` | |
| `recover_panics`, `recover_panics_with`, `on_panic` | `bool`; a fallback view; `Fn(&mut S, &PanicReport, &mut Tx)` | Catches panics in `view`, `poll`, handlers and updates, and shows a fallback with Reload; not a `Compositor`'s or another thread's. Headless runs recover too, so Benches enables it only in release builds |
| `on_window`, `on_ready` | `impl FnMut(&WindowHandle)` | `WindowHandle::with_raw_handle` gives the raw handle only, no winit `Window`. `WindowHandle::scale()` is the scale factor without a placement read; `display()` the `Display` it is on; `set_size_limits(min, max)` changes limits live. `outer_size()` (logical, titlebar included; `None` off the UI thread on macOS, headless and before creation), `set_outer_frame(position, size)` (logical top-left and outer size in one step; Wayland ignores the position) and `zoom()` (macOS `performZoom:`, else toggles maximised). Headless runs skip `on_ready` unless `--realtime`; `App::headless_runtime` skips it unless built with `headless_runtime_with_on_ready` |
| `on_frame_encoded`, `on_frame_presented`, `on_frame_drawn` | `impl FnMut` | `on_frame_stage`, `on_window_key`, `on_window_focus` add read-only per-stage timing, correlated by `seq`, for latency work |
| `settle_ready(timeout, ready)` | `Duration`, `impl FnMut(&S) -> bool` | Headless `--settle` only: keeps running zero-dt frames (polls included, waking on the `Waker`) until `ready` or `timeout`; a timeout warns and `--tree` records `"settle"` |
| `layout_seed(seed, keep)` | `Option<LayoutSeed>`, `impl FnMut(LayoutSeed)` | For a view that reads `Cx::layout`/`layout_size`: `keep` gets the first view's rects when the window rests, closes or quits; passed back next launch, the first view builds once. Ignored for another size or scale. Also on `WindowSpec`. Benches' view reads tab and project rects (`List::spans` in `reorder.rs`) but doesn't use it |
| `menu_item(MenuItem)` | | See below |
| `macos_window(MacWindowOptions)`, `window(WindowSpec)`, `overlay(..)`, `compositor(..)`, `standard_menus()` | | |
| `transparent(bool)` | | Window created able to show what's behind it; Benches passes whether `background-opacity` is below 1. `WindowOptions` is `#[non_exhaustive]`, so no struct literal: use the builders or assign a field, as `windows.rs` does with `spec.options.position`. A later `window_options(..)` replaces what `transparent` set |
| `gpu_power_preference(wgpu::PowerPreference)` | | Process-wide, as `rune::set_gpu_power_preference`; `WGPU_ADAPTER_NAME`/`WGPU_POWER_PREF` still override. `None` (the default) keeps Rune's automatic choice (compositor device, primary display's GPU, then `LowPower`). Benches leaves it |

Do slow start-up work from `on_ready`, after the first frame.

## Input dispatch and frame rate

- `keyboard_dispatch(KeyboardDispatch::Immediate)` and `pointer_dispatch(PointerDispatch::Immediate)` (also on `WindowSpec`) run key handlers (`on_key_capture`, `on_key`, IME commits) and button/touch edges as they arrive, in a zero-dt pass with no drawable, instead of on the next display-paced frame; drawing stays paced. Default `Batched`. `RUNE_KEYBOARD_DISPATCH`/`RUNE_POINTER_DISPATCH` (`immediate`/`batched`) override without a rebuild. Ignored headless. Benches sets both to `Immediate` in `window_app`, so a keystroke reaches the PTY up to a frame sooner, and its `on_key` and `on_ime` call `tx.hold_frame(ECHO_WAIT)` so the echo draws with the key. `RUNE_KEYBOARD_DISPATCH=batched` compares the two.
- `unfocused_fps(hz)` caps unsteered motion in a visible unfocused window, on top of `ambient_fps`, which applies focused or not (lowest wins; macOS, Windows and Linux). macOS pacing also caps unsteered motion at 60/30/20 Hz under Fair/Serious/Critical thermal state on its own, and steered motion at 60/30 Hz under Serious/Critical.

On macOS a regular app's first window is made after `applicationDidFinishLaunching:`, so `init`, `setup` and the first view run then (`RUNE_WINDOW_BEFORE_LAUNCH=1` makes it in `applicationWillFinishLaunching:`). Text input (IME) starts after the first frame.

## Native menus (macOS)

`MenuItem::new(title, fn(&mut S, &mut Tx))` with `.id`, `.menu(title)` (default: the app menu after About), `.dock()`, `.after(anchor)` (an item id or an AppKit action such as `"paste:"`), `.key_equivalent(Shortcut)`, `.keys_first()` (the window's key handling sees the chord first, with `tx.key_fallback()` reporting `Some(KeyFallback::Menu)`; the item runs only if nothing takes it; Benches' Reload Config item uses it), `.enabled`, `.checked`, `.alternate()` (shown in place of the previous item while the extra modifier in its key equivalent is held) and `MenuItem::separator()`. `MenuItem::about(title, action)` replaces the app menu's standard About item; inside `action`, `rune::AboutPanel::new()` with `.name`, `.version`, `.build` (`""` omits the bundle's build), `.copyright`, `.credits` (plain text, replacing `Credits.rtf`/`.html`) and `.icon(bytes)`, then `.show()`, opens AppKit's standard panel with those values (unset fields keep the bundle's; `Err` off the main thread or off macOS). `AppHandle::set_menu` replaces the custom items. Windows shows these as a Win32 menu bar; Linux has no native menu.

A regular app whose menu bar is still winit's default gets `standard_menus()`'s items without asking: Edit and Window menus, with no Quit item. Edit ends with AutoFill, Start Dictation and Emoji & Symbols (⌃⌘Space); Window has Zoom, Bring All to Front and AppKit's window list. About, Hide and Quit are titled with `CFBundleDisplayName`, else `CFBundleName`, else the process name.
