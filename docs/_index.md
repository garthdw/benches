---
title: Benches
description: A native terminal workspace where each project is a folder with its own group of terminal tabs.
page_type: overview
weight: 0
---

# Benches

Benches is a terminal workspace for macOS and Linux. Each project is a folder with its own group of terminal tabs, so switching projects brings back the shells, editors and agents that you left running there.

![Projects in the sidebar, with a shell above a dev server in the drawer](images/projects.png)

Benches draws its UI with [Rune](https://github.com/anomalyco/rune) and emulates the terminal with [libghostty-vt](https://github.com/ghostty-org/ghostty), Ghostty's terminal library. It reads your Ghostty config for its font and theme, so it looks like Ghostty from the first launch.

## Getting started

1. [Install Benches](installation.md).
2. Press `⌘N` to open a folder as a project. The project opens with the tabs that the [`tabs`](configuration.md#shell-and-tabs) setting lists.
3. Press `⌘P` to open the [command centre](command-centre.md), which switches tabs, opens folders and runs commands.

If you know Ghostty, read [Coming from Ghostty](coming-from-ghostty.md) for what carries over and what differs.

## Using Benches

- [Installation](installation.md): the macOS release, and building from source on macOS and Linux.
- [Projects and tabs](projects-and-tabs.md): projects, tabs, the drawer, split panes and windows.
- [Command centre](command-centre.md): switch, jump to a folder, open a worktree or run a command.
- [In the terminal](in-the-terminal.md): selection, find, links, notifications and the git overlay.
- [Coming from Ghostty](coming-from-ghostty.md): what carries over, what differs and what is missing.

## Reference

- [Keyboard shortcuts](keyboard-shortcuts.md): every shortcut, on macOS and on Linux.
- [Configuration](configuration.md): the config file and each of its settings.
- [Command line](command-line.md): the `config` and `plugin` commands.
- [Terminal compatibility](terminal-compatibility.md): `TERM`, terminfo over ssh, and the escape sequences that Benches supports.

## Plugins

- [Plugins](plugins/_index.md): the bundled plugins, and turning them off.
- [Write a plugin](plugins/write-a-plugin.md): add your own rows to the command centre.
- [Plugin reference](plugins/reference.md): the `plugin.toml` manifest and the JSON protocol.

## Working on Benches

- [Architecture](architecture.md): how Benches works inside, and why.
- [Contributing](contributing/_index.md): building, testing, the docs and the design notes.
