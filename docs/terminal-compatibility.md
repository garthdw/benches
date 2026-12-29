---
title: Terminal compatibility
description: What programs in a Benches tab see as the terminal, and how to use Ghostty's terminfo over ssh.
page_type: reference
weight: 90
---

# Terminal compatibility

Benches emulates the terminal with Ghostty's libghostty-vt, so programs can treat it as Ghostty. Each tab's process starts as a login, interactive shell (`shell -l -i`), with this environment:

| Variable | Value |
|----------|-------|
| `TERM` | `xterm-ghostty` when Benches has Ghostty's terminfo entry, else `xterm-256color` |
| `TERMINFO` | The folder of Ghostty's terminfo entry, when Benches has it |
| `TERM_PROGRAM` | `ghostty`, or the [`term-program`](configuration.md#shell-and-tabs) setting |
| `TERM_PROGRAM_VERSION` | The Ghostty release that Benches' terminal matches, when `TERM_PROGRAM` is `ghostty` |
| `COLORTERM` | `truecolor` |
| `SHELL` | The [`shell`](configuration.md#shell-and-tabs) setting |
| `LANG` | The system's locale, when no other locale variable has a value |

When `TERM_PROGRAM` has another name, Benches removes `TERM_PROGRAM_VERSION`, which would belong to the terminal that you started Benches from. It always removes `OSC7577_TOKEN`, with which another terminal tells programs that it can resume them.

## TERM_PROGRAM

Programs such as some editors and prompts turn on features, such as hyperlinks, only for terminals that they know by name. `TERM_PROGRAM=ghostty` lets them. Some also check the version: Claude Code shows its progress in the tab only for a recent Ghostty. To report another name, such as `benches`, set `term-program`.

## Ghostty's terminfo entry

The macOS app, and a Linux build installed with `scripts/install-linux`, carry a compiled copy of Ghostty's `xterm-ghostty` entry. With it, programs such as Neovim use undercurl, synchronised output and true colour. Builds that run from the checkout with `cargo run` have no copy, and set `TERM=xterm-256color`.

### Over ssh

ssh passes on `TERM` but not `TERMINFO`, so a remote host without the entry can't use `xterm-ghostty`. Programs there may print `missing or unsuitable terminal`. To install the entry on a host once, run this in a Benches tab:

```sh
infocmp -x | ssh HOST tic -x -
```

## Escape sequences

libghostty-vt handles the sequences that draw text and move the cursor, as in Ghostty. Benches also supports these:

| Sequence | Does |
|----------|------|
| OSC 0 and 2 | Sets the tab's title. |
| OSC 4, 10, 11 and 12 | Sets or queries the palette, text, background and cursor colours. OSC 104, 110, 111 and 112 reset them. |
| OSC 21 | Sets, queries or resets the same colours, in Kitty's protocol. |
| OSC 7, OSC 9;9 and OSC 1337 `CurrentDir` | Reports the shell's folder, which file links and the saved layout use. Benches ignores folders on other hosts. |
| OSC 8 | Prints a hyperlink. |
| OSC 22 | Sets the shape of the mouse pointer, by its CSS name. Shapes that Benches doesn't have show as an arrow. Kitty's queries and shape stack aren't supported. |
| OSC 9 and OSC 777 | Posts a [notification](in-the-terminal.md#notifications). |
| OSC 9;4 | Shows progress in the tab. |
| OSC 7501 | Shows a [symbol for the program's status](in-the-terminal.md) in the tab, and tells you when it's waiting for you. |
| OSC 52 | Reads or sets the clipboard, as the [clipboard settings](configuration.md#terminal) allow. |
| OSC 1337 `Copy` | Sets the clipboard, as OSC 52 does. |
| OSC 5522 | Reads the clipboard, sets its text, and tells a program about a paste, in Kitty's clipboard protocol. Programs can read any type, such as an image, but set only text. |
| OSC 133 | Marks prompts, commands and their output, and says how a click moves the shell's cursor. |
| Kitty graphics protocol | Draws images. |
| [Glyph Protocol](https://github.com/raphamorim/rio/blob/main/specs/glyph-protocol.md) | Draws icons that a program supplies itself, so they need no special font. Benches takes them as `vg` and `glyf`, not as `colrv0` or `colrv1`. |
| Kitty keyboard protocol | Reports keys and modifiers that the older encoding can't. |
| XTSHIFTESCAPE | Lets a program that uses the mouse get clicks with Shift held, which otherwise select text. |
| Mode 2026 | Holds drawing until a program finishes its update. |
| Mode 2031 | Tells a program when the theme changes between light and dark. |

### Not supported

Benches ignores these, so programs that use them need another way:

| Sequence | Would do |
|----------|----------|
| OSC 66 | Draw text in other sizes, in Kitty's protocol. |
| OSC 72 | Drag and drop between a program and other apps, in Kitty's protocol. |
| OSC 99 | Post notifications with buttons and updates, in Kitty's protocol. Use OSC 9 or OSC 777 instead. |
| OSC 1337, other than `Copy` and `CurrentDir` | iTerm2's features, such as inline images and badges. |
| Sixel | Draw images. Use the Kitty graphics protocol instead. |
