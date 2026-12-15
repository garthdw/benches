---
name: libghostty-vt
description: libghostty-vt Rust bindings as used by Benches - threading, render state, cells and graphemes, key and mouse encoders, selection gestures, formatting, paste, scrollback, effect handlers. Use when changing session.rs or anything that talks to Terminal, instead of reading the bindings source.
---

# libghostty-vt

Verified against libghostty-rs rev `6759524` (the pin in `Cargo.toml`; libghostty-vt 1.1.0). The API is marked unstable upstream, so if the pin has moved, check anything you rely on.
Source: `~/.cargo/git/checkouts/libghostty-rs-28fee7453bdb2b25/6759524/crates/libghostty-vt/src`.

## Threading

Every type is `!Send` and `!Sync`. Benches keeps `Terminal` and everything tied to it on one actor thread per session and talks to it over channels. Effect handlers run on the thread that called `vt_write`, `reset`, `resize` or `paste`, so they need no locking. `Terminal<'alloc>` has one lifetime, for its allocator, and handlers must be `'static`.

## References

Read the one that matches the task:

| Task | Reference |
|---|---|
| `Terminal` setup, state, modes, effect handlers, clipboard replies, render hold, scrollback, building Ghostty | [references/terminal.md](references/terminal.md) |
| Reading the screen: `RenderState`, rows, cells, graphemes, styles, cursor | [references/render-state.md](references/render-state.md) |
| Encoding keys, mouse reports and focus events | [references/encoders.md](references/encoders.md) |
| Selection gestures, copying a selection, paste | [references/selection-and-paste.md](references/selection-and-paste.md) |

## File map (under `crates/`)

| Topic | Path |
|---|---|
| Terminal, scrollback | `libghostty-vt/src/terminal.rs` |
| Modes | `libghostty-vt/src/mode.rs` |
| Effect traits (`On*`), `register_effects`, `Replied`, `ClipboardMime` | `libghostty-vt/src/effect.rs`; the effects guide in `../book-src` |
| `Point`, `Coordinate` | `libghostty-vt/src/point.rs` |
| Render iterators | `libghostty-vt/src/render.rs` |
| Cells, `Screen` | `libghostty-vt/src/screen.rs` |
| `GridRef` | `libghostty-vt/src/grid_ref.rs` |
| Selection | `libghostty-vt/src/selection.rs`, `selection/gesture.rs` |
| Encoders | `libghostty-vt/src/key.rs`, `mouse.rs`, `focus.rs` |
| Paste, formatting | `libghostty-vt/src/paste.rs`, `fmt.rs` |
| Raw FFI with docs | `libghostty-vt-sys/src/bindings.rs` |
| Complete small terminal | `../example/ghostling_rs/src/main.rs` |
