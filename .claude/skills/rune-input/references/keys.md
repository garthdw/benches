# Key events and physical input

## Key events

`KeyEvent { key: Key, mods: Mods }`.

- `Key`: `Text(String)`, `Enter, Backspace, Delete, Left, Right, Up, Down, Home, End, PageUp, PageDown, Insert, PrintScreen, ScrollLock, Pause, Escape, Tab, Function(u8), ContextMenu, Modifier{..}` (a modifier pressed or released on its own, only sent if the app opts in with `App::modifier_keys`), `Media(MediaKey)` (only with `App::media_keys`), `BrowserBack`, `BrowserForward` (dedicated keys, always sent; text fields ignore them, so with nothing focused they reach `on_key`), `CapsLock`, `NumLock`, `ModeChange`, `GroupNext`, and `Command(char)`. `Key` is `#[non_exhaustive]`, so a `match` needs a `_` arm.
- `Command(c)` is any character typed with ⌘ (letter, digit, punctuation), lowercased. With Shift the character follows the layout (⌘⇧7 is `Command('&')` on US, `Command('/')` on German), so match shifted shortcuts on `tx.physical_key()`. Exception: ⌘Space arrives as `Text(" ")` with `mods.cmd`.
- `Text` carries what the layout typed (the native key event's `text_with_all_modifiers`) unless that is empty or a control character, or the key is a chord (on macOS ⌘ or Ctrl held; elsewhere ⌘, Ctrl or Alt, but not Ctrl with Alt, which is AltGr), so Space is `Text(" ")` on most layouts but Shift+Space on a Persian layout is `Text("\u{200C}")`. With `.ime_option_as_alt(true)` `rune-window` hands Rune the characters without Option, so ⌥Space is `Text(" ")` with `mods.alt`.
- Off macOS, Alt+letter without Ctrl is a chord: it never types into a focused field and reaches `on_key`.
- Off macOS, Shift+Insert is a paste: with nothing focused it still reaches `on_key` as `Key::Insert` with `mods.shift` first, and only if that declines does Rune paste to a root `on_paste`. A focused field pastes instead.
- `Mods { shift, cmd, alt, ctrl, logo }`. On macOS `cmd` and `logo` are both ⌘.
- During a key handler: `tx.physical_key() -> Option<PhysicalKeyCode>`, `tx.key_base() -> Option<char>` (the character under the current layout with no modifiers), `tx.key_repeat()`, `tx.mods()`, `tx.input_time()`, `tx.key_modifier_state()` (Caps, Num and Scroll Lock, AltGr, Hyper and XKB Meta, which `Mods` leaves out). `El::on_key_up` hears releases (logical key; a root handler gets unclaimed ones); an `on_physical_input` that takes a release hides it from `on_key_up`. During a composition only releases of keys the input method took are dropped.
- With Ctrl held, `rune-window` on macOS reports the logical key as the shift-only character (`create_key_event` takes `charactersIgnoringModifiers` when ⌃ or ⌘ is held), so ⌃2 arrives as `Key::Text("2")` with `mods.ctrl`, not `Command`. ⌃⌘ combos are `Command`.
- A dead key that types nothing (`Key::Dead` with no text) maps to **no logical event at all**, so `on_key` never runs for it. A dead key that carries text (a second dead key on Windows, `'` then `'` typing `''`) arrives as `Text` unless a chord modifier is held. While `.ime_cursor()` has the input method, macOS composes dead keys as IME preedit and commit instead.
- macOS: holding a `MenuItem::keys_first` shortcut repeats it through the window's key routing first, without AppKit flashing the menu title, but only for Tab and arrow, Home, End, Page Up and Page Down equivalents (and not for an item whose shortcut System Settings replaced). Printable equivalents, such as Benches' Reload Config chord, repeat through AppKit (`native_menu/repeat_macos.rs`).
- On Linux, an Escape that cancels a pending dead key or Compose sequence is swallowed: no `on_key`, `on_key_up` or `on_input_key` hears it, so the terminal gets no ESC for it. A pending dead key is also reset on focus changes and IME toggles.

## Physical input

`El::on_physical_input(|s, &PhysicalInput, tx| -> bool)`, with variants `Key { key, mods, pressed, repeat, text, consumed_mods }` (`text` the layout's characters, `None` for a release or a dead key not yet composed), `Modifiers(Mods)`, `FocusLost`.

**It is only offered to the focused element's handler** (`offer_physical` uses `focus.path()`). On a root element with nothing focused it never fires. `tx.key_base` isn't set for this handler. Taking a key there also takes keys a menu item or window action is handing back (⌘W/⌘M under `App::standard_menus`, `keys_first` items, Alt+F4, Alt+Space), so a raw-key consumer such as a terminal should return false when `tx.key_fallback().is_some()`.

## Held modifiers

`App::on_modifiers(|s, Mods, tx|)` hears the held modifiers each time they change, wherever focus is and whether or not anything takes the key, and none held once the window loses focus. It runs after the key's own routing in the same dispatch and can't take the key. Call `tx.live_only()` if the view reads nothing that changed. Every host, the native window included, gets it through `RuntimeConfig` (`app/config.rs`), so a modifier-held reveal needs neither `App::modifier_keys` nor `Key::Modifier`. A headless test can send a modifier change on its own with `Runtime::physical_key_input_with_modifier(event, None, None, None)` (`key: None`; the last argument a layout-level override such as `Modifier::AltGraph`) and read `Runtime::held_mods()`.
