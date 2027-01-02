---
title: Architecture
description: How Benches turns a shell's output into a drawn terminal, how its crates fit together, and why it works that way.
page_type: concept
weight: 120
---

# Architecture

Benches is a Cargo workspace. The UI is the root `benches` package, built on [Rune](https://github.com/anomalyco/rune). Terminal emulation is Ghostty's libghostty-vt, which `benches-core` wraps. Core doesn't depend on Rune's UI, so a second frontend could reuse it. Below the UI, only `benches-font` uses a part of Rune, its standalone SVG renderer. Its `Waker` is the same type as Rune's.

## Crates

| Crate | Holds |
|-------|-------|
| `benches` (root) | The windows, each with its `state`, their views and what runs commands: `main`, `app`, `cli`, `state`, `actions`, `windows`, `view`, `input`, `secure_input`, `drag`, `palette`, `palette_state`, `plugins`, `commands`, `panel`, `docking`, `find` and `scenes`. |
| `benches-core` (`core.rs`, which also holds `LogErr`) | `session`, `actor`, `effects`, `glyph_protocol`, `protocol`, `grid`, `terminal_input`, `link`, `search`, `images`, `config`, `history`, `process` and `plugins`: discovery, manifest checks, `requires` probing and the oneshot and persistent runners. |
| `benches-font` (`font.rs`) | `font`, `coretext`, `swash`, `colr`, `constraint`, `sprite`, `glyph`, `vg` and `nerd_font_table`, with `DEFAULT_FONT_FAMILY` and the `Fnv` hasher. |
| `benches-model` (`model.rs`) | The projects and what can be done in them, shared by every window: `workspace`, `fleet`, `dock`, `config` (the one that Benches starts from), `keymap`, `row_icons`, `action`, `contributions`, `jump` and `work`. It knows nothing of one window's `State`. |
| `benches-render` (`render.rs`) | `TerminalCompositor`, which draws a terminal with its own GPU pass, `cell.wgsl`. It reads the app through its `TerminalSource` trait. |
| `benches-settings` (`settings.rs`) | The settings window, with its About page in `about.rs`. It reaches the other windows only through `Fleet`. |
| `benches-widgets` (`widgets.rs`) | `ui`, `reorder` and `split`: the theme, controls, draggable lists and split layouts that views share. They know nothing of the app's state. |
| `benches-command` (`command.rs`) | Running cancellable commands and ending their process groups, shared by `benches-core` and `benches-plugin` without pulling desktop OS dependencies into plugins. |
| `benches-platform` (`platform.rs`) | OS services behind one API. See [Platforms](#platforms). |
| `benches-plugin` (`plugin.rs`) | The [plugin manifest and protocol](plugins/reference.md) as serde types, plus `strip_escapes` and `abbreviate_home`, shared by the host and plugins written in Rust. |
| `plugins/worktrunk` (`benches-worktrunk`) | The bundled `worktrunk` plugin, which runs `wt list` and `wt switch --create`. It depends only on `benches-plugin`. |
| `plugins/places` (`benches-places`) | The bundled folder provider, from `to` bookmarks then `zoxide query --list`. |

The crates live in `crates/`, and the bundled plugins in `plugins/`, each with its `plugin.toml`. `scripts/bundle` and `scripts/install-linux` install every folder under `plugins/`.

Dependencies run one way, from the UI down to core:

```mermaid
flowchart LR
  ui["app, view, input, render"] --> session --> actor --> protocol --> grid["grid, terminal_input"]
```

Across crates, `benches` depends on `benches-render` and `benches-settings`. `benches-settings` depends on `benches-model`, which depends on `benches-widgets`. All five depend on `benches-core`, which depends on `benches-command`, `benches-font`, `benches-platform` and `benches-plugin`. `benches-plugin` also depends on `benches-command`, keeping plugins free of desktop OS dependencies. The font, platform and command crates depend on neither core nor each other, and the font crate stays free of libghostty.

Within `benches`, `benches-model` and `benches-widgets`, modules don't import each other in a circle, directly or through others, and `.github/check-import-cycles` fails when they do. Two ways to break a cycle: move what both modules need into a module below them, or have the upper one register a hook, as the windows do on `Fleet`. Test code, `main` and `scenes` may import anything.

## From the shell to the screen

Data flows one way, from the PTY to the screen, and each `Session` owns its own threads:

```mermaid
flowchart TB
  shell[Shell] <--> pty[PTY]
  pty -- reader thread --> channel[Bounded channel]
  channel --> actor["Actor thread<br>owns the Terminal"]
  actor -- "publishes Arc#lt;Grid#gt;, calls Waker" --> poll["UI thread: poll()<br>compares generation"]
  poll --> compositor["TerminalCompositor<br>draws quads"]
```

- **`session.rs`** (in `benches-core`) holds the PTY, the process and the `Session` handle. The actor thread itself is in `actor.rs` (`Actor`, `ResizeDebounce`, `Titles`, `Publisher`).
- **`clipboard.rs`** holds a clipboard read until the UI answers it. libghostty-vt doesn't say whether OSC 52 or OSC 5522 asked, so `ClipboardRequest` works it out from its busy reply, and answers in the same protocol. The UI (`src/actions.rs`) reads the types that the program wants one after another, within one size limit.
- **`effects.rs`** holds `SessionEffects`, the terminal's one effect handler. It covers the terminal's replies to the program (queries, OSC 52) and what the program reports (title, folder, bell, notifications, progress, OSC 133 commands). The actor drains it after each write.
- **`glyph_protocol.rs`** answers the Glyph Protocol, with which a program registers its own icons. libghostty-vt implements an older version, which it leaves off by default. When off, it drops the messages without a report, and when on, it doesn't share the glyphs. So `Claim` changes one byte of each message in the output, and libghostty-vt then reports it to `SessionEffects` as an unknown sequence, in order with the rest. Each `Grid` carries the registered glyphs.
- **`osc.rs`** finds the OSC sequences in the raw output that the two modules below read, which need what libghostty-vt doesn't report. It makes one pass for all of them, so add a sequence to its `Osc` enum instead of searching the output again.
- **`pointer_shape.rs`** tracks whether the program picked the pointer's shape (OSC 22). libghostty-vt holds the shape, but not whether a program asked for it. `TerminalInput::pointer_shape` gives the result, and `shape_cursor` in `view.rs` maps it to a cursor.
- **`prompt_click.rs`** reads how the shell wants to hear of a click at its prompt (`click_events` and `cl` in OSC 133), which libghostty-vt doesn't report. `TerminalInput::click_prompt` acts on it.
- **Threads**: libghostty types are `!Send`, so a `Terminal` must stay on its actor thread. Everything else talks to it through `Msg` over a channel. `protocol.rs` holds `Msg`, `Event` and `Visibility`. The UI only sees immutable `Arc<Grid>` snapshots, swapped into a mutex slot, with a `generation` counter for change detection.
- **`grid.rs`** is the snapshot side: `Grid` and `Cell`, `GridBuilder` (which reads the render state into a `Grid`), `Presentation`, `Metrics`, `Surface` and `Scrollbar` with its fade, plus `new_terminal`, `apply_theme` and the `FRAME` publish interval.
- **Reading**: the reader thread reads the PTY without blocking and gathers output into batches. macOS hands output over about 1 KB at a time, and a flooding program refills the PTY within microseconds. So the thread retries an empty read a few times before it sleeps. Sleeping on each refill would drain a flood in step with the program, at half the speed. It only gathers after a full 1 KB read, which only a flood produces, so an echoed key reaches the terminal at once.
- **Back-pressure**: PTY output goes through a bounded channel, and `FRAME` caps publishing, so output floods can't stall the UI. Publishing also respects libghostty's render hold (`OnRenderHold`).
- **Spawning** uses `benches_platform::open_pty`, plus `login_tty` in `pre_exec`. Only async-signal-safe calls may run between fork and exec, because the app has many threads. Every file descriptor that the app opens must be close-on-exec from the start, or another thread's child inherits it.
- **Reported folder**: after an `OnPwdChanged` effect, the actor stores the local folder (OSC 7, 9;9 or 1337, parsed in `link.rs`, ignoring other hosts). `Session::cwd` prefers it over the platform crate's `process_cwd`.

`Grid::from_vt` and `Session::fixture` give a grid without a process, for tests and scenes.

## Drawing

- **`render.rs`** (in `benches-render`) is a Rune `Compositor`. It draws into the `effect(TERMINAL_MARK)` slot declared in `view` with a custom GPU pass (`cell.wgsl`) through `rune::wgpu`, Rune's wgpu-shaped API. Glyphs live in a shared atlas, and the pass draws quads by instancing. At launch, `TerminalCompositor::prewarmed` speeds up the main window's first frame. On other threads, it compiles the pipelines (on macOS) and warms the system's font caches. Later windows and replaced devices build their pipelines in the frame, which is quick once the system has cached the shader.
- A `Slot` for each effect mark rebuilds only when its generation, rect, atlas epoch or blend mode changes. Building happens in `prepare`, before the pass. A frame where no slot changed calls `effects_unchanged`, so Rune redraws only the regions that did.
- Rune skips the draw hook for slots outside the redrawn regions, so the hook only records draws. Work for each frame, such as sizing, the pointer and the image sweep, belongs in `prepare` or `render`. Headless runs always draw the whole frame. To compare with a real window, set `RUNE_WHOLE_FRAMES=1`.
- **Resizing**: the compositor derives columns and rows from the slot's size, and sends `Session::resize`. The actor applies a new grid size, and so sends SIGWINCH, only once the size has held for `RESIZE_SETTLE`, because inline TUIs such as Claude Code reprint on every SIGWINCH. For a moment after that, frames wait for a short pause in the output (`RedrawSettle`). A shell moves the cursor to the start of the line before it rewrites its prompt, and that must not show.

## Fonts

- **`font.rs`** handles face choice, Ghostty's metrics, run shaping and constraint placement, over a private `Backend` trait. It rasterises whole-cell premultiplied RGBA bitmaps in device pixels. Cells round to the nearest pixel, as Ghostty's do, so a glyph can overhang its cell by a fraction of one. Italic letters and ones the font widens reach further. That ink gets a bitmap of its own (`Spill`), which the renderer draws over the neighbouring cell in the letter's colour. Each private-use icon comes from the first font that has it (`icon_face`). A glyph with any pixel whose `rgb != alpha` counts as colour, so font smoothing must stay off. The atlas resets when the scale changes.
- **`coretext.rs`** (macOS) and **`swash.rs`** (Linux, or macOS with the `swash` feature) are the backends. CoreText falls back through `CTLine`.
- The **swash** backend finds fonts with fontique, shapes with harfrust and draws with swash. It falls back for each grapheme cluster: the emoji font, the script's fallback, the generic families, every family, then a monochrome pass for emoji. It synthesises missing bold and italic as Ghostty's FreeType path does, except for colour glyphs, which stay upright and regular as CoreText draws them. It draws outlines, bitmap strikes and COLR v0, CBDT and sbix emoji.
- **`colr.rs`**, ported from Rune, paints COLR v1 glyphs (gradients, transforms, composite layers) through skrifa's paint graph, ahead of swash's sources.
- The swash faces hold no backend state. The backend owns the font collection, scale context and fallback caches, so every measuring and drawing method takes `&self`. Under `--features swash`, tests also check its metrics and ink against CoreText.
- **`constraint.rs`** ports Ghostty's `Constraint` and `constrain`: size modes, scale groups, padding and `icon_height`, which `adjust-icon-height` scales. Ghostty's `isSymbol` rule fits symbols that aren't Nerd Font icons, such as arrows, dingbats and pictographs. Its emoji rule comes before both: it scales anything drawn in colour, including flags and ZWJ sequences, to fill its cells, and centres it.
- **`nerd_font_table.rs`** comes from Ghostty's `nerd_font_tables.zig`, which libghostty-vt's build leaves under `target/*/build/libghostty-vt-sys/*/out/src/ghostty-*/src/font/`. The bundled `crates/benches-font/assets/SymbolsNerdFont-Regular.ttf` must be the non-Mono font that Ghostty embeds, as Ghostty measured the scale groups from its glyph bounds.
- **`sprite.rs`** draws box drawing, blocks, Powerline glyphs, branch drawing symbols and tiling underlines itself, so they meet their neighbours with no seams. Branch drawing symbols (U+F5D0–F60D) come from Kitty, and lazygit draws its commit graph with them.
- **`glyph.rs`** parses, places and draws the glyphs that programs register with the Glyph Protocol, and **`vg.rs`** reads its vector format. Both become SVG, which Rune's `rune-svg` draws on every platform. A glyph in the text colour alone takes its tint as text does. For one that mixes that with colours of its own, Benches draws a copy for each text colour.

## Workspace

- **`workspace.rs`** (in `benches-model`, as is `fleet.rs`) holds projects (folders), each with tabs and a tray (the drawer's processes), each with its own `Session`. Selection hides the outgoing session and shows the incoming one. A hidden session keeps reading its PTY, but doesn't publish grids or wake the UI, so a flood in a background tab costs nothing on the UI thread. The fields are private: methods make each change, so that the selection, the splits and which session shows stay in step.
- The compositor resizes every session to the terminal area, so hidden tabs are already the right size when shown. It keys its quad cache by session id, because generations restart for each session.
- **Splits** (`split.rs`): a project's tabs stay one flat list, and `Project::splits` holds `Layout` trees over their session ids, so the active tab is also the focused pane. `TERMINAL_MARK` is the whole terminal area, whose size sizes every tab, panes of hidden splits included. In a split, the panes draw into `PANE_MARK` and up, in layout order.
- **`state.rs`** holds `State`, one window's state, and the types of its fields. **`actions.rs`** holds the tab, layout and close-confirm logic that changes it. **`app.rs`** holds `window_app` (the `AppSpec` and hooks), `poll` and `on_key`. `main.rs` is only the entry point, and `cli.rs` runs the `config` and `plugin` commands.

### Windows and drags

- Each window has its own `State` and `Workspace`, so selection, hidden sessions and sizing stay per window. `Fleet` (in `fleet.rs`) hands a `Project` to another window's inbox, which takes it in `poll` and retargets each tab's `Retarget` waker. `windows.rs` opens a window through `Fleet::open_window`, a hook that `window_app` sets, because `app.rs` uses `windows.rs` and not the other way round.
- A tab torn off alone travels in a `Project` for the same folder, and `Workspace::adopt_project` joins projects that share one. Closing a torn-off window merges its projects back into the main window. Closing the main window quits. Torn-off windows aren't restored: the layout saved at quit lists their projects after the main window's.
- **`drag.rs`**: tabs, projects and the grips of split panes are Rune payload drags, which carry an `Item` (a session or folder, never the `Project`) across windows. Each window's root is one drop target. `DropAreas::place` answers what a drop at a point does, for the highlight and the drop alike. The payload, `Carried`, includes the folder of a tab's shell, looked up once as the drag begins, because another window can't ask the session.
- A drop from another window leaves a `Destination` in `Fleet`. The window that has the item, told that the drag ended, sends it there. An element with `on_drag_payload` never gets `on_drag`.

## Input and links

- **`input.rs`** maps Rune key events to `KeyInput`. The actor encodes them with libghostty's encoder, using the terminal's current modes. When `map_key` returns `None`, the key (such as a `⌘` chord) stays away from the terminal.
- **Pointer input** (`terminal_input.rs`): the UI sends raw `Msg::Pointer` and `Msg::Wheel`. `TerminalInput` on the actor decides between mouse reports, selection, arrows on the alternate screen and scrollback, because only the actor knows the terminal's modes.
- **Links** (`link.rs`): holding `⌘` (Ctrl on Linux) finds an OSC 8 hyperlink, else a URL, else the name of a file that exists in the shell's folder. The actor opens a URL itself, and sends `Event::OpenFile` for a file, with `preview` when the click also holds Shift. `open_clicked` in `app.rs` previews that in Quick Look where Rune supports it (macOS); otherwise `open_file` opens it as `link::opener` says: text in `editor-command`, an image or PDF in its default app. Anything else, or text without an `editor-command`, only shows in the file manager, as opening it could launch a program that output merely named. `Session::link_preview` holds the hovered link.

## Plugins

In `benches-model`, `action.rs` has what the command centre's rows do, and `contributions.rs` finds the [plugins](plugins/reference.md) and lists the rows that their manifests offer. In `benches`, `palette_state.rs` has the command centre's state, which only its methods change, and its rows, `palette.rs` has its keys and view, and `plugins.rs` calls the plugins. `commands.rs` runs commands, shortcuts, the rows' actions and plugins' effects. `Fleet` holds the plugins that every window offers, loaded at launch and on **Reload config**, with `requires` probed off the UI thread. Their prefix rows, commands and row actions become `Action::Plugin` calls. A command's `fill` and a prefix's `tray` become effects instead, which run without the plugin. The calls run off the UI thread as a `Busy` or a loading `Page`, and the effects that they answer with run on the UI thread. A `CancelOnDrop` ends the process once its `Busy` or `Page` goes. [Plugin design](contributing/plugin-design.md) explains the choices.

Benches looks for a plugin's executable in its folder, then beside the Benches executable (`Contents/MacOS`, `PREFIX/bin` or `target/debug`), then on the login shell's `PATH`.

**`dock.rs`** (in `benches-model`) holds a project's open panels and what their plugins sent, **`docking.rs`** opens and closes them, and **`panel.rs`** draws them in a dock beside the terminals:

- Each `Project` has a `Dock`, so its panels close with it, and move with it to another window as its tabs do. Dropping an `OpenPanel` tells the plugin, off the UI thread.
- `poll` takes what the plugins pushed from each panel's `PanelFeed`, and opens a panel again after **Reload config**, or after its project moves to another folder.
- The rows are Rune `virtual_rows`, which build only what shows. A row's handlers name it by its section and `key`, because a patch can move it between the frame that drew it and the click.
- Each project's dock is a Rune focus target with its own key, so selecting another project gives the keys to its terminal. While the dock has the focus, the terminal draws as unfocused, and neither keys nor composed text reach it.

`benches plugin invoke` sends one request without a window, through the same discovery, `requires` probing and runners, so that plugin authors see what the command centre would get.

## Settings

`benches-settings` is the settings window: a Rune app of its own, with its own state, that `open_settings` in `windows.rs` opens in the same event loop. `own_settings` lists Benches' settings, and each plugin's manifest lists its own. What a setting means is in `config.rs`: `GHOSTTY_KEYS` has the Ghostty key that it falls back to, and `Config::text` gives the window its default.

- `config::save` writes a change. `config_edit.rs` changes only the setting's own lines, and checks that the edited file differs in nothing else. A file that wouldn't load, or whose `[keys]` clash, isn't written.
- `Config::resolve` checks each value, for loading and saving alike, and collects the problems with the values in `config.toml`. Loading logs them. Saving refuses a changed setting that has one.
- `Fleet::share_config` then hands the config to the other windows, as **Reload config** does. The settings window reads the files again when `config_generation` says that another window reloaded them.
- `Written` gives each value as the files have it, and which file that is.
- `about.rs` is the About page. It reads `licenses.json`, which `scripts/licenses` writes into the app's resources, when the page first shows. The app menu's About item asks for the page through `ConfigBus::ask_for_about`, which the settings window takes on its next poll, so it works whether or not the window is open.

## Platforms

`benches-platform` puts OS services behind one API:

- Opening a link, and a PTY with both ends close-on-exec.
- Process queries, and running a cancellable command and ending its process group.
- The system locale, and the fallback locale and shell.
- Thread priority, repeating held keys, the Full Disk Access settings link, the secure-input call and notifications.

Its files:


- `platform.rs` declares each service and forwards to `os`, which `#[cfg(target_os)]` binds to `macos.rs` or `linux.rs`. Both share `open_pty`, except for opening the replica. The crate's `Cargo.toml` lists each OS's dependencies under its target.
- `benches-command` (`command.rs`) runs commands and ends their process groups; `benches-core` uses it directly, and plugins share it through `benches-plugin`.
- On Linux, each D-Bus user (notifications, revealing a file) blocks on its own thread, using zbus on its own runtime, without tokio.
- `dirs.rs` holds the folders for config, state, logs, Ghostty's themes, and the installed terminfo and bundled plugins, branching with `cfg!`. Those last two are `PREFIX/share/benches/{terminfo,plugins}` beside `PREFIX/bin` on Linux, and `Contents/Resources` in the app bundle.

Other platform differences stay where they're used, behind `cfg!(target_os = "macos")` or `#[cfg]`; `rg target_os` finds them. The exception is `keymap.rs`'s `Keys`, which pairs each chord for macOS and Linux through Rune's `KeyPlatform`. Rune's native menu, which holds the **Settings…** and **Reload Config** items, exists only on macOS.

## Test helpers

Core and font helpers that the app's tests share (`test_support`, `Font::new`, `Grid::lines`) sit behind each crate's `test-support` feature, which the root package enables as a dev-dependency. The feature only exposes helpers: Cargo unifies features across one build, so `--all-targets` hands it to the debug binary too. Behaviour for tests only, such as `state::default_config`'s `/bin/sh` shell, belongs in the app under `cfg!(test)`.
