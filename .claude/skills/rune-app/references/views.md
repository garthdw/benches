# Building views

```rust
col().w_full().h_full().fill(t.bg)
    .child(row().w_full().pl(cx.titlebar_inset() + 8.0).pr(8.0).py(6.0).child(chrome))
    .child(effect(TERMINAL_MARK).key("terminal").w_full().grow(1.0).min_h(0.0))
```

- Constructors: `col()`, `row()`, `el()`, `spacer()`, `text(..)`, `effect(mark)`, `text_input(&TextEdit, TextStyle)`, `hairline(color)` (a 1 pt divider painted at half height, as CSS `scaleY(0.5)`).
- `text(..)` takes `impl IntoTextStr` (`&str`, `String`, `&String`, `Box<str>`, `Cow<str>`, `Rc<str>`, `char`, `format_args!(..)`), so a helper that passes its argument on takes that too, not `Into<String>`, as `keycap` in `ui.rs` does.
- Builders: `.key .role .label .child .children .w .h .size .w_full .h_full .grow .min_h .px .py .pl .pr .radius .fill .cursor(Cursor::Text) .absolute(left, top) .pin(l, t, r, b) .scroll(ScrollSpec{..}) .clip_soft(r) .hairline()` (halve this element's thin axis at paint time).
- Window chrome: `.window_drag()` makes a press move the window and a double press zoom or minimise it as the system setting says (Benches' tab strip and sidebar titlebar); `.window_drag_only()` moves it without the double-press action; `.no_window_drag()` keeps a gap's presses. Controls inside keep theirs.
- Text truncation: `.truncate()` (end ellipsis, which Benches' pills, tab labels and titles use), `.truncate_middle()` (keeps both ends, for paths), `.truncate_head()` (keeps the end), `.truncate_middle_with(MiddleTruncate { tail_graphemes, ellipsis })` (`MiddleTruncate::default()` is `truncate_middle`; `tail_graphemes: Some(n)` keeps the last `n` graphemes whole and falls back to end truncation when they don't fit; `truncate_middle_options(MiddleTruncateOptions)` adds path-aware options) and `.truncate_fade()` (one line, no ellipsis: clipped horizontally with a 1.5 em trailing fade only when it overflows). All of them draw one line: hard line breaks inside collapse to a space, and leading or trailing ones go. Copying and accessibility keep the whole string; `.ellipsis("..")` changes the marker. `text_input` ignores them all.
- Focus builders: `.preserve_focus_on_press(true)` keeps the focused field focused when this element or its unfocusable descendants are pressed; `.focus_ring_for(key, width, offset, color)` draws a keyboard-only ring here while the element keyed `key` has focus.
- Icon-only controls need `.label(..)` (or `.help(..)`) for a screen reader; buttons, rows and tabs otherwise take their inner text. `rune inspect a11y-audit` checks a running app.
- Theme: `rune::tok::theme(dark)` has `.bg`, `.text`, `.control_off` and more.
- `Cx`: `titlebar_inset() chrome_insets() env() system_dark() accent() caret(key) zoom() layout_size(key)`. These re-run the view (and memos) on change, and Benches reads none of them:
  - `full_screen_top_inset()` (= `chrome_insets().top`): macOS points the revealed full-screen menu bar and titlebar cover at the top, else 0. `titlebar_inset()` is 0 in full screen, so the tab strip's top padding would come from this.
  - `system_reduced_transparency()`: macOS Reduce Transparency is on; `El::backdrop_blur` then draws only its fill. Benches' `background-opacity` ignores it.
  - `system_text_scale()`: the OS text-size factor, always 1.0 on macOS; the app decides whether to apply it.
  - `window_focused()`: whether the window has OS focus; only views and memos that read it rebuild when it changes. Benches keeps its own `workspace.window_focused` from `on_focus`, since non-view code (notifications, secure input) reads it.
  - `system_languages()`: the OS's preferred languages as BCP 47 tags. `rune::system_languages()` reads the same list without a `Cx`, from any thread. Neither replaces `benches_platform::system_locale`, which gives the macOS locale (`en_GB@rg=zazzzz`) that `session.rs` turns into the children's `LANG`.
- `.calibrate_baseline(true)`, inherited by descendants, moves `text` and `rich` glyphs when painting so that capitals centre on the line box. Layout, `items_baseline` and `text_input`s don't change. Benches sets it on the roots of the terminal and settings windows, and turns it off for `text` that shares a line with a `text_input` (`palette-ghost`, `find-count`).
- `text_input` carets blink at the system rate (render-side, no view commits, solid while typing and once idle for 60 s, or on Linux the desktop's `cursor-blink-timeout`, else 10 s; `rune::set_caret_blink_timeout` overrides it) and hide while the window is inactive; `.caret_blink(false)` keeps them steady. Reduced motion stops only a `CaretStyle::pulse` caret; hard blinking follows the platform's own cursor setting (macOS 15's "Prefer non-blinking cursor"). Each blink still wakes a frame while the find or palette field is focused.
- Handlers on `El`: `on_press`, `on_double_press`, `on_middle_press`, `on_background_press`, `on_drag`, `on_key`, `on_drop_files`, `on_paste`, `on_secondary_press[_local]`, `on_pointer_move[_local]`, `on_hover_change`, `on_wheel`, `on_layout[_tx]`, `on_drawn_layout[_tx]`. Handlers that take `S` are closures: `|s: &mut State, ..|`. The four press handlers take `|s: &mut State|` or `|s: &mut State, tx: &mut Tx|`; annotate both parameters, and don't write a lone `|tx: &mut Tx|`, which compiles with `Tx` as the state type and panics on the press; a handler that needs no state takes `TxHandler::any(|tx| ..)`.
- An element with both `on_drag` and `on_press` gets no `on_press` after a drag past the click slop, even released inside it. A held drag ends with a cancelled `Phase::Up` when a modal opens or the element goes.
- `on_pointer_move` and `on_hover_change` reach only the topmost element hit and its ancestors, so a pinned sibling or scrim on top blocks them from elements beneath. The cursor is the innermost hit element's that sets one.

## Layout traps

Flexbox, with defaults that differ from CSS:

- Items don't shrink (`flex-shrink: 0`): children overflow a narrow row unless they set `.shrink()`, `.grow(..)` or a truncation helper. `.shrink()` and the truncation helpers also drop the automatic minimum width.
- `.grow(g)` is `flex: g 1 0`, so a grown `.scroll(..)` under an ancestor with no bounded height collapses to 0. Bound an ancestor (`.h(..)`, `.h_full()`) and put `.min_h(0.0)` on every column between.
- `.w_fit()` or `.self_start()` items aren't clamped to their parent: add `.max_w_full()` or `.max_h_full()`.
- Text is one line until `.wrap()`. Borders take no layout space unless `.border_layout()`.
- `.items_center()` and `.center_y()` are both the cross axis (`align-items`), so in a `col()` they centre horizontally; `.justify_center()` is the main axis, `.center()` both, `.self_center()` one child's cross axis. `.align` and `.align_y` only move text inside a text node.
- Alignment stops at each container: a wrapper stretched taller than its child pins the child to its start unless the wrapper centres it too.

## Layout reads

`cx.layout(key)`, `layout_size` and `layout_with` give an element's laid-out rect unscrolled; `cx.window_layout(key)` and `window_layout_with` give it after scrolling. Each returns `None` until the element has been laid out, and the read itself is what makes the view run again:

- Within a commit the view re-runs while something it read moved, at most 2 more times (`PASSES`). A key it didn't ask for doesn't count, so **read every key before giving up on a missing one**: a `?` or `collect::<Option<_>>()` over lazy reads stops at the first `None`, registers one more key per pass and can settle with stale areas. `List::spans` in `reorder.rs` reads them all first for this reason.
- After a scroll moves what a window read gives, the view commits again in that same frame, before painting (once a frame).
- Commits caused only by layout reads or `on_layout` stop after 4 in a row (`ECHOES`), until something else commits or a scroll moves.

## Performance

Performance rules from Rune's `AGENTS.md`: use `Cx::layout_size` or `Cx::layout_with` rather than whole rects, so scrolling doesn't rebuild the view; use `virtual_rows` (row content built inside its closure) or `memo` for long lists; bound every cache in entries and bytes.

A view re-run that rebuilds a node identical to the last commit's (same `NodeId`, every painted and hit-tested field equal, same cached text layout) keeps its paint epoch, so `PaintKeep` (the `retained-paint` feature, which Benches enables) copies it without a `memo`; nodes with inputs, live bindings or `LiveText` always repaint, and a size, scale or blend-mode change repaints everything. `rune::Selector` (state-owned, one entry; `get(compute)` or `get_or_compute(key, compute)`) recomputes only when its key or a `Tracked` input it read changes; `Tracked::token` gives a `Copy` `TrackedToken` whose `record()` registers the read inside a `memo` region. Benches uses neither.
