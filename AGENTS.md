# AGENTS.md

This file provides guidance to AI coding agents when working with code in this repository.

Benches is a native workspace where each project is a group of terminals, built on [Rune](https://github.com/anomalyco/rune) (UI) and `libghostty-vt` (terminal emulation). It runs on macOS and on Linux, where it is built from source; releases are macOS only. `docs/installation.md` lists the Linux packages.

## Commands

The toolchain is pinned in `rust-toolchain.toml`. Building `libghostty-vt` needs Zig 0.17.x on `PATH` (or selected through `ZIG`).

```sh
cargo run                                   # open the app with a live shell
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test   # every crate, via default-members
.github/check-import-cycles                 # fails when modules of the app or its UI crates import each other in a circle
cargo test ctrl_c_interrupts                # single test, by name substring; some tests spawn real shells
BENCHES_DBUS_TESTS=1 cargo test -p benches-platform dbus   # Linux: notifications against private dbus-daemons
cargo run -- --snap out.png --scene fixture --size 620x300   # headless render of fixture VT content
cargo run --release --features tooling -- --snap out.png --scene fixture   # release builds need `tooling` for headless flags
cargo test --features swash && cargo run --features swash -- --snap out.png --scene unicode   # the Linux font backend on macOS, to compare with CoreText
cargo run -- config init                    # write a commented config.toml and its schema file; refuses to overwrite
cargo run -- config migrate                 # refresh the schema file and the `#:schema` line of an existing config.toml
cargo run -- config schema > schema/config.schema.json   # regenerate the committed schema
cargo run -- plugin schema > schema/plugin.schema.json   # regenerate the committed plugin.toml schema
cargo run -- plugin invoke worktrunk list --project .   # send a plugin one request as the command centre would, print its answer; also --arg, --query
scripts/nerd-font-table PATH/nerd_font_tables.zig   # regenerate crates/benches-font/src/nerd_font_table.rs from Ghostty's generated table, then cargo fmt
scripts/setup                               # install what the build needs and the machine lacks: system packages (pacman, apt), Zig (pacman, Homebrew), cargo-about
scripts/setup-docs                          # install what scripts/docs needs and the machine lacks, through Homebrew: Hugo, Vale, Go, Node
scripts/bundle                              # macOS: release build into a signed target/release/Benches.app, without installing
scripts/sign APP                            # macOS: sign an assembled Benches.app with the hardened runtime; scripts/bundle and release.yml run it
scripts/install                             # macOS: scripts/bundle, then into ~/Applications/Benches.app, relaunching a running copy; links ~/.local/bin/benches if absent; `--fast` skips LTO, to try a change sooner
scripts/icon                                # macOS: regenerate assets/benches.icns and benches.png from scripts/icon.swift
scripts/licenses target/Resources/licenses.json   # the About page's third-party licenses, here for debug builds; the bundle and install scripts run it
scripts/film EVENTS.json OUT.mp4            # film (or `OUT.png --at 5`) the app with a real shell and scripted input, for PRs; see the `pr` skill
scripts/doc-images [NAME...]                # retake the command centre screenshots in docs/images from a made-up home folder
scripts/install-linux [PREFIX]              # Linux: release build into PREFIX (default ~/.local): bin/, share/benches/{terminfo,plugins,licenses.json}, a desktop entry and icon
scripts/docs                                # lint the docs, check links and diagrams, build the site; `scripts/docs serve` previews it
scripts/bench [-s SUITE] [--profile] [BIN...]   # vtebench in isolated, unfocused windows; A/B of binaries; samply report
```

The `justfile` wraps the common ones (`just` lists them; `just check` runs the import cycle check, fmt, clippy and the tests).

`cargo run` builds only the app. A debug build also loads the source tree's `plugins/`, whose executables (`benches-worktrunk`, `benches-places`) it finds beside its own once `cargo build` or `cargo test` has built them, and offers worktrunk only where `wt` is installed and places only where `zoxide` is.

[`docs/contributing/testing.md`](docs/contributing/testing.md) lists what the tests need on Linux (packages, fonts, D-Bus), and what CI runs.

`scripts/bundle` and `scripts/install-linux` need `cargo-about` (`cargo install cargo-about --features cli`): `scripts/licenses` writes the third-party licenses on the settings' About page. `about.toml` lists the licenses it accepts for crates, and `notices/` holds the entries kept by hand (Ghostty, the Zig and C libraries linked into libghostty-vt, the Symbols Nerd Font). Code ported from Ghostty says so in a header comment.

`--snap`, `--scene` and the other headless flags come from Rune. Scenes are registered in `AppSpec::scenes` in `window_app` in `src/app.rs`.

`scripts/install` uses the pinned Rune checkout's installer and launches the app with a Finder-like environment, so nothing from the calling terminal leaks into tabs. It signs with the identity in `MAC_APP_SIGN` (create an Apple Development certificate in Xcode → Settings → Accounts → Manage Certificates; `security find-identity -v -p codesigning` lists it), or ad hoc without one, in which case macOS may ask again for folder access after each install, and a Full Disk Access grant must be added again. A bundled app logs to `~/Library/Logs/benches.log`. On Linux, a launch whose stderr isn't a terminal logs to `~/.local/state/benches/benches.log` (`dirs::log_file`).

## Architecture and docs

Read [`docs/architecture.md`](docs/architecture.md) before changing code: the crates, the one-way data flow from the PTY to the screen, threading and fd rules, rendering, fonts, the workspace, windows and drags, input, links, plugins and platform code. [`docs/contributing/plugin-design.md`](docs/contributing/plugin-design.md) explains the plugin host.

`docs/` is the user and contributor documentation, published as a site from `docs-site/`. When a change makes a page wrong or incomplete, update it in the same change, following [`docs/contributing/writing-docs.md`](docs/contributing/writing-docs.md), and run `scripts/docs`. Tests fail when `docs/keyboard-shortcuts.md` misses a command's shortcut, or `docs/configuration.md` or `docs/plugins/reference.md` misses a setting.

## Rust coding guidelines

- Prioritize code correctness and clarity. Speed and efficiency are secondary priorities unless otherwise specified.
- Do not write organizational or comments that summarize the code. Comments should only be written in order to explain "why" the code is written in some way in the case there is a reason that is tricky / non-obvious.
- Prefer implementing functionality in existing files unless it is a new logical component. Avoid creating many small files.
- Avoid using functions that panic like `unwrap()`, instead use mechanisms like `?` to propagate errors.
- Be careful with operations like indexing which may panic if the indexes are out of bounds.
- Never silently discard errors with `let _ =` on fallible operations. Always handle errors appropriately:
  - Propagate errors with `?` when the calling function should handle them
  - Use `.log_err()` or similar when you need to ignore errors but want visibility
  - Use explicit error handling with `match` or `if let Err(...)` when you need custom logic
  - Example: avoid `let _ = client.request(...).await?;` - use `client.request(...).await?;` instead
- When implementing async operations that may fail, ensure errors propagate to the UI layer so users get meaningful feedback.
- Never create files with `mod.rs` paths - prefer `src/some_module.rs` instead of `src/some_module/mod.rs`.
- When creating new crates, prefer specifying the library root path in `Cargo.toml` using `[lib] path = "...rs"` instead of the default `lib.rs`, to maintain consistent and descriptive naming (e.g., `main.rs`).
- Avoid creative additions unless explicitly requested
- Use full words for variable names (no abbreviations like "q" for "queue")
- Use variable shadowing to scope clones in async contexts for clarity, minimizing the lifetime of borrowed references.
  Example:
  ```rust
  executor.spawn({
      let task_ran = task_ran.clone();
      async move {
          *task_ran.borrow_mut() = true;
      }
  });
  ```

## Verifying changes

A change is done when it works in the real app, not just when tests pass. Use `--snap --scene fixture` to inspect rendering. Rune's headless runs go through the same compositor, but a snapshot can't prove physical keyboard behaviour.

## Project workflow

- Decisions and follow-ups are recorded on GitHub issues, not in agent memory. Before starting work on an issue, read its comments: decisions recorded there are settled.
- How-tos and conventions belong in this file, `docs/` or a skill, never only in an agent's memory.
- Never rewrite pushed history: no force push, no amending a pushed commit. Restack by merging the base in.
- Every issue gets one type label (`feature`, `bug`, `perf`, `chore`, `docs`, `exploration`, `tracker`); `needs-decision` and `parked` mark status.
- A milestone is a deliverable: something that ships, with a description that says when it's done. It closes when it ships, and its "decisions and order" tracker issue drives it (the `milestone` skill). Ongoing concerns, such as performance, are labels, not milestones.
- Add dependencies with `cargo add` at their latest version, to `[workspace.dependencies]`, used from crates with `.workspace = true`.
- How-tos live as skills in `.claude/skills`: `pr`, `milestone`, `bump-deps`, `release`, `rune-app`, `rune-compositor`, `rune-input`, `rune-testing`, `libghostty-vt`. Read the one that fits before starting.
