---
title: Configuration
description: The settings window, the config file, how it falls back to Ghostty's, and every setting in it.
page_type: reference
weight: 70
---

# Configuration

Benches works without a config file. To change a setting, choose **Settings…**, or press `⌘,`.

## The settings window

The window writes each change to the config file at once, or half a second after the last change to a number, and every open window takes it. The rest of the file, comments included, stays as you wrote it.

- A text field saves when you press `↵` or leave it. If Benches can't use the value, the reason shows under the setting's name, and the file stays as it was.
- A number also changes with its **−** and **+** buttons, or with `↑` and `↓` while you edit it. One outside its range becomes the nearest that fits.
- `↺` takes the setting out of the file, so that its default or Ghostty's value applies again.
- **From Ghostty** marks a value that comes from [Ghostty's config](#ghosttys-settings).
- **Family** and **Icon font** list the installed fonts, monospaced ones first. Type to find one. Look for a font that doesn't declare its fixed width, such as many Nerd Fonts, among the others.
- **Keybinds** lists the commands of Benches and of its [plugins](plugins/_index.md). To change a shortcut, click it, then press the new one. `⌫` takes the shortcut away, and `Esc` cancels.
- **Theme** colours the terminals and the window around them. It lists Ghostty's themes and those in `~/.config/benches/themes`. Type to find one. To have a theme for each system appearance, turn on **Separate light and dark themes**.
- Each plugin has a page, where you can turn it off, and change the settings and shortcuts that it has.
- **About** shows Benches' version, its license, and the licenses of the software in it. Click one to read it. On macOS, **About Benches** in the app menu opens this page.

The tabs that a new project opens with are only in the file. To edit it, choose **Open config file**.

## The config file

To create the file, with every setting commented out, run:

```sh
benches config init
```

In the macOS app, the command is `/Applications/Benches.app/Contents/MacOS/Benches`. See [Command line](command-line.md).

The file is `~/.config/benches/config.toml`, or `$XDG_CONFIG_HOME/benches/config.toml`. Its first line points at `config.schema.json` beside it, so editors with a TOML language server complete and check the settings. After you edit the file, choose **Reload config**, or press `⇧⌘,`. Once Benches has applied it and loaded the plugins again, a toast says so. If the file has an error, a banner shows it and the old settings stay.

## Ghostty's settings

Benches reads `~/.config/ghostty/config` too. When a setting below falls back to Ghostty's, Benches uses Ghostty's value until you set its own. The default is what Benches uses when neither file sets a value.

## Shell and tabs

These settings go at the top of the file, before any `[table]`:

| Setting | Default | Description |
|---------|---------|-------------|
| `shell` | Your login shell | The shell that new tabs run, as an absolute path. |
| `working-directory` | Ghostty's, then `home` | The folder that new projects start in: an absolute path, `~/...`, `home`, or `inherit`. `inherit` is the folder that Benches started in, which is home unless you started it from a terminal. |
| `term-program` | `ghostty` | What programs see as `TERM_PROGRAM`. See [Terminal compatibility](terminal-compatibility.md#term_program). |
| `tabs` | A `claude` tab, if you have Claude Code, then a shell | The tabs that a new project opens with, each in a `[[tabs]]` table. |

Each `[[tabs]]` table describes one tab:

| Setting | Description |
|---------|-------------|
| `title` | The tab's label. |
| `command` | The command to run through `shell`. Leave it out to open the shell itself. |

```toml
[[tabs]]
title = "claude"
command = "claude"

[[tabs]]
title = "shell"
```

## Appearance

| Setting | Default | Description |
|---------|---------|-------------|
| `theme` | Ghostty's | The colours of the terminals and the window around them: the name of a theme in Ghostty's format, or an absolute path. With `light:X,dark:Y`, Benches follows the system's light or dark appearance, and switches when it changes. Without one of the two, that appearance has the built-in theme. Benches looks for themes in `~/.config/benches/themes`, then in Ghostty's theme folders. |
| `background-opacity` | Ghostty's, then `1` | How opaque the window's background is, from 0 to 1. Backgrounds that programs set stay opaque. |
| `background-blur` | Ghostty's, then `false` | Whether to blur what shows through a translucent background, on macOS and on Wayland compositors that offer blur. |
| `overlay-opacity` | `0.7` | How opaque the [git overlay](in-the-terminal.md#git-overlay)'s background is, from 0 to 1. The terminal behind it shows through blurred, whatever `background-blur` is. |
| `shortcut-popup` | `true` | Whether holding a shortcut's modifiers, such as `⌘`, [lists the shortcuts](keyboard-shortcuts.md#tabs-projects-and-the-clipboard) that use them in a corner of the window. |
| `font` | Ghostty's | The terminal font, in a `[font]` table. |

### Font

The `[font]` table takes Ghostty's syntax, and each setting falls back to Ghostty's:

| Setting | Default | Description |
|---------|---------|-------------|
| `family` | `Monaspace Neon` | The font family. Falls back to Ghostty's first `font-family`. |
| `size` | `18` | The size in points. |
| `symbols-family` | None | The first choice of font for icons in the private use area, such as Nerd Font icons. An icon it lacks comes from the main font, then Ghostty's other `font-family` lines, then the bundled Symbols Nerd Font. |
| `features` | None | OpenType features, such as `-calt` or `ss01`. This list replaces Ghostty's, and `[]` turns them all off. |
| `shaping-break` | `["cursor"]` | Where to split ligatures. `cursor` shows the characters under the cursor, and `no-cursor` keeps the ligature. |
| `adjust-icon-height` | None | The largest height of icons: a percentage such as `-10%`, or a change in pixels such as `-2`. |

## Command centre

| Setting | Default | Description |
|---------|---------|-------------|
| `jump-command` | None | A command, such as `zoxide query` or `j`, that the [command centre](command-centre.md#open-a-folder) runs through `shell` with what you type, to find a folder. |
| `plugins` | | The `[plugins]` table. |

### Plugins

| Setting | Default | Description |
|---------|---------|-------------|
| `disabled` | `[]` | The names of [plugins](plugins/_index.md) to leave out, such as `worktrunk` or `places`. |

Each plugin can have a table of its own, such as `[plugins.worktrunk]`:

| Setting | Default | Description |
|---------|---------|-------------|
| `enabled` | `true` | Whether to load the plugin. This goes before `disabled`. |

```toml
[plugins.worktrunk]
enabled = false
```

The table also holds the plugin's own [settings](plugins/reference.md#settings), if it has any. A banner names a setting that the plugin doesn't have or whose value it can't take, and the plugin uses the default.

## Keyboard shortcuts

| Setting | Default | Description |
|---------|---------|-------------|
| `keys` | | The `[keys]` table, which gives commands other shortcuts. |

Each line of the `[keys]` table names a command by its [id](keyboard-shortcuts.md#command-ids):

```toml
[keys]
toggle_drawer = "mod+shift+d"
find = "ctrl+alt+f"
toggle_git = ""
"worktrunk:open" = "mod+shift+o"
```

For a plugin's command, write the plugin's name, a colon and the command's `id`, in quotes, as in the last line. The shortcut does nothing where the command centre doesn't offer the command.

A shortcut is a key after the modifiers to hold, joined with `+`:

- The modifiers are `mod`, `ctrl`, `alt`, `shift` and `super`. `mod` is `⌘` on macOS and Ctrl on Linux. Use at least one besides `shift`, as programs in the terminal take the other keys.
- The key is the character that it types without Shift, such as `d` or `[`, or a name, such as `enter`, `up`, `pagedown` or `f5`.

An empty value takes the command's shortcut away. A shortcut that another command has by default moves to the command that you give it to. Two lines can't share a shortcut. A line can't take the shortcut to copy, to paste, or to select a tab or project by its number either.

On Linux, a plain Ctrl shortcut, such as `ctrl+r`, no longer reaches the programs in the terminal.

## Files and git

| Setting | Default | Description |
|---------|---------|-------------|
| `editor-command` | None | The command that opens a text file that you `⌘`-click, run through `shell`. `{path}` becomes the file's path, quoted, and `{line}` the line number, or 1. A command without `{path}` gets the path at the end. Unset, Benches shows the file in the file manager. |
| `editor-in-tab` | `true` | Whether `editor-command` runs in a tab, as terminal editors need. Turn it off for an editor with its own window. |
| `git-command` | `lazygit` | The command that the [git overlay](in-the-terminal.md#git-overlay) runs in the project's folder, through `shell`. An empty value hides the overlay's command and shortcut. |

For example, `editor-command = "nvim +{line} {path}"` opens a file in Neovim in a new tab, and `editor-command = "zed {path}:{line}"` with `editor-in-tab = false` opens it in Zed.

## Terminal

| Setting | Default | Description |
|---------|---------|-------------|
| `cursor-style` | Ghostty's, then `block` | The cursor's shape: `block`, `bar`, `underline` or `block_hollow`. Programs, and many shells' settings, can ask for another. |
| `cursor-style-blink` | Ghostty's, then `false` | Whether the cursor blinks, until a program says otherwise. |
| `cursor-click-to-move` | Ghostty's, then `true` | Whether a click at the shell's prompt [moves its cursor](in-the-terminal.md#selection) there. |
| `option-as-alt` | Ghostty's `macos-option-as-alt`, then `true` | Which Option keys act as Alt: `true` for both, `false` for neither, `"left"` or `"right"`. An Option key that isn't Alt types the characters that your keyboard layout gives it, such as `å` or `[`. macOS only. |
| `mouse-hide-while-typing` | Ghostty's, then `false` | Whether typing hides the pointer over a terminal until you use it again. |
| `scrollback-limit-lines` | Ghostty's, then `10000` | About how many lines above the screen each terminal keeps. More lines take more memory. |
| `undo-timeout` | Ghostty's, then `5s` | How long you can [reopen a closed tab](projects-and-tabs.md#tabs), such as `5s` or `1m30s`. Its process runs until then, and may hold on to a port or a file. `0s` ends it at once. |
| `window-close-tab-focus` | Ghostty's, then `right` | Which tab shows after you close the selected one: the one on its `left` or its `right`, or the other if there is none. Closing a tab in a [split](projects-and-tabs.md#split-panes) shows the rest of the split. |
| `selection-word-chars` | Ghostty's | The characters that a double-click's word stops at. |
| `clipboard-read` | Ghostty's, then `ask` | Whether programs may read the clipboard with OSC 52: `allow`, `deny` or `ask`. |
| `clipboard-write` | Ghostty's, then `allow` | Whether programs may set the clipboard with OSC 52: `allow`, `deny` or `ask`. |
| `auto-secure-input` | Ghostty's `macos-auto-secure-input`, then `true` | Whether to turn on secure keyboard entry while a program reads a password. macOS only. |
| `notify-on-command-finish` | Ghostty's, then `never` | Whether a long command that finishes out of sight marks its tab: `never`, `unfocused` or `always`. In Benches, `unfocused` and `always` do the same. |
| `notify-on-command-finish-after` | Ghostty's, then `5s` | How long a command must run to mark its tab, such as `5s` or `1m30s`. |

## Update the file

After an upgrade, run `benches config migrate`. It refreshes `config.schema.json`, so your editor knows the new settings, and keeps everything else in your file as it is.
