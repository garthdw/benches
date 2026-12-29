---
name: rune-input
description: Rune input behaviour as used by Benches - key routing, physical keys, IME, Option as Alt, pointer drag, wheel, clipboard. Use when changing input.rs, on_key, mouse reporting, selection gestures, scrolling, paste/copy or IME, instead of reading the Rune source.
---

# Rune input

Verified against Rune rev `b6259a0` (checkout `~/.cargo/git/checkouts/rune-c9b805e9ed8a3730/b6259a0`). There is no winit: windows and their input come from Rune's own `rune-window` crate on every platform (AppKit, Wayland, X11, and Win32 through `rune-win32`; `rune` and `rune-host` alias it as `winit`, so their sources still say `winit::`). The macOS key events, IME, Option as Alt, swipes, scroll phases and `Tx::press_activation`'s first-mouse check below live there; `rune-host` turns its events into Rune input, `rune-runtime` routes them, and `rune-el` holds the `El`/`Tx` API. If the pin has moved, check anything you rely on.

The input method (`.ime_cursor()`, `App::on_ime`, Option as Alt, direct commits) and text fields only work with Rune's `text-edit` cargo feature, off under `default-features = false`: without it the host never turns the input method on and drops its events. Benches enables it.

## Key routing (first taker wins)

Global shortcuts and native menu key equivalents are handled before the window sees the key.

1. Return and Escape while a field or `App::on_ime` composes go to the composition.
2. `App::on_key_capture` (an `App` builder hook, not an `AppSpec` field), whatever has focus, modals included, unless an input method is composing. `tx.text_focused()` says an editable text field has focus, so a keymap can leave it its typing and editing keys. Benches doesn't use it: its keymap runs from step 8, so a focused palette field sees keys first.
3. The topmost open `El::key_layer` (a popup's keys while another element keeps focus). Benches has none.
4. `El::on_key_preview` on the focused element and its ancestors, outermost first. Then Rune's opt-in `App::keymap` actions (`El::on_action`); Benches has its own keymap and doesn't use them.
5. `El::on_key` and `El::on_key_any` on the focused element and its ancestors, innermost first (not while a text field has focus). Steps 4 and 5 stop at an open modal's boundary, so a modal's keys never reach elements outside it; Benches has no modals, and its only element key handler is the plugin dock's (`src/panel.rs`), which leaves ↵ and Escape to a pending confirmation.
6. Unmodified Return presses the window's (or open modal's) `default_button()`, unless the focused element takes Return.
7. Focused field's `on_input_key`. Then an unmodified Escape closes the topmost open surface with `El::on_escape`, unless it is behind an open modal.
8. **Nothing focused: `AppSpec::on_key`**, with `tx.focused() == None`. Benches lives here.
9. Focus navigation (Escape, Tab, arrows and so on). Space presses the focused control; Return presses it only if it opts in with `press_on_return()`. Option-Tab moves focus on macOS only with `Cx::option_tab()` (off by default).
10. Focused text field's editor.
11. `on_key` again, with `tx.focused()` set.
12. Selected text's Cmd+A and Cmd+C.
13. Page Up, Page Down, Home and End scroll the nearest scroll view. A scroll view that itself has focus also scrolls on Up and Down (40 points) and Space or Shift+Space (a page).

With Hyper or a distinct XKB Meta held (`tx.key_modifier_state()`), a key does no Tab traversal, field edit command, copy, paste or typing, and the paste chord doesn't reach a root `on_paste`, so it goes on to `on_input_key` and `on_key`.

Making the terminal `.focusable(true)` moves it out of step 8 and exposes Tab and Escape to step 9. Don't do that casually: clicks must not leave Rune focus holding keys.

`tx.key_fallback() -> Option<KeyFallback>` (`Close`, `Minimize`, `Menu`, `WindowMenu`; `#[non_exhaustive]`) says, in any key handler and `on_physical_input`, that Rune will run a window or menu action if nothing takes the press: a standard ⌘W/⌘M item, Windows' Alt+F4, Alt+Space's window menu (initial press only), or a `MenuItem::keys_first` item (repeats too). Benches' Reload Config item is `keys_first`, so its chord reaches `on_key` with `Some(KeyFallback::Menu)`; returning true there stops the item running.

Every input setter also takes a type-erased handle (`on_key_handler(KeyHandler)`, `on_drag_handler(DragHandler)`, `on_wheel_handler(WheelHandler)`, `on_physical_input_handler`, ...; `KeyHandler::new` or `::any`). `chain_on_key`, `chain_on_key_up`, `chain_on_input_key` and the `chain_on_*_handler` forms (wheel, physical input, pointer move, secondary press and more) keep a handler already set and run it first; `chain_on_key_preview` runs the new one first, as capture order does. For bool handlers a `true` stops the chain. Plain `on_*` replaces (`rune-el/src/el/handlers/setters.rs`).

## Dispatch timing

Native windows queue keys and pointer presses/releases and drain them on the next display-paced frame. `App::keyboard_dispatch(KeyboardDispatch::Immediate)` and `App::pointer_dispatch(PointerDispatch::Immediate)` (also on `WindowSpec`) run them on receipt without presenting, so a key reaches the PTY before the next vblank; drawing stays paced. Immediate keyboard dispatch covers direct IME commits and `Ime::Commit` too. `RUNE_KEYBOARD_DISPATCH` / `RUNE_POINTER_DISPATCH` (`immediate` or `batched`) override without a rebuild. Ignored headless, so tests can't show the difference. Benches sets both to `Immediate` in `window_app`.

## References

| Task | Reference |
|---|---|
| `Key`, `Mods`, `Command(c)`, typed text, Ctrl and dead-key quirks, `on_physical_input`, `on_modifiers` | [references/keys.md](references/keys.md) |
| IME preedit, commit and direct commits, `.ime_cursor()`, Option as Alt | [references/ime-and-option-as-alt.md](references/ime-and-option-as-alt.md) |
| `on_drag`, payload drags, `press_mods`, `press_on_down`, `press_activation`, `press_clicks`, Ctrl+click, pointer move, hover, cursor, `window_drag` focus, buttons (swipes as Back/Forward), `on_wheel`, `ticks`/`ticks_x`/`unrouted_dy`, wheel chaining, Ctrl+wheel | [references/pointer-and-wheel.md](references/pointer-and-wheel.md) |
| Copy, copy results, read, paste, single-line field paste, `on_drop_text`, Linux primary selection, ⌘C/⌘V routing | [references/clipboard.md](references/clipboard.md) |

## File map (under `crates/` in the Rune checkout)

| Topic | Path |
|---|---|
| Key routing | `rune/README.md`, "Key routing"; `rune-runtime/src/runtime/input/keys.rs` (`route_key`), `rune-runtime/src/runtime/input/keys/focused.rs`, `rune-runtime/src/runtime/input/focus/keys.rs` (`active_modal_boundary`); `rune-host/src/app/options.rs` (`on_key_capture`) |
| `key_fallback`, held menu keys | `rune-el/src/el/tx/keys.rs`, `rune-el/src/input/physical_input.rs` (`KeyFallback`), `rune-runtime/src/runtime/input/physical.rs` (`Unhandled`); `rune-shell/src/native_menu/repeat_macos.rs`, `rune-shell/src/native_menu/standard_macos.rs` (`take_unhandled`) |
| Handler handles, `chain_on_*` | `rune-el/src/el/handlers/` (`handles.rs`, `setters.rs`, `text.rs`, `drag_drop.rs`), `rune-el/src/el/focus.rs` (`chain_on_key*`) |
| `Key`, `KeyEvent`, `Mods` | `rune-core/src/keys.rs` (re-exported by `rune`) |
| Native key event to `KeyEvent` | `rune-window/src/macos/view.rs` (`keyDown:`), `rune-window/src/macos/view_ime.rs` (`ime_handle_key_down`), `rune-window/src/macos/ime.rs` (`MacosIme::finish_key_down`), `rune-window/src/macos/send_event.rs` (Ctrl+Tab, Ctrl+Escape), `rune-window/src/macos/keyboard.rs` (`create_key_event`, `replace_event`), `rune-window/src/unix/xkb/`, `rune-xkb` (Linux); `rune-host/src/window/keys.rs`, `rune-host/src/window/host/events/window/keys.rs` (`on_keyboard_input`), `rune-host/src/input/host_events.rs`, `rune-host/src/input/dead_key.rs` (Linux) |
| Dispatch timing | `rune-host/src/window/keyboard_dispatch.rs`, `rune-host/src/window/pointer_dispatch.rs` |
| Physical dispatch, `on_modifiers` | `rune-runtime/src/runtime/input/physical.rs`, `rune-el/src/input/physical_input.rs`, `rune-host/src/app/hooks.rs` (`on_modifiers`), `rune-runtime/src/runtime/api/config.rs` (`RuntimeConfig`) |
| App IME, `.ime_cursor()`, `.ime_purpose()` | `rune-runtime/src/runtime/input/app_ime.rs`, `rune-edit/src/ime.rs`, `rune-host/src/input/host_events/ime.rs` (`sync_ime`, `ime_sync_step`; events in `ime/events.rs`), `rune-host/src/input/host_events/ime_hooks.rs` (the `text-edit` gate), `rune-el/src/el/layout/pointer.rs` |
| macOS direct commits, commit then key, Option as Alt | `rune-window/src/macos/hooks.rs` (`should_direct_commit`), `rune-window/src/macos/ime.rs` (`MacosIme`), `rune-host/src/platform/ime/macos.rs`, `rune-host/src/input/host_events/ime.rs` (`winit_option_as_alt`), `rune-window/src/platform/macos.rs` (`OptionAsAlt`), `rune-el/src/el/input.rs` (Rune's `OptionAsAlt`) |
| Wayland IME purpose, X11 XIM | `rune-window/src/unix/wayland/seat/text_input.rs`, `rune-window/src/unix/x11/xim/` |
| Wheel, Ctrl+wheel, buttons | `rune-el/src/input/canvas_input.rs` (`WheelEvent`), `rune-host/src/input/host_events/wheel.rs` (`wheel_core`, `wheel_input_from_delta`, `line_delta_is_notch_for_source`), `rune-runtime/src/runtime/input/gesture.rs`, `rune-runtime/src/runtime/input/gesture/wheel.rs`, `rune-runtime/src/runtime/input/pointer/wheel.rs`, `rune-runtime/src/runtime/scroll/x.rs`, `rune-runtime/src/runtime/scroll/x/lock.rs`; macOS: `rune-window/src/macos/view.rs` (`scrollWheel:`, `swipeWithEvent:`), `rune-window/src/macos/gestures.rs` (`swipe_button`); Wayland: `rune-window/src/unix/wayland/seat/axis.rs` (`value120_to_lines`, `translate_axis_frame`) |
| Pointer moves, hover, held drags, cursor | `rune-runtime/src/runtime/input/pointer/` (`press.rs`, `drag.rs`, `cursor.rs`), `rune-runtime/src/runtime/input/hover.rs`, `rune-runtime/src/runtime/input/hit/`, `rune-el/src/el/layout/pointer.rs`; hover coalescing in `rune-host/src/window/host/events/window/pointer.rs` (`can_coalesce_hover`); macOS cursor in `rune-window/src/macos/cursor.rs` |
| `Drag`, `PointerEvent`, `press_on_down`, `control_click_presses` | `rune-el/src/el/handlers.rs`, `rune-el/src/el/handlers/pointer.rs`, `rune-el/src/el/handlers/press_drag.rs`; `rune-host/src/input/host_events/pointer.rs` (`is_control_click`) |
| Payload drags, lost capture | `rune-el/src/app_drag/builders.rs`; `rune-host/src/window/host/events/window/pointer.rs` (`on_capture_lost`), `rune-host/src/window/host/events/window/keys.rs` (window blur); Wayland: `rune-host/src/platform/wayland/drop/wire/app_drag.rs` (`begin_app_drag`), `rune-window/src/unix/wayland/seat/pointer.rs` (`CaptureLost`) |
| `press_activation`, `press_clicks`, `double_click_interval` | `rune-el/src/el/tx/press.rs`, `rune-host/src/input/press_activation.rs`; `rune-window/src/macos/gestures.rs` (`current_event_is_first_mouse`), `rune-window/src/macos/view.rs` (`acceptsFirstMouse:`) |
| Clipboard, text drops | `rune-el/src/clipboard/tx.rs`, `rune-transfer/src/clipboard/content.rs` (`CopyError`), `rune-shell/src/clipboard/primary.rs`; `rune-runtime/src/runtime/input/paste.rs` (keys queued behind a paste); `rune-el/src/el/drop.rs` (`on_drop_text`); `rune-edit/src/replace.rs` (`is_line_break`) |
| Worked example | `rune/examples/canvas_input.rs` |
