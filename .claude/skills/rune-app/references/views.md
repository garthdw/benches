# Building views

```rust
col().w_full().h_full().fill(t.bg)
    .child(row().w_full().pl(cx.titlebar_inset() + 8.0).pr(8.0).py(6.0).child(chrome))
    .child(effect(TERMINAL_MARK).key("terminal").w_full().grow(1.0).min_h(0.0))
```

- Constructors: `col()`, `row()`, `el()`, `spacer()`, `text(..)`, `effect(mark)`, `text_input(&TextEdit, TextStyle)`, `hairline(color)` (a 1 pt divider painted at half height, as CSS `scaleY(0.5)`).
- Builders: `.key .role .label .child .children .w .h .size .w_full .h_full .grow .min_h .px .py .pl .pr .radius .fill .cursor(Cursor::Text) .absolute(left, top) .pin(l, t, r, b) .scroll(ScrollSpec{..}) .clip_soft(r) .hairline()` (halve this element's thin axis at paint time).
- Focus builders: `.preserve_focus_on_press(true)` keeps the focused field focused when this element or its unfocusable descendants are pressed; `.focus_ring_for(key, width, offset, color)` draws a keyboard-only ring here while the element keyed `key` has focus.
- Theme: `rune::tok::theme(dark)` has `.bg`, `.text`, `.control_off` and more.
- `Cx`: `titlebar_inset() chrome_insets() env() system_dark() accent() caret(key) zoom() layout_size(key)`. Newer ones, which re-run the view (and memos) on change; Benches reads none yet:
  - `full_screen_top_inset()` (= `chrome_insets().top`): macOS points the revealed full-screen menu bar and titlebar cover at the top, else 0. `titlebar_inset()` is 0 in full screen, so the tab strip's top padding would come from this.
  - `system_reduced_transparency()`: macOS Reduce Transparency is on; `El::backdrop_blur` then draws only its fill. Benches' `background-opacity` ignores it.
  - `system_text_scale()`: the OS text-size factor, always 1.0 on macOS; the app decides whether to apply it.
- `text_input` carets blink at the system rate (render-side, no view commits, solid while typing, under reduced motion and after 60 s idle) and hide while the window is inactive; `.caret_blink(false)` keeps them steady. Each blink still wakes a frame while the find or palette field is focused.
- Handlers on `El`: `on_press`, `on_press_tx`, `on_double_press`, `on_drag`, `on_key`, `on_drop_files`, `on_paste`, `on_secondary_press[_local]`, `on_pointer_move[_local]`, `on_hover_change`, `on_wheel`, `on_layout[_tx]`, `on_drawn_layout[_tx]`. Handlers that take `S` are closures: `|s: &mut State, ..|`.
- An element with both `on_drag` and `on_press` gets no `on_press` after a drag past the click slop, even released inside it. A held drag ends with a cancelled `Phase::Up` when a modal opens or the element goes.
- `on_pointer_move` and `on_hover_change` reach only the topmost element hit and its ancestors, so a pinned sibling or scrim on top blocks them from elements beneath. The cursor is the innermost hit element's that sets one.

Performance rules from Rune's own guide: use `Cx::layout_size` rather than whole rects, so scrolling doesn't rebuild the view; use `virtual_rows` or `memo` for long lists; bound every cache in entries and bytes.
