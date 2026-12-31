---
title: Installation
description: Install Benches with Homebrew or from the macOS release, or build it from source on macOS or Linux.
page_type: guide
weight: 10
---

# Installation

Release builds are for macOS 13 or later on Apple silicon. On Linux, and on Intel Macs, build Benches from source.

## Install with Homebrew

```sh
brew install garthdw/tap/benches
```

This also links the `benches` command for the [command line](command-line.md). `brew upgrade` installs new releases, and leaves a running Benches open: quit and reopen it to use the new one. Each release has the same signature, so macOS keeps the Full Disk Access permission.

## Install on macOS

1. Download the zip from the [latest release](https://github.com/garthdw/benches/releases/latest).
2. Unzip it, and move `Benches.app` to `~/Applications` or `/Applications`.
3. Open Benches. The app isn't notarised, so macOS blocks the first launch.
4. Choose **Open Anyway** in System Settings → Privacy & Security.

Instead of steps 3 and 4, you can remove the quarantine flag that macOS blocks the launch for:

```sh
xattr -dr com.apple.quarantine /Applications/Benches.app
```

### Give programs access to their data

Programs that you start in a tab run with Benches' privacy permissions. If one can't read its own data, add Benches under Full Disk Access, as you would any other terminal. For example, Firefox opened by `granted` reports a missing profile without it.

1. Open System Settings → Privacy & Security → Full Disk Access. Benches offers to open this page once, on its first launch without the permission.
2. Add Benches, and turn it on.
3. Quit and reopen Benches.

## Build from source on macOS

You need:

- The Rust toolchain pinned in [`rust-toolchain.toml`](https://github.com/garthdw/benches/blob/main/rust-toolchain.toml). rustup installs it.
- Zig 0.17.x on your `PATH`, to build libghostty-vt.
- [`cargo-about`](https://github.com/EmbarkStudios/cargo-about), to list the licenses of the software in Benches: `cargo install cargo-about --features cli`.

With Rust installed, `scripts/setup` installs `cargo-about`, and Zig if you have Homebrew.

To run Benches from the checkout:

```sh
cargo run
```

To build a signed `Benches.app` into `~/Applications`, relaunch a running copy, and link `~/.local/bin/benches` to it for the [command line](command-line.md):

```sh
scripts/install
```

## Build from source on Linux

Besides Rust and Zig, the build needs a C toolchain and [`cargo-about`](https://github.com/EmbarkStudios/cargo-about), to list the licenses of the software in Benches: `cargo install cargo-about --features cli`. Benches needs libxkbcommon, which it loads when it starts, and a Vulkan driver. Mesa's drivers include lavapipe, which draws without a GPU. On X11 it also needs `libxkbcommon-x11-0`.

1. Install Rust with [rustup](https://rustup.rs), then the rest:

   ```sh
   scripts/setup
   ```

   On Debian, Ubuntu and Arch, it installs the missing system packages with `sudo`, then `cargo-about`. It installs Zig only on Arch. Elsewhere, install Zig 0.17.x yourself, as well as your distribution's equivalents of these packages:

   ```sh
   sudo apt install build-essential libxkbcommon0 libxkbcommon-x11-0 mesa-vulkan-drivers ncurses-bin python3
   ```

2. Build and install Benches, its bundled plugins, Ghostty's terminfo entry, and a desktop entry with an icon into `~/.local`:

   ```sh
   scripts/install-linux
   ```

   To install somewhere else, pass a prefix whose `bin` is on your `PATH`, such as `scripts/install-linux /usr/local`.

3. Open Benches from your app launcher, or run `benches`.

`cargo run --release` also runs Benches, without the bundled plugins, the terminfo entry or the icon.

Desktop environments usually provide the rest:

- fontconfig, to find fonts.
- An XDG desktop portal with a file chooser, such as `xdg-desktop-portal-gtk`, for the folder picker. `xdg-desktop-portal-wlr` alone has none.
- A notification daemon, for [notifications](in-the-terminal.md#notifications).
- `xdg-open`, to open links.

## Where Benches keeps its files

| What | macOS | Linux |
|------|-------|-------|
| Config, your themes and your plugins | `~/.config/benches` | `~/.config/benches` |
| The saved layout | `~/.config/benches/state.json` | `~/.local/state/benches/state.json` |
| The log of a launch without a terminal | `~/Library/Logs/benches.log` | `~/.local/state/benches/benches.log` |
| The report of a crash, until the next launch moves it to the log | `~/.config/benches/crashes` | `~/.local/state/benches/crashes` |

`XDG_CONFIG_HOME` replaces `~/.config` on both systems, and on Linux `XDG_STATE_HOME` replaces `~/.local/state`. If Benches stops responding for a moment, the log says what it was doing.

Themes are also found where Ghostty installs them: in `Ghostty.app` on macOS, and in a folder such as `/usr/share/ghostty/themes` on Linux.
