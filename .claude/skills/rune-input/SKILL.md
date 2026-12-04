---
name: rune-input
description: Rune input behaviour as used by Benches - key routing, physical keys, IME, Option as Alt, pointer drag, wheel, clipboard. Use when changing input.rs, on_key, mouse reporting, selection gestures, scrolling, paste/copy or IME, instead of reading the Rune source.
---

# Rune input

Verified against Rune rev `52502c2` and winit 0.30.13 (Rune's vendored copy, which Benches patches in at the same rev; the macOS IME and swipe fixes below live in that patch). If the pin has moved, check anything you rely on.

## Key routing (first taker wins)

Global shortcuts and native menu key equivalents are handled before the window sees the key.

1. Return and Escape while a field or `App::on_ime` composes go to the composition.
2. `App::on_key_capture` (an `App` builder hook, not an `AppSpec` field), whatever has focus, modals included, unless an input method is composing. `tx.text_focused()` says an editable text field has focus, so a keymap can leave it its typing and editing keys. Benches doesn't use it: its keymap runs from step 8, so a focused palette field sees keys first.
3. The topmost open `El::key_layer` (a popup's keys while another element keeps focus). Benches has none.
4. `El::on_key_preview` on the focused element and its ancestors, outermost first.
5. `El::on_key` and `El::on_key_any` on the focused element and its ancestors, innermost first (not while a text field has focus).
6. Unmodified Return presses the window's (or open modal's) `default_button()`, unless the focused element takes Return.
7. Focused field's `on_input_key`. Then an unmodified Escape closes the topmost open surface with `El::on_escape`, unless it is behind an open modal.
8. **Nothing focused: `AppSpec::on_key`**, with `tx.focused() == None`. Benches lives here.
9. Focus navigation (Escape, Tab, arrows and so on). Space presses the focused control; Return presses it only if it opts in with `press_on_return()`. Option-Tab moves focus on macOS only with `Cx::option_tab()` (off by default).
10. Focused text field's editor.
11. `on_key` again, with `tx.focused()` set.
12. Selected text's Cmd+A and Cmd+C.
13. Page Up, Page Down, Home and End scroll the nearest scroll view. A scroll view that itself has focus also scrolls on Up and Down (40 points) and Space or Shift+Space (a page).

Making the terminal `.focusable(true)` moves it out of step 8 and exposes Tab and Escape to step 9. Don't do that casually: clicks must not leave Rune focus holding keys.

## Dispatch timing

Native windows queue keys and pointer presses/releases and drain them on the next display-paced frame. `App::keyboard_dispatch(KeyboardDispatch::Immediate)` and `App::pointer_dispatch(PointerDispatch::Immediate)` (also on `WindowSpec`) run them on receipt without presenting, so a key reaches the PTY before the next vblank; drawing stays paced. `RUNE_KEYBOARD_DISPATCH` / `RUNE_POINTER_DISPATCH` (`immediate` or `batched`) override without a rebuild. Ignored headless, so tests can't show the difference. Benches sets both to `Immediate` in `window_app`.

## References

| Task | Reference |
|---|---|
| `Key`, `Mods`, `Command(c)`, typed text, Ctrl and dead-key quirks, `on_physical_input`, `on_modifiers` | [references/keys.md](references/keys.md) |
| IME preedit, commit and direct commits, `.ime_cursor()`, Option as Alt | [references/ime-and-option-as-alt.md](references/ime-and-option-as-alt.md) |
| `on_drag`, `press_on_down`, pointer move, hover, cursor, buttons (swipes as Back/Forward), `on_wheel`, wheel chaining, Ctrl+wheel | [references/pointer-and-wheel.md](references/pointer-and-wheel.md) |
| Copy, copy results, read, paste, Linux primary selection, ⌘C/⌘V routing | [references/clipboard.md](references/clipboard.md) |

## File map (under `crates/` in the Rune checkout)

| Topic | Path |
|---|---|
| Key routing | `rune/README.md`, "Key routing"; `rune/src/runtime/input/keys.rs` (`route_key`); `rune/src/app/options.rs` (`on_key_capture`) |
| `Key`, `KeyEvent`, `Mods` | `rune-edit/src/keys.rs` (re-exported as `rune::edit`) |
| winit to `KeyEvent` | `rune/src/window/keys.rs`, `rune/src/window/host/events/window/keys.rs`, `rune/src/input/host_events.rs`, `rune/src/input/dead_key.rs` (Linux) |
| Dispatch timing | `rune/src/window/keyboard_dispatch.rs`, `rune/src/window/pointer_dispatch.rs` |
| Physical dispatch, `on_modifiers` | `rune/src/runtime/input/physical.rs`, `rune/src/input/physical_input.rs` |
| App IME, `.ime_cursor()`, `.ime_purpose()` | `rune/src/runtime/input/app_ime.rs`, `rune-edit/src/ime.rs`, `rune/src/input/host_events.rs` (`sync_ime`), `rune/src/el/layout/pointer.rs` |
| macOS direct commits, commit then key | `rune/src/platform/ime.rs`, `rune/src/platform/ime/macos.rs`; `vendor/winit/src/platform_impl/macos_ime.rs` (repo root) |
| Wheel, Ctrl+wheel, buttons | `rune/src/input/canvas_input.rs`, `rune/src/input/host_events.rs` (`wheel_core`), `rune/src/runtime/input/gesture.rs`, `rune/src/runtime/input/pointer/wheel.rs`, `rune/src/runtime/scroll/x.rs` |
| Pointer moves, hover, held drags, cursor | `rune/src/runtime/input/pointer/` (`press.rs`, `drag.rs`, `cursor.rs`), `rune/src/runtime/input/hover.rs`, `rune/src/runtime/input/hit.rs`, `rune/src/el/layout/pointer.rs` |
| `Drag`, `PointerEvent`, `press_on_down` | `rune/src/el/handlers.rs` |
| Clipboard | `rune/src/clipboard/tx.rs`, `rune/src/clipboard/content.rs` (`CopyError`), `rune/src/clipboard/primary.rs` |
| Worked example | `rune/examples/canvas_input.rs` |
