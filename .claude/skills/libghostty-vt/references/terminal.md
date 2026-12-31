# Terminal essentials

- `Terminal::new(cols, rows)`, `vt_write(&[u8])`, `resize(cols, rows, cell_w_px, cell_h_px)` (reflows), `reset()`.
- Setup chain: `set_scrollback_max_lines(Some(n))`, `set_terminfo_name`, `set_default_fg_color`, `set_default_bg_color`, `set_default_cursor_color`, `set_default_cursor_style`, `enable_default_cursor_blink`, `set_default_color_palette`. Boolean options are named `enable_*` or `allow_*` (`enable_title_report`, `allow_kitty_image_from_file`).
- State: `mode(Mode::X)`, `active_screen() -> Screen::{Primary, Alternate}`, `is_mouse_tracking()`, `viewport_active()`, `mouse_shape()`, `title()`, `pwd()`, `total_rows()`, `scrollback_rows()`.
- Modes: `mode::Mode::{BRACKETED_PASTE, ALT_SCROLL, FOCUS_EVENT, NORMAL_MOUSE, BUTTON_MOUSE, ANY_MOUSE, SGR_MOUSE, ALT_SCREEN_SAVE, ...}`.

## Effects

- One handler per terminal: a `'static` type implementing any of the `effect::On*` traits (`OnPtyWrite, OnBell, OnRenderHold, OnEnquiry, OnXtversion, OnTitleChanged, OnPwdChanged, OnSize, OnColorScheme, OnDeviceAttributes, OnClipboardWrite, OnClipboardRead, OnDesktopNotification, OnProgressReport, OnProgramStatus, OnSemanticPrompt, OnReset, OnResizeWindow, OnUnknownSequence`). Each method takes `&mut self, terminal: &Terminal<'_>` plus the effect's arguments.
- `terminal.register_effects(handler)?.with_on_bell()?.with_on_pty_write()?…`: implementing a trait registers nothing; each `with_on_*` does. Calling `register_effects` again replaces the handler and clears every registration, so Benches registers once (`SessionEffects::install` in `crates/benches-core/src/effects.rs`) and applies a reloaded config by mutating the handler.
- `terminal.effect_handler::<H>()` / `effect_handler_mut::<H>()` borrow it back (`Err(InvalidValue)` for another type or none). State the actor reads between writes lives in the handler.
- The `&Terminal` a handler gets is a borrowed view with no handler attached: read state from it (`cols()`, `pwd()`), but `effect_handler` on it fails.
- Query effects return the answer: `on_xtversion`/`on_enquiry` return `Option<&'t [u8]>` tied to the terminal borrow (a `'static` slice works, a slice of `self` doesn't); `on_size`, `on_color_scheme` and `on_device_attributes` return `Option<…>`. An unregistered query goes unanswered.
- `on_resize_window` returns `Option<SizeReportSize>`: the terminal is resized to it before the rest of the write is handled, and `None` ignores the request. Benches doesn't register it.
- Clipboard handlers must return `effect::Replied`, which only `request.reply(..).finish()` makes, so every request is answered inside the call. The reply is written synchronously, re-entering `OnPtyWrite` on the same handler, so finish all work on `self` first and make `finish()` the last expression. Any read error answers OSC 52 with an empty clipboard. Registering `OnClipboardRead` also turns on Kitty paste events (mode 5522), whose follow-up read arrives with `granted()` set.
- A new title is only readable once the write that set it returns, so flag it in the handler and read `title()` after `vt_write`.
- `OnRenderHold::on_render_hold(&mut self, term, held)`: synchronized output. Capture the finished frame when a hold begins, or a constantly redrawing program looks frozen. Holds can be ignored when live content matters, such as during scrolling or selection. A panic in any handler aborts the process.

## Scrollback

`terminal.scroll_viewport(ScrollViewport::{Top, Bottom, Delta(isize), Row(usize), DeltaPrompt(isize)})`; negative `Delta` is up. `scrollbar()` has no change notification, so poll and diff per frame or write batch.

## Build

The `vendored` feature, which Benches enables, builds Ghostty from source through Zig (0.17.x on `PATH`). `libghostty-vt-sys/build.rs` pins the source (`GHOSTTY_COMMIT` and the SHA-256 of GitHub's archive of it), downloaded into `OUT_DIR`. A `[target.*.ghostty-vt]` table in `~/.cargo/config.toml` skips that build and links whatever library it names, even one that doesn't match the pin. The Zig mode follows Cargo's `opt-level`, so a release build with debug info still links an optimized Ghostty; `LIBGHOSTTY_VT_SYS_OPTIMIZE=Debug` keeps the integrity checks. `GHOSTTY_SOURCE_DIR` uses a local checkout. Without `vendored`, the build links an installed libghostty-vt through `pkg-config` or `GHOSTTY_DIR`.
