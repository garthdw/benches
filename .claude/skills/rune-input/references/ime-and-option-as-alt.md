# IME and Option as Alt

## IME

- `.ime_cursor()` on the element you draw as the caret: while drawn and no text field has focus, the window (when focused) enables its input method and places the candidate window at that element's rect.
- `App::on_ime` gets `Ime::Preedit(String, Option<(usize, usize)>, Vec<Clause>)` (empty ends it; match with `..`), `Ime::Commit(String)`, `Ime::Select(Range<usize>)` (reconversion of committed text; a terminal can ignore it), `Ime::Enabled`, `Ime::Disabled`. Return true if taken. Native windows only.
- The window drops an empty `Preedit` or `Commit` outside a composition, and a repeated `Enabled` or `Disabled`, so `on_ime` hears an empty `Preedit` only when it closes a composition. A headless `Runtime::ime` call skips that filter, so still ignore an empty `Commit`.
- Plain typing still arrives once, as `Key::Text`. `Commit` only carries what the IME composed, plus, on macOS, text an input method inserts for a key without marked text when it differs from the key's own characters (full-width punctuation such as `，` for `,` from a Chinese input method): that key arrives as `Ime::Commit` and never as a key event. Keys with ⌘ or Ctrl, and Option under `.ime_option_as_alt(true)`, are never taken this way (`platform/ime.rs`, `should_direct_commit`).
- macOS: text inserted outside a key press (Emoji & Symbols, dictation, the press-and-hold accent popover) arrives as `Ime::Commit`.
- macOS: a key that ends a marked-text composition and isn't consumed by it (Space, punctuation or digits after a Vietnamese Telex word, Return, Tab, arrows) arrives as `Ime::Commit` followed by that key as its own `Key` event, so the terminal must write the commit before the key. Chinese and Japanese input methods that consume Space or Return to commit send no extra key.
- A Rune focus change while the window is composing, or with a dead key pending, has the host cancel the input method's composition and resets the dead key (`ime_sync_step` in `input/host_events/ime.rs`), as moving between fields does.
- A mouse press anywhere in the window commits the composition: `on_ime` hears `Ime::Commit` with the last preedit before the press's own handlers (`on_drag` included) run, so text goes to the program ahead of a mouse report. It also clears a pending dead key.
- `Ime::Disabled` mid-composition (the caret's input method turned off, or the input source switched) first sends `on_ime` an empty `Preedit`, and Return, Escape and key releases reach `on_key` again.
- Toggling `.ime_cursor()` off cancels a composition, so keep it stable. Programs hide the cursor while redrawing, so remember the last caret position rather than dropping the element.
- `.ime_purpose(ImePurpose::Terminal)` beside `.ime_cursor()` advertises the caret as terminal input to Wayland's `zwp_text_input_v3` (KDE's virtual keyboard then drops its hold-for-accents popup, so key repeat works, with composition still available). Ignored elsewhere; resets to `Normal` when a field takes the input method. Benches sets it on its caret.
- `El::text_geometry` is for a `text_input` field whose text the app draws itself; it does nothing on an `.ime_cursor()` caret, whose candidate window follows the caret element's rect.
- Linux, with nothing to work around: on X11/XIM the first key after the input method turns on enters preedit, and on Wayland `zwp_text_input_v3` survives seat capability changes (a virtual touch device going away).
- When the window goes inactive mid-composition, `on_ime` hears `Ime::Commit` with the last preedit (`Runtime::finish_composition`), as a browser keeps it; the composition is not discarded.

## Option as Alt

`.ime_option_as_alt(true)` beside `.ime_cursor()` sets winit's `OptionAsAlt::Both` while that caret has the input method (off again when a field takes it). Option and a key, dead keys such as ⌥E and ⌥U included, then arrive as that key with `mods.alt` and `tx.key_base()` its character, instead of the composed character or marked text. Benches always sets it on the terminal caret, so keep `.ime_cursor()` stable rather than toggling it on Option.
