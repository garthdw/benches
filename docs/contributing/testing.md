---
title: Testing
description: Run Benches' tests, render scenes headless, film the app, and test the Linux build.
page_type: guide
weight: 10
---

# Testing

The tests run against the real terminal library, fonts and, in some tests, real shells. Each crate's tests sit beside its code.

## Run the tests

```sh
cargo test                       # every crate
cargo test ctrl_c_interrupts     # the tests whose name contains the text
```

Some tests spawn real shells. A test that needs a shell that isn't installed, such as `fish` or `zsh`, skips itself.

The tests expect the default font, [Monaspace Neon](https://github.com/githubnext/monaspace). On macOS, install it with `brew install font-monaspace`.

To also run the Linux font backend on macOS, and compare it with CoreText:

```sh
cargo test --features swash
```

## Render a scene

A scene is a fixed terminal state with no process behind it, drawn by the same compositor as the app. To draw one to a PNG without opening a window:

```sh
cargo run -- --snap out.png --scene fixture --size 620x300
```

The scenes are `fixture`, `unicode`, `emoji`, `images`, `scrollback`, `scrollback-hover`, `find` and `link-preview`. `SCENES` in `src/scenes.rs` lists them. To check a rendering change, add a scene that shows it, and look at the PNG.

Release builds need the `tooling` feature for these flags: `cargo run --release --features tooling -- --snap …`.

With `tooling`, `--size` also sets a real window's size, as `--window-size` does in every build. See [Command line](../command-line.md).

A snapshot can't prove how the physical keyboard, the input method, the clipboard or live resizing behave. For those, run the app, and say which parts you couldn't check.

## Film the app

`scripts/film` runs the debug build headless, with a real shell, a home folder of its own and scripted input, and records a video or a still. Use it for the screenshots in pull requests and in these docs:

```sh
scripts/film EVENTS.json OUT.mp4 --start 3 --duration 12
scripts/film EVENTS.json OUT.png --at 5
```

`EVENTS.json` is a Rune `--script`: a list of key, text and pointer events with times. To give the app files or a config, prepare a folder and set `FILM_HOME` to it. The shell starts in its `project` folder.

## Test on Linux

On Linux, the tests also need:

- fontconfig's `monospace` family, an emoji font, Unifont, `/bin/bash` and `pgrep`. On Debian and Ubuntu: `sudo apt install fonts-dejavu-core fonts-noto-color-emoji fonts-unifont procps`. Add `zsh` for the tests that skip without it.
- Monaspace Neon's static fonts, from [its releases](https://github.com/githubnext/monaspace/releases), in `~/.local/share/fonts`.

Without a GPU, `--snap` draws with Mesa's lavapipe.

The notification tests start private D-Bus daemons, and run only when asked:

```sh
BENCHES_DBUS_TESTS=1 cargo test -p benches-platform dbus
```

## Continuous integration

The `ci` workflow runs on each pull request:

- On macOS, Clippy and the tests, when the change touches code whose behaviour differs on macOS.
- On Ubuntu, `.github/check-import-cycles`, `cargo fmt --check`, Clippy and the tests, a check of the dependencies' licences, and a `--snap` of the fixture scene, uploaded as the `linux-fixture` artifact. A change only to files this job never reads, such as `scripts/` and most of the docs, skips it.
- `scripts/docs`, which checks the docs.

`.github/test-paths.yml` lists the paths that decide the first two. Pushes to `main` run everything.
