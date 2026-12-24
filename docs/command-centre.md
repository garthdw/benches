---
title: Command centre
description: Use the command centre to run commands, switch tabs, open folders and worktrees, and run shell commands.
page_type: guide
weight: 30
---

# Command centre

The command centre is one search field for most of what Benches does. Press `⌘P` to open it, type, and press `↵` to pick the selected row. `Esc`, or a click outside it, closes it.

![The command centre listing commands](images/command-palette.png)

Before you type, it lists the common commands. As you type, it ranks every match:

- Benches' commands, such as **New shell tab** or **Toggle drawer**, with their [shortcuts](keyboard-shortcuts.md).
- Your projects, tabs and drawer processes, to switch to.
- Folders to open as a project.
- The rows that [plugins](plugins/_index.md) add.

An icon at the start of each row says what it is, such as a folder, a tab or a worktree. Each of Benches' commands has its own icon.

When a row offers a second action, the hint below it names the action, and `⌘↵` runs it.

## Open a folder

The command centre finds folders for what you type in two ways:

- The [`jump-command`](configuration.md#command-centre), such as `zoxide query` or `j`, run with your words. Benches runs it through your shell, so your shell's functions and aliases work.
- The bundled `places` plugin, once you install `zoxide`. It adds the folders that zoxide and [`to`](https://github.com/joehillen/to-fish) bookmarks know.

Up to six folders show as **Open project** rows. Pick one to open it as a project, or switch to it if it's open already.

To list only folders, type `j` first, such as `j site`.

![Opening a folder found by the jump command](images/jump.png)

## Move a tab or project to a folder

To move the selected tab to another folder's project, type `m` and the folder, such as `m site`, then press `↵`. The command centre finds folders in the same ways as when you [open one](#open-a-folder). If the folder has no open project, Benches opens one with the tab in it.

To move the whole project, press `⌘↵`. Its tabs and drawer processes go with it, and join the project that is already open there, if there is one.

A shell at its prompt changes to the folder too, if it's the selected tab. A running program stays in the folder that it started in.

## Open or create a worktree

Once you install [Worktrunk](https://github.com/max-sixty/worktrunk), the bundled `worktrunk` plugin adds rows for the git worktrees of the current project.

| Type | To |
|------|----|
| `wts` | List the current project's worktrees. Type more to filter them, such as `wts feat`. |
| `wt BRANCH` | Create a worktree for `BRANCH` with `wt switch --create`, and open it as a project. `Esc`, or a click outside the command centre, stops it. |

On a worktree, `↵` opens it as a project, and `⌘↵` moves the current project there, with its shell when the shell is at its prompt. On a folder, `⌘↵` lists that folder's worktrees.

| | |
| --- | --- |
| ![A project's worktrees](images/worktrees.png)<br>Open a worktree (`wts`) | ![Creating a worktree](images/worktree-create.png)<br>Create a worktree (`wt BRANCH`) |

To turn off a bundled plugin, use its page in the [settings window](configuration.md#the-settings-window).

## Run a command

To run a shell command in a new tab, type `!` and the command, such as `!pnpm run dev`, then press `↵`. To run it in the [drawer](projects-and-tabs.md#the-drawer) instead, press `⌘↵`.

As you type, the command centre suggests commands from your shell's history: first the ones that start with what you typed, then the ones that contain it. The newest match shows dimmed after your text. To accept it, press `Tab` or `→`.
