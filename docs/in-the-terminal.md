---
title: In the terminal
description: Selection, find, prompts, links, notifications, the git overlay and the other features of a Benches terminal.
page_type: concept
weight: 40
---

# In the terminal

Each tab is a full terminal, emulated by Ghostty's libghostty-vt. It supports true colour, hyperlinks, the Kitty graphics protocol and Nerd Font icons, which Benches sizes as Ghostty does.

## Selection

Selection works as it does in Ghostty:

- Double-click selects a word, or a whole URL. The [`selection-word-chars`](configuration.md#terminal) setting decides where a word ends.
- Triple-click selects a line. `⌘`-triple-click selects a command's output.
- Shift-click, or Shift and an arrow key, extends the selection.
- In a program that uses the mouse, hold Shift to select text. A program can ask to get Shift-clicks itself.
- `⌘A` selects everything, and **Select last command output** in the command centre selects what the last command printed.

Click in the command that you are typing to move the shell's cursor there. This needs a shell that asks for it in its [prompt marks](#find-and-prompts), as fish 4.1 and Ghostty's integration scripts for zsh and Bash do. The [`cursor-click-to-move`](configuration.md#terminal) setting turns it off.

Right-click selects the word or link under the pointer, and opens a menu with Copy, Paste and Select All.

Programs can read and set the clipboard's text with OSC 52, or with Kitty's clipboard protocol, OSC 5522. By default, Benches lets them set it, and asks before they read it. The [`clipboard-read` and `clipboard-write`](configuration.md#terminal) settings change this. On Linux, programs can use the primary selection in the same way.

Over OSC 5522, a program can also read other types, such as images and HTML, and list the types that the clipboard holds. Listing them needs no permission, unless `clipboard-read` is `deny`. A read of more than 32 MiB fails.

## Find and prompts

Press `⌘F` to find text in the scrollback. Benches highlights every match. On macOS, find opens with the text that you last searched for in another app, and shares yours once you step through its matches.

![Matches highlighted in scrollback](images/find.png)

Press `⌘↑` and `⌘↓` to scroll to the previous and next prompt, `⌘Page Up` and `⌘Page Down` to scroll by a page, and `⌘Home` and `⌘End` to go to the top and the bottom.

Press `⌘K` to clear the screen and the scrollback. While a command runs, the line with the cursor stays. On the alternate screen, where programs such as Vim draw, it does nothing.

Jumping between prompts, selecting a command's output and [command notifications](#notifications) need a shell that marks its prompts with OSC 133, as fish does. Other shells need an integration script that adds the marks, such as Ghostty's.

## Links and files

Hold `⌘` over text to see where it goes. Text that links somewhere has a dotted underline. `⌘`-click opens:

- A hyperlink that a program printed with OSC 8, or a URL, in your browser.
- A file name that exists in the shell's folder, such as `src/app.rs:12`. A text file opens in your [`editor-command`](configuration.md#files-and-git), at the line if there is one. An image or a PDF opens in its default app.

Other files, and text files when `editor-command` is unset, only show in the file manager. Opening them could launch a program that the output merely named.

On macOS, `⇧⌘`-click previews any file name in Quick Look instead, which shows the file without opening it in an app.

## Notifications

A tab that you aren't looking at shows a dot when it wants your attention, and so does its project in the sidebar. The dot clears when you show the tab. A tab whose last command failed turns red.

Benches marks a tab, and posts a system notification, when a program in it:

- Rings the bell. A bell in a window without focus also asks for your attention.
- Posts a notification with OSC 9 or OSC 777.
- Reports that it's waiting for your input, permission or answer.

Click the notification to show the tab. The tab you're typing in posts none, unless the command centre or find has the keys.

To also mark a tab when a long command finishes in it, set [`notify-on-command-finish`](configuration.md#terminal) to `unfocused`. [`notify-on-command-finish-after`](configuration.md#terminal) sets how long counts as long.

Programs can also show progress in their tab with OSC 9;4. When a program doesn't say how far along it is, a short segment slides along the bar.

When a program such as Claude Code reports its status with OSC 7501, its tab shows the sliding bar while the program works, and otherwise a symbol before the title:

| Symbol | Meaning |
| --- | --- |
| Asterisk | It's idle or done. |
| Yellow asterisk | It's waiting for you. |
| Red asterisk | It failed. |

A tab in the background lights up briefly when its program finishes. While its program waits for you, a yellow light runs round the tab until you open it. Any tab flashes red when its program fails.

## Held keys

A key that you hold repeats, at the speed set in your system's keyboard settings. On macOS, holding a letter doesn't open the accent menu as it does in other apps. To get the menu instead, run this command and restart Benches:

```sh
defaults write dev.dewet.benches ApplePressAndHoldEnabled -bool true
```

## Secure keyboard entry

On macOS, Benches turns on secure keyboard entry while a program reads a password, so other apps can't read your keystrokes. The [`auto-secure-input`](configuration.md#terminal) setting turns this off. To turn secure keyboard entry on or off by hand, choose **Toggle secure keyboard entry** in the command centre.

On Wayland, Benches asks your input method not to remember what you type while a program reads a password.

## Git overlay

Press `⌘G` to open `lazygit` in the project's folder, over the terminal. Press `⌘G` again to hide it, with lazygit still running. The [`git-command`](configuration.md#files-and-git) setting runs another program, or hides the overlay. The terminal shows through the overlay, blurred; [`overlay-opacity`](configuration.md#appearance) sets how much.

![lazygit over the terminal](images/git.png)

Benches draws the symbols of lazygit's detailed commit graph, whose lines and commits join up. lazygit chooses that graph by itself only in terminals that it knows by name, so turn it on in [lazygit's own configuration](https://github.com/jesseduffield/lazygit/blob/master/docs/Config.md):

```yaml
gui:
  commitGraphStyle: detailed
```

## Zoom

Press `⌘=` and `⌘-` to make the font bigger or smaller, and `⌘0` to go back to the [configured size](configuration.md#font).
