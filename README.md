# Benches

A native terminal workspace for macOS and Linux. Each project is a folder with its own group of
terminal tabs, so switching projects brings back the shells, editors and agents you left running
there.

Benches is built on [Rune](https://github.com/anomalyco/rune) for the UI and
[libghostty-vt](https://github.com/ghostty-org/ghostty) for terminal emulation, and reads your
Ghostty config for its font and theme.

![Projects in the sidebar, with a shell above a dev server in the drawer](docs/images/projects.png)

## Features

- Projects in a sidebar, each with tabs and a drawer (`⌘J`) for a side process such as a dev server.
  Background tabs keep running but cost nothing to draw.
- A command centre (`⌘P`) to switch tabs, open a folder found by a jump command such as `zoxide`, create
  a git worktree with [Worktrunk](https://github.com/max-sixty/worktrunk) (`wt <branch>`) or open
  one of the current project's (`wts [filter]`, or `⌘↵` on a jump folder), or run a `!command` in a
  new tab, completed from your shell history. `⌘↵` on a worktree moves the current project and its
  focused shell there instead. Worktrunk's rows come from a bundled plugin and appear once `wt` is
  installed. Another bundled plugin adds the folders that [zoxide](https://github.com/ajeetdsouza/zoxide)
  and [`to`](https://github.com/joehillen/to-fish) bookmarks know for what you type, once
  `zoxide` is installed.
- A git overlay (`⌘G`, `lazygit` by default).
- Find in scrollback (`⌘F`), jump between prompts (`⌘↑`/`⌘↓`), and select the last command's output.
- Ghostty's selection: double-click a word or a whole URL, triple-click a line or `⌘`-triple-click
  a command's output, extend with Shift-click or Shift and the arrow keys, and `⌘A` for everything.
  Right-click selects the word or link under the pointer and offers Copy, Paste and Select All.
- A notification when a long command finishes in a tab you aren't looking at.
- On macOS, secure keyboard entry turns on by itself while a program reads a password.
- Hold `⌘` to number the tabs, or `⌃` to number the projects, then press a digit to switch.
- Drag tabs and projects to reorder them, out into a window of their own, or into another window.
- Split view: drop a tab on an edge of a terminal to show both, and drag the divider to resize them. Drag the grip that shows near the top of a pane to move it, or onto the tab strip to take it out of the split.
- `⌘`-click a link, or a file name such as `src/app.rs:12` to open it in your editor, or an
  image or PDF in its default app. Holding `⌘` over one shows where it goes, and text that links
  somewhere has a dotted underline.
- Kitty graphics, OSC 52 clipboard, hyperlinks, and Nerd Font icons sized like Ghostty sizes them.

| | |
| --- | --- |
| ![The command centre listing commands](docs/images/command-palette.png)<br>Command centre (`⌘P`) | ![Opening a folder found by the jump command](docs/images/jump.png)<br>Jump to a folder with `zoxide` |
| ![A project's worktrees](docs/images/worktrees.png)<br>Open a worktree (`wts`) | ![Creating a worktree](docs/images/worktree-create.png)<br>Create a worktree (`wt <branch>`) |
| ![lazygit over the terminal](docs/images/git.png)<br>Git overlay (`⌘G`) | ![Matches highlighted in scrollback](docs/images/find.png)<br>Find in scrollback (`⌘F`) |

![A project torn off into its own window](docs/images/windows.png)

## Install

Requires macOS 13 or later. Release builds are for Apple Silicon.

Download the zip from the [latest release](../../releases/latest), unzip it and move `Benches.app` to
`~/Applications` or `/Applications`. The app is not notarized, so macOS blocks the first launch:
open it once, then choose **Open Anyway** in System Settings → Privacy & Security, or run:

```sh
xattr -dr com.apple.quarantine /Applications/Benches.app
```

Programs started in a tab, such as a browser opened by `granted`, run with Benches' privacy
permissions. If one can't read its own data (Firefox reporting a missing profile, for example),
add Benches under Full Disk Access in System Settings → Privacy & Security, as you would any
other terminal, then relaunch it. Benches offers to open that page once, on its first launch
without the permission.

## Build from source

You need the Rust toolchain pinned in `rust-toolchain.toml` (rustup installs it), Zig 0.17.x on
`PATH` to build libghostty-vt, and [`cargo-about`](https://github.com/EmbarkStudios/cargo-about)
to bundle the app's third-party notices (`cargo install cargo-about --features cli`).

```sh
cargo run          # run from the checkout
scripts/install    # build a signed Benches.app into ~/Applications (macOS)
```

## Building on Linux

There is no Linux release yet, so build from source. Besides Rust and Zig (`cargo-about` is only
for bundling on macOS), the build needs a C toolchain, and the app needs libxkbcommon, which it
loads at run time, a Vulkan driver (Mesa's includes lavapipe, a software renderer) and, on X11,
`libxkbcommon-x11-0`. On Debian or Ubuntu:

```sh
sudo apt install build-essential libxkbcommon0 libxkbcommon-x11-0 mesa-vulkan-drivers
cargo run --release
```

`cargo run` leaves out the bundled plugins and Ghostty's terminfo entry. To install them
with the app, into `~/.local` or another prefix whose `bin` is on your `PATH`:

```sh
scripts/install-linux            # or scripts/install-linux /usr/local
```

Desktop environments usually provide the rest:

- fontconfig, to find fonts.
- An XDG desktop portal with a file chooser, such as `xdg-desktop-portal-gtk`, for the folder
  picker. `xdg-desktop-portal-wlr` alone has none.
- A notification daemon, for command-finished notifications.
- `xdg-open`, to open links.

Benches follows the XDG base directories: config and your own themes in `~/.config/benches`, and
the saved layout, and the log of a launch without a terminal, in `~/.local/state/benches`. Themes
are also found where a Ghostty package installs them, such as `/usr/share/ghostty/themes`.

App shortcuts use Ctrl+Shift where macOS uses ⌘ (`⌘P` is Ctrl+Shift+P, `⇧⌘,` is Ctrl+Shift+,),
so that plain Ctrl chords reach the terminal. These differ more:

| Action               | macOS       | Linux                          |
| -------------------- | ----------- | ------------------------------ |
| Previous/next tab    | `⇧⌘[` `⇧⌘]` | Ctrl+Page Up, Ctrl+Page Down   |
| Tab 1 to 9           | `⌘1`–`⌘9`   | Alt+1–9                        |
| Project 1 to 9       | `⌃1`–`⌃9`   | Ctrl+Shift+1–9                 |
| Previous/next prompt | `⌘↑` `⌘↓`   | Ctrl+Shift+Up, Ctrl+Shift+Down |
| Open a link          | `⌘`-click   | Ctrl-click                     |

Secure keyboard entry, the Reload Config menu item and the `⌘⌫`, `⌘←`/`⌘→` and `⌥←`/`⌥→`
line-editing keys are macOS only.

## Configuration

Benches works without a config file. Font and theme settings fall back to
`~/.config/ghostty/config`. To customise it:

```sh
benches=/Applications/Benches.app/Contents/MacOS/Benches   # or target/release/benches on Linux
$benches config init      # write ~/.config/benches/config.toml with every option commented
$benches config migrate   # refresh the schema reference after an upgrade
```

Set the shell, theme, font, the tabs a new project opens with, the jump and git commands, the
editor for clicked files, the starting folder, clipboard access and notifications. Each option is documented in the generated file and in
[`schema/config.schema.json`](schema/config.schema.json). Reload with `⇧⌘,`.

## Terminfo and ssh

Programs see `TERM_PROGRAM=ghostty`, as many turn on features such as hyperlinks only for terminals
they know by name. Set `term-program` in the config to change it.

The bundled app sets `TERM=xterm-ghostty` and points `TERMINFO` at a compiled copy of Ghostty's entry, so programs such as nvim see undercurl, synchronized output and true colour. So does a Linux build installed by `scripts/install-linux`. Builds run in place (`cargo run`) fall back to `xterm-256color`.

ssh doesn't forward `TERMINFO`, so remote hosts need the entry installed once:

```sh
infocmp -x | ssh host tic -x -
```

## Contributing

See [`AGENTS.md`](AGENTS.md) for the architecture, commands and coding guidelines.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT)
at your option.

Benches includes code from Ghostty, libghostty-vt and its dependencies, Rune, libghostty-rs and
the Symbols Nerd Font. Their notices are in the app's About window, generated from
[`about.toml`](about.toml) and [`about.hbs`](about.hbs).
