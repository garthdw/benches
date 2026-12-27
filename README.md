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
- A command centre (`⌘P`) to switch tabs, open a folder found by `zoxide` or your jump command,
  open or create a git worktree with [Worktrunk](https://github.com/max-sixty/worktrunk), or run a
  `!command` in a new tab, completed from your shell history. [Plugins](docs/plugins/_index.md)
  add their own rows.
- Split panes, and tabs and projects that you drag between windows.
- A git overlay (`⌘G`, `lazygit` by default).
- Find in scrollback (`⌘F`), jump between prompts (`⌘↑`/`⌘↓`), and Ghostty's selection.
- `⌘`-click a link, or a file name such as `src/app.rs:12` to open it in your editor.
- A mark on a tab, and a notification, when a program out of sight needs you.
- Kitty graphics, OSC 52 clipboard, hyperlinks, and Nerd Font icons sized like Ghostty sizes them.

| | |
| --- | --- |
| ![The command centre listing commands](docs/images/command-palette.png)<br>Command centre (`⌘P`) | ![Opening a folder found by the jump command](docs/images/jump.png)<br>Jump to a folder with `zoxide` |
| ![A project's worktrees](docs/images/worktrees.png)<br>Open a worktree (`wts`) | ![Creating a worktree](docs/images/worktree-create.png)<br>Create a worktree (`wt <branch>`) |
| ![lazygit over the terminal](docs/images/git.png)<br>Git overlay (`⌘G`) | ![Matches highlighted in scrollback](docs/images/find.png)<br>Find in scrollback (`⌘F`) |

![A project torn off into its own window](docs/images/windows.png)

## Install

Requires macOS 13 or later on Apple Silicon. Install with `brew install garthdw/tap/benches`,
or download the zip from the [latest release](https://github.com/garthdw/benches/releases/latest),
unzip it and move `Benches.app` to `/Applications`. The app is not notarised, so on first launch
choose **Open Anyway** in System Settings → Privacy & Security.

On Linux, and to build from source, see [Installation](docs/installation.md).

## Documentation

- [Projects and tabs](docs/projects-and-tabs.md), the [command centre](docs/command-centre.md) and
  [what a tab can do](docs/in-the-terminal.md).
- [Coming from Ghostty](docs/coming-from-ghostty.md): what carries over and what differs.
- [Keyboard shortcuts](docs/keyboard-shortcuts.md), on macOS and Linux.
- [Configuration](docs/configuration.md): the config file, and what falls back to Ghostty's.
- [Terminal compatibility](docs/terminal-compatibility.md): `TERM`, terminfo over ssh and escape
  sequences.
- [Write a plugin](docs/plugins/write-a-plugin.md) and the [plugin reference](docs/plugins/reference.md).
- [Architecture](docs/architecture.md): how it works inside.

## Contributing

See [Contributing](docs/contributing/_index.md), and [`AGENTS.md`](AGENTS.md) for the commands and
coding guidelines.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT)
at your option.

Benches includes code from Ghostty, libghostty-vt and its dependencies, Rune, libghostty-rs and
the Symbols Nerd Font. Their licenses are on the **About** page of the app's settings, which
[`scripts/licenses`](scripts/licenses) generates from the crates and [`notices`](notices).
