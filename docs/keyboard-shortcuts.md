---
title: Keyboard shortcuts
description: Every shortcut in Benches, on macOS and on Linux.
page_type: reference
weight: 60
---

# Keyboard shortcuts

On Linux, Benches' shortcuts add Shift to the Ctrl chord, so that plain Ctrl chords such as Ctrl+C reach the terminal. These keys never reach the program in the terminal.

To change a command's shortcut, or give one to a command without any, open **Settings…** and choose **Keybinds**, or use the [`[keys]` table](configuration.md#keyboard-shortcuts) of the config file. The commands of [plugins](plugins/_index.md) can have shortcuts too.

## Commands

Each of these is also a row in the [command centre](command-centre.md).

| Command | macOS | Linux |
|---------|-------|-------|
| Command centre | `⌘P` | `Ctrl+Shift+P` |
| New shell tab | `⌘T` | `Ctrl+Shift+T` |
| Close tab | `⌘W` | `Ctrl+Shift+W` |
| Reopen closed tab | `⇧⌘T` | `Ctrl+Shift+Z` |
| Open project… | `⌘N` | `Ctrl+Shift+N` |
| Previous tab | `⇧⌘[` | `Ctrl+Page Up` |
| Next tab | `⇧⌘]` | `Ctrl+Page Down` |
| Toggle sidebar | `⌘B` | `Ctrl+Shift+B` |
| Toggle drawer | `⌘J` | `Ctrl+Shift+J` |
| Toggle git | `⌘G` | `Ctrl+Shift+G` |
| Focus panel | `⌘L` | `Ctrl+Shift+L` |
| Find in scrollback | `⌘F` | `Ctrl+Shift+F` |
| Jump to previous prompt | `⌘↑` | `Ctrl+Shift+↑` |
| Jump to next prompt | `⌘↓` | `Ctrl+Shift+↓` |
| Scroll up a page | `⌘Page Up` | `Ctrl+Shift+Page Up` |
| Scroll down a page | `⌘Page Down` | `Ctrl+Shift+Page Down` |
| Scroll to top | `⌘Home` | `Ctrl+Shift+Home` |
| Scroll to bottom | `⌘End` | `Ctrl+Shift+End` |
| Clear screen and scrollback | `⌘K` | `Ctrl+Shift+K` |
| Select all | `⌘A` | `Ctrl+Shift+A` |
| Zoom in | `⌘=` | `Ctrl+Shift+=` |
| Zoom out | `⌘-` | `Ctrl+Shift+-` |
| Reset zoom | `⌘0` | `Ctrl+Shift+0` |
| Settings… | `⌘,` | `Ctrl+Alt+,` |
| Reload config | `⇧⌘,` | `Ctrl+Shift+,` |

On a Mac keyboard without Page Up, Page Down, Home and End, hold `fn` with an arrow key: `fn↑`, `fn↓`, `fn←` and `fn→`, in that order.

## Tabs, projects and the clipboard

| Action | macOS | Linux |
|--------|-------|-------|
| Select tab 1 to 9 | `⌘1` to `⌘9` | `Alt+1` to `Alt+9` |
| Select project 1 to 9 | `⌃1` to `⌃9` | `Ctrl+Shift+1` to `Ctrl+Shift+9` |
| Copy | `⌘C` | `Ctrl+Shift+C` |
| Paste | `⌘V` | `Ctrl+Shift+V` |
| Open a link or file | `⌘`-click | Ctrl-click |

Holding the modifier of the tab or project digits numbers the tabs or projects. Holding the modifiers of any command's shortcut for half a second lists the shortcuts that use them in the bottom right corner, until you press a key. The list leaves out shortcuts that most apps share, such as those for zooming and scrolling, unless you set them yourself. The [`shortcut-popup`](configuration.md#appearance) setting turns this list off.

## In the command centre

| Key | Action |
|-----|--------|
| `↵` | Pick the selected row. |
| `⌘↵` | Run the selected row's second action, which its hint names. On a `!` command, run it in the drawer. |
| `↑` `↓` | Select the previous or next row. |
| `Tab` or `→` | Accept the suggested `!` command. |
| `Esc` | Close the command centre, leave a list, or stop what is running. |

## In a panel

These keys work while a [panel](projects-and-tabs.md#panels) has the keys:

| Key | Action |
|-----|--------|
| `↑` `↓` | Select the previous or next row. |
| `↵` | Press the selected row. |
| `Esc` | Give the keys back to the terminal. |

## Line editing on macOS

Benches sends the keys that shells use for these macOS text-editing keys:

| Key | Action |
|-----|--------|
| `⌘⌫` | Delete to the start of the line. |
| `⌘←` `⌘→` | Move to the start or end of the line. |
| `⌥←` `⌥→` | Move back or forward a word. |

## Command ids

The `[keys]` table and [plugins](plugins/reference.md) name Benches' commands by these ids:

| Id | Command |
|----|---------|
| `new_shell` | New shell tab |
| `toggle_git` | Toggle git |
| `open_project` | Open project… |
| `change_folder` | Change project folder… |
| `move_tab_to_new_window` | Move tab to new window |
| `move_to_new_window` | Move project to new window |
| `move_to_main_window` | Move project to main window |
| `merge_into_main` | Merge window into main |
| `palette` | Command centre |
| `focus_panel` | Focus panel |
| `find` | Find in scrollback |
| `toggle_sidebar` | Toggle sidebar |
| `toggle_drawer` | Toggle drawer |
| `toggle_secure_input` | Toggle secure keyboard entry |
| `close_tab` | Close tab |
| `reopen_tab` | Reopen closed tab |
| `zoom_in` | Zoom in |
| `zoom_out` | Zoom out |
| `zoom_reset` | Reset zoom |
| `prev_tab` | Previous tab |
| `next_tab` | Next tab |
| `prev_prompt` | Jump to previous prompt |
| `next_prompt` | Jump to next prompt |
| `scroll_page_up` | Scroll up a page |
| `scroll_page_down` | Scroll down a page |
| `scroll_to_top` | Scroll to top |
| `scroll_to_bottom` | Scroll to bottom |
| `clear` | Clear screen and scrollback |
| `select_all` | Select all |
| `select_last_output` | Select last command output |
| `settings` | Settings… |
| `reload_config` | Reload config |
