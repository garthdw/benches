---
title: Plugins
description: The plugins that come with Benches, and how to write your own.
page_type: overview
weight: 100
---

# Plugins

Plugins add rows to the [command centre](../command-centre.md): commands, rows for a prefix such as `wt`, folders for what you type, and second actions on folders. A plugin is a folder with a `plugin.toml` manifest and an executable, in any language.

## Bundled plugins

Benches comes with two plugins. Each appears once you install the program that it runs.

| Plugin | Needs | Adds |
|--------|-------|------|
| `worktrunk` | [Worktrunk](https://github.com/max-sixty/worktrunk)'s `wt` | `wts` and `wt BRANCH`, to [open or create a worktree](../command-centre.md#open-or-create-a-worktree), and the worktrees of a folder on `⌘↵`. |
| `places` | [zoxide](https://github.com/ajeetdsouza/zoxide) | The folders that zoxide and [`to`](https://github.com/joehillen/to-fish) bookmarks know for what you type, to [open as a project](../command-centre.md#open-a-folder). |

To turn one off, list its name in [`plugins.disabled`](../configuration.md#plugins).

## Your own plugins

- [Write a plugin](write-a-plugin.md): build a plugin step by step, with a shell script and `jq`.
- [Plugin reference](reference.md): the manifest, the JSON protocol and the effects.

[Plugin design](../contributing/plugin-design.md) explains why plugins are processes that speak JSON Lines.
