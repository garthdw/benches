---
title: Coming from Ghostty
description: What carries over from Ghostty, what Benches does differently, and what it doesn't have.
page_type: concept
weight: 50
---

# Coming from Ghostty

Benches emulates the terminal with Ghostty's own library, libghostty-vt, and reads part of your Ghostty config. The windows, tabs and shortcuts around the terminal are its own. This page covers the differences, compared with Ghostty 1.4.

Benches is a separate project. Report its bugs to [Benches](https://github.com/garthdw/benches/issues), not to Ghostty.

## What carries over

- **Programs.** They see `TERM=xterm-ghostty` and `TERM_PROGRAM=ghostty`, so they turn on the features that they have for Ghostty. [Terminal compatibility](terminal-compatibility.md) has the exceptions.
- **Your font, theme and some other settings.** [Settings](#settings) lists them.
- **Your themes.** Benches finds the themes in `~/.config/ghostty/themes`, and those that come with Ghostty while it's installed.
- **Selection.** Clicks, drags and Shift with the arrow keys [select text](in-the-terminal.md#selection) as in Ghostty.

## Settings

Benches reads `~/.config/ghostty/config`, and never changes it. A value in [Benches' own config](configuration.md) goes before Ghostty's.

Benches doesn't read Ghostty's other config files:

- `config.ghostty`, the newer name. Ghostty reads a file named `config` too, so you can rename yours.
- The files in `~/Library/Application Support/com.mitchellh.ghostty`.
- The files that `config-file` lines name.

It uses these settings from the file:

| Area | Ghostty's settings |
|------|--------------------|
| Font | `font-family`, `font-size`, `font-feature`, `font-shaping-break`, `adjust-icon-height` |
| Appearance | `theme`, `background-opacity`, `background-blur` |
| Cursor and mouse | `cursor-style`, `cursor-style-blink`, `cursor-click-to-move`, `mouse-hide-while-typing`, `selection-word-chars` |
| Clipboard | `clipboard-read`, `clipboard-write` |
| Tabs and scrollback | `working-directory`, `window-close-tab-focus`, `undo-timeout`, `scrollback-limit-lines` |
| Notifications | `notify-on-command-finish`, `notify-on-command-finish-after` |
| macOS | `macos-option-as-alt`, `macos-auto-secure-input` |

It ignores all others without a notice. These have another way:

| In Ghostty | In Benches |
|------------|------------|
| `keybind` | The [`[keys]` table](configuration.md#keyboard-shortcuts), or **Keybinds** in the settings window |
| `background`, `foreground`, `palette` and the other colours | A theme file with the same lines in `~/.config/benches/themes`, named by [`theme`](configuration.md#appearance) |
| `command` | [`shell`](configuration.md#shell-and-tabs), or a command for each tab in `[[tabs]]` |
| `scrollback-limit-bytes` | [`scrollback-limit-lines`](configuration.md#terminal) |

Some defaults differ, which you notice if your Ghostty config doesn't set them:

| Setting | Ghostty | Benches |
|---------|---------|---------|
| Font | Its own copy of JetBrains Mono | Monaspace Neon, at 18 points |
| Scrollback | 50 MB | About 10,000 lines |
| Cursor | Blinks | Doesn't blink |
| Option as Alt on macOS | Depends on the keyboard layout | Both Option keys |

## Shell integration

Ghostty loads its integration script into your shell. Benches doesn't, so what the script adds is missing, such as the bar cursor at the prompt.

[Jumping between prompts](in-the-terminal.md#find-and-prompts), selecting a command's output and marking finished commands need only prompt marks. fish prints them itself. For zsh, load Ghostty's script in `~/.zshrc`:

```sh
source /Applications/Ghostty.app/Contents/Resources/ghostty/shell-integration/zsh/ghostty-integration
```

For Bash, load `bash/ghostty.bash` from the same `shell-integration` folder. The lines that Ghostty suggests for this check `GHOSTTY_RESOURCES_DIR`, which Benches doesn't set.

If you use Ghostty's `ssh-terminfo` feature, [install the terminfo entry](terminal-compatibility.md#over-ssh) on each host yourself.

## Shortcuts

Most of Ghostty's macOS shortcuts for tabs, the clipboard, scrolling, prompts and zoom work in Benches. These do something else:

| Shortcut | In Ghostty | In Benches |
|----------|------------|------------|
| `⌘N` | Opens a window. | Opens a folder as a [project](projects-and-tabs.md#projects). |
| `⌘G` | Goes to the next match. | Opens the [git overlay](in-the-terminal.md#git-overlay). |
| `⌘J` | Scrolls to the selection. | Opens the [drawer](projects-and-tabs.md#the-drawer). |
| `⌘,` | Opens the config file. | Opens the settings window. |

Benches doesn't use these, and has another way for each:

| Shortcut | In Ghostty | In Benches |
|----------|------------|------------|
| `⇧⌘P` | Opens the command palette. | `⌘P` opens the [command centre](command-centre.md). |
| `⌃Tab`, `⌃⇧Tab` | Select the next and previous tab. | `⇧⌘]` and `⇧⌘[` |
| `⌘Z` | Reopens what you closed. | `⇧⌘T` reopens a tab, as it does in Ghostty. |
| `⌘D`, `⇧⌘D` | Split the terminal. | Drag a tab onto an edge of the terminal. |

In the find bar, `↵` and `⇧↵` go from match to match. [Keyboard shortcuts](keyboard-shortcuts.md) lists every shortcut, on Linux too.

## Projects, tabs and splits

- **Projects.** Tabs belong to a [project](projects-and-tabs.md#projects), which is a folder. Where you would open a window for each piece of work in Ghostty, open a project.
- **New tabs.** A new shell starts in the project's folder. Ghostty starts it in the folder of the tab that you were in.
- **Splits.** A [split](projects-and-tabs.md#split-panes) shows tabs that you already have side by side, and each stays in the tab strip. In Ghostty, a split makes a new terminal inside the tab.
- **Dropping files.** A folder that you drop on the window opens as a project, and a file does nothing. Ghostty types the path of either into the terminal.
- **Quitting.** Benches always brings back your projects and tabs on the next launch, and starts their commands again. By default, Ghostty leaves this to a macOS setting.

## What is missing

Benches doesn't have these features of Ghostty:

| Area | Missing |
|------|---------|
| Windows | The quick terminal, and saved window positions |
| Shortcuts | Shortcuts that work in other apps, sequences of keys, several shortcuts for one command, and shortcuts that send text |
| Splits | Shortcuts to make, resize and zoom them |
| Appearance | Custom shaders, background images, a choice of window padding, and separate fonts for bold and italic |
| Clipboard | Copying a selection to the system clipboard as you make it |
| Tools | The terminal inspector, writing the screen to a file, and AppleScript |

[The issues](https://github.com/garthdw/benches/issues) track the planned ones.
