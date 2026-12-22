---
title: Plugins
description: The plugins that come with Benches, and how to write your own.
page_type: overview
weight: 100
---

# Plugins

Plugins add rows to the [command centre](../command-centre.md): commands, rows for a prefix such as `wt`, folders for what you type, and second actions on folders. They can also show [panels](../projects-and-tabs.md#panels) beside the terminals. A plugin is a folder with a `plugin.toml` manifest and an executable, in any language.

## Bundled plugins

Benches comes with two plugins. Each appears once you install the program that it runs.

| Plugin | Needs | Adds |
|--------|-------|------|
| `worktrunk` | [Worktrunk](https://github.com/max-sixty/worktrunk)'s `wt` | `wts` and `wt BRANCH`, to [open or create a worktree](../command-centre.md#open-or-create-a-worktree), and the worktrees of a folder on `⌘↵`. |
| `places` | [zoxide](https://github.com/ajeetdsouza/zoxide) | The folders that zoxide and [`to`](https://github.com/joehillen/to-fish) bookmarks know for what you type, to [open as a project](../command-centre.md#open-a-folder). |

To turn one off, use its page in the [settings window](../configuration.md#the-settings-window), or its [table](../configuration.md#plugins) in the config file.

Benches looks for plugins, and the programs that they need, when it starts. After you install a program, add or change a plugin, or edit `[plugins]` in the config file, choose **Reload config**, or press `⇧⌘,`, to look again. A toast says when they've loaded.

## Trust

Benches doesn't sandbox plugins. A plugin runs with your permissions, as your shell config does, so it can read and change any file that you can, and run any program. Add a plugin to `~/.config/benches/plugins` only if you trust its author, or have read its code.

Loading a manifest runs nothing. Benches starts a plugin's executable when you pick one of its rows, and a [provider](reference.md#providers)'s as you type in the command centre. A panel's plugin starts when you open the panel.

## Your own plugins

- [Write a plugin](write-a-plugin.md): build a plugin step by step, with a shell script and `jq`.
- [Plugin reference](reference.md): the manifest, the JSON protocol and the effects.

[Plugin design](../contributing/plugin-design.md) explains why plugins are processes that speak JSON Lines.
