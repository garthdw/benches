# Headless CLI

Rune intercepts these flags on the app binary and renders with no window. The compositor still runs, on the same native Metal backend as the window. Rune has retired wgpu (`wgpu-metal-fallback` is a no-op alias), so native Metal is the only macOS backend and `RUNE_GPU_BACKEND=wgpu` fails with `GpuBackend::Wgpu requires Rune's wgpu-metal-fallback feature on Apple targets`. Between `37278d5` and `1a3acd4` (debug build, macOS, Metal) all 31 `SCENES` snap byte-identical. Rune parses these flags only where `dev_tooling_enabled()` holds: a debug build with Rune's `devtools` feature, which Benches enables, or a release build with Benches' `tooling` feature. Otherwise every argument goes to the app and a real window opens. Snaps are encoded through Rune's `png` feature, which Benches also enables.

Unlike a test `Runtime::new`, a headless run builds the runtime from the `App`, so `poll`, `on_key`, `setup` and the `App` hooks (`on_focus`, `on_modifiers`, `on_ime`, `on_visibility`, `modifier_keys`) all apply; a script's `{"focus": false}` reaches `on_window_focus`.

```sh
cargo run -- --snap "$SCRATCH/out.png" --scene fixture --size 960x640 --scale 2
```

| Flag | Use |
|---|---|
| `--snap out.png` | Render offscreen at `--at SECONDS`, or `--at mark:NAME` (`mark:NAME+0.5`) for a script mark's time |
| `--scene NAME`, `--list-scenes` | Start from an `AppSpec::scenes` entry. A scene can call `rune::scene_window(SharedWindowSpec)` to open a shared window for `--window`; Benches' extra windows use `rune::open_window`, not shared windows |
| `--chrome` | Paint the macOS traffic lights and their 4 pt clearance box onto the frame, and print each element overlapping them (Benches' sidebar and tab strip sit under them) |
| `--crop KEY\|x,y,w,h` | Crop `--snap`, `--video`, `--out` or `--strip` to an element's key or path, or a rect in points |
| `--size WxH`, `--scale N`, `--theme dark\|light` | Viewport in points, device scale (default 2), appearance |
| `--script FILE.json` | Replay timestamped input |
| `--tree out.json` | Element tree with animated values. Its `"warnings"` list key warnings and layout overflow (`overflow: PATH Npt past its parent`, as `Runtime::overflow_warnings`); at `--size 240x200` Benches' tab strip tabs overflow, at 960x640 nothing does. `rune::tooling::set_tree_hook(f)`, `f: Fn(&mut rune_json::Value)` (Rune's own JSON type, not `serde_json`'s), edits each tree before it's written, to attach app state. An element also lists its resolved `effectiveFill` and, when one shows, its `outline` (`{color, width, offset}`: a focus ring or `El::outline`) |
| `--tree-at T1,T2,...` | Also write `out.<i>.json` at each time (seconds or `mark:NAME±S`) in one run; needs `--tree` |
| `--settle` | Before each captured frame (`--snap`, `--tree`, and every `--video`, `--out`, `--strip` or `--frames` frame, honouring `--start` and `--every`), run up to 3 zero-dt layout passes, then wait for `App::settle_ready(timeout, \|state\| …)` if the app set one (Benches doesn't): zero-dt frames that drain `AppHandle::update`s until it holds or times out, per frame. With a custom `Compositor` (Benches' grid) the wait comes after the compositor renders, and up to 256 more zero-dt compositor passes run while it calls `Frame::request_redraw`. A timeout warns on stderr per frame plus an end-of-run summary, and `--tree` records `"settle"` |
| `--window KEY`, `--list-windows` | Capture the window keyed `KEY` (`--list-windows` lists them); with it, `--script` keys, focus and pointer capture resolve in that window only, so a missing key fails instead of hitting the main window. An event's own `"window"` picks another |
| `--font-smoothing MODE` | Override the app's `FontSmoothing` (`system`, `on`, `off`, `windfoil`, …). Headless keeps `On` even on a host with `AppleFontSmoothing = 0`, so Rune-drawn text can differ from that host's window. Benches' terminal glyphs come from its own rasteriser and ignore it |
| `--frames N --fps 60 --start S --out DIR` | Dump frames |
| `--video OUT.mp4 --start S --duration D` | Encode frames with `ffmpeg`. With `--realtime` and `--script` it films a real shell; `scripts/film` wraps that with an isolated home |
| `--strip out.png --crop x,y,w,h --every K` | Tile dumped frames; repeat `--crop` for several areas |
| `--trace out.jsonl` | Per-frame rects and motion |
| `--pointer`, `--keys [CORNER]` | Draw presses or keycaps on dumped frames; only in builds with Benches' `keys-overlay` feature |
| `--realtime` | Hold frames to the wall clock, print `rune-mark NAME T`, run `on_ready` after frame one |

Flags also take `--flag=value`; a switch such as `--settle` refuses a value. Every flag has a `--rune-` alias (`--rune-snap`), and everything after `--` goes to the app untouched. An unprefixed flag that makes the run headless prints a one-line `rune: running headless because …` note on stderr. `--until-idle SECS` stops a capture after that long at rest and `--max-duration SECS` caps it, and `--clip-out FILE.json` writes a sidecar with the clip's sizes, marks and frame times; all three are experimental.

A headless run calls `on_quit` and waits for `on_quit_cleanup` before it exits, a failed script included.

`--help` on the binary prints the full list.

## `--script`

`--script` takes a JSON array or `{"events": [...]}`. Each event has `t` (seconds). `t`, `hold`, `gap`, `every`, `hover` and `wait_s` must lie in 0 s to a day, and a `drag`'s `dur` at most 600 s; anything else stops the run naming the field. Forms confirmed:

- `{"focus": false}`, `{"menu": "item"}`, `{"reopen": true}`, `{"open_url": "myapp://..."}`, `{"close_request": true}`, `{"quit_request": true}` (optional `"reason"`: `user`, `update`, `session_end`, `unknown`)
- `{"focus_key": K, "ring": true}` focuses an element
- `"window": KEY` on an event, or `{"type": "window", "key": KEY}` on its own, switches the window later events go to
- `{"physical": "alt+e", "repeat": false}`: press, release, then modifiers up
- `{"hold": "alt"}` until `{"hold": ""}`. A held ⌘ is `"cmd+logo"`: the UI reads `cmd` and the terminal reads `logo`, and unlike a real key `"cmd"` sets only the first, so links don't hover
- `{"type": "mark", "name": N}`, `{"type": "shortcut", "chord": "cmd+space"}`
- `{"type": "type", "text": "ls", "every": 0.035}` types one `Key::Text` per character, `every` seconds apart; put the next event after the last character. It types into whatever has focus and ignores `"key"`, so `tap` or `focus_key` the field first
- `{"type": "key", "name": "Enter", "cmd": true}` (modifiers `shift`, `ctrl`, `alt`, `logo`, `cmd`; `"repeat": true`; `"type": "key-up"`); a one-letter name with `cmd` is `Key::Command`. `"code"` adds the physical key, as a shortcut key (`"7"`) or a W3C `KeyboardEvent.code` name (`"KeyE"`)
- `{"paste": "text"}`, or `paste` content `{"text", "html", "rtf", "png", "formats"}`, where `formats` maps custom MIME types to a string, a byte array, or `{"text"}`/`{"bytes"}`
- `{"clipboard": …}` (same content forms) seeds an in-memory clipboard for the app's next read, without pasting; in a real window it swaps the OS clipboard for that in-memory one
- `{"drop_files": {"paths": [...], "key": K}}` (or `"at": [x, y]`) hovers then drops; `{"drag_files": …}` only hovers, `{"drag_files": "leave"}` leaves
- `{"type": "ime", "commit": "…"}` or `{"type": "ime", "preedit": "…", "cursor": [start, end]}`; an empty preedit ends the composition
- Pointer: `{"t": 0.5, "type": "move", "key": "project-1"}` (or `"x"`, `"y"` in points) hovers an element, so a hover state snapshots with `--snap --at 1`. Also `down`, `up`, `tap`/`click`, `double-click`, `drag`, `wheel`, `scroll`, `secondary-click`, `pointer-leave`, `"button": "middle"`. Pointer events also take pen fields (`pointer`, `pressure`, `tilt_x`, `tilt_y`, `twist`, `eraser`, `barrel`).
- `{"type": "drag", "key": "tab-1", "to": "tab-3"}` drags to the `to` element's centre as measured at drag start (instead of `dx`/`dy`; not both).
- `"wait_s": 2` on any keyed event (pointer, `drop_files`, `focus_key`) makes a headless run pump zero-dt frames, clock stopped, until the key mounts, failing with `script: no element with key … after … s`. Use it for elements that appear after off-thread work, such as plugin palette rows. `{"type": "wait", "key": K, "wait_s": 2}` only waits, sending no input; a keyed event without a `"type"` is a tap. `--window-script` ignores both.
- The rest: read `src/tooling/script.rs` for exact field names.

## `--window-script`

`--window-script FILE.json` takes the same events, but a real window replays them on the wall clock from its first drawn frame, and drops the system's pointer events meanwhile. It can't combine with any headless flag; `--scene` and `--window KEY` still apply. It prints `rune-script-window KEY`, `rune-mark NAME T ELAPSED` and `rune-script-done T ELAPSED`, or `rune-script-error T ELAPSED WHY` and stops (a missing key, an event a window doesn't replay, or no frame within 10 s). The window stays open after the script ends.

Events go in through `script_input`, as a headless run's do, so the OS path before them is untested. `window`, `menu`, `shortcut`, `reopen`, `open_url`, `open_files`, `close_request`, `quit_request`, `power`, `clipboard_change`, resizes and file dialogs are not replayed and end the script with an error. A `clipboard` step is replayed.

Benches reads `config.toml` and `state.json` from `$XDG_CONFIG_HOME/benches` (else `~/.config/benches`), and a real window restores the saved projects and starts their tabs. Point both `HOME` and `XDG_CONFIG_HOME` at an empty scratch folder, with a `config.toml` whose only tab is the shell (the default first tab runs `claude` when it's installed) and an empty `.zshrc`:

```sh
HOME="$SCRATCH/home" XDG_CONFIG_HOME="$SCRATCH/home/.config" target/debug/benches --window-script "$SCRATCH/live.json"
```

## `--inspect-socket`

`--inspect-socket PATH` (or `RUNE_INSPECT_SOCKET`; the same builds as the headless flags) serves newline-delimited JSON-RPC 2.0 on an owner-only Unix socket, to look at and drive a running app step by step instead of scripting it ahead. It targets the real window, or a headless run with `--realtime`, `--duration` or `--max-duration`, and can't combine with the one-shot capture, script or listing flags. `--inspect-background` keeps driven windows from activating. A real window needs the same `HOME` and `XDG_CONFIG_HOME` isolation as above.

The client is `rune inspect --socket PATH` (from `crates/rune-cli`) with `hello`, `windows`, `tree`, `tree-diff`, `a11y-audit` (WCAG 2.2 AA checks), `action`, `input`, `snap OUT.png`, `wait --key K`, `clock` or `call`. `input` takes `--script` events and runs them all at once, ignoring the gaps between their times, unless the raw call sets `"paced": true`.
