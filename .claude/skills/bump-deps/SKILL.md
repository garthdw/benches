---
name: bump-deps
description: Bump Benches' dependencies (Rune, libghostty-rs and the Ghostty commit it builds, crates.io crates, the Rust toolchain, Zig and pinned GitHub Actions), report what changed upstream in Rune and libghostty between the old and new pins, offer new upstream features as follow-up work, verify, and update the rune-* and libghostty-vt skills for the new pins. Use for /bump-deps or any request to upgrade dependencies in this repo.
---

# Bump dependencies

Run these phases in order. Keep the user posted after each one.

## 1. Start

- Require a clean tree. Branch from `origin/HEAD` as `deps/YYYY-MM-DD` (`git fetch origin` first).
- Record the current pins:
  - Rune: the `rev` on `rune` in the root `Cargo.toml`, and on any `[patch.crates-io]` entries.
  - libghostty-rs: the `rev` on `libghostty-vt` in `[workspace.dependencies]`.
  - Ghostty: `GHOSTTY_COMMIT` in `~/.cargo/git/checkouts/libghostty-rs-*/<short rev>/crates/libghostty-vt-sys/build.rs`.
  - Toolchain: `rust-toolchain.toml`. Zig: `version:` under `mlugg/setup-zig` in `.github/workflows/*.yml`.
- Take baseline snapshots now, before anything moves, from every scene in `SCENES` (`src/scenes.rs`):
  `cargo run -- --snap <scratchpad>/before/<scene>.png --scene <scene>` (add `--size` if a scene needs one).

## 2. Find the latest upstream

```sh
git ls-remote https://github.com/anomalyco/rune refs/heads/dev        # Rune has no releases; apps pin `dev`
git ls-remote https://github.com/Uzaaft/libghostty-rs refs/heads/master
```

Benches pins libghostty-rs on the `ghostty-main` branch of the fork `garthdw/libghostty-rs`, which builds a Ghostty commit newer than any libghostty-vt release and adds `Terminal::mouse_shift_capture`. Go back to upstream once it builds Ghostty `277bf810` or later and has that getter. Until then, merge upstream's `master` into the branch.

Make blob-less clones in the scratchpad so `git log` and `git diff` between any two revs work:

```sh
git clone --filter=blob:none https://github.com/anomalyco/rune <scratchpad>/rune
git clone --filter=blob:none https://github.com/Uzaaft/libghostty-rs <scratchpad>/libghostty-rs
git clone --filter=blob:none https://github.com/ghostty-org/ghostty <scratchpad>/ghostty   # only if GHOSTTY_COMMIT moves
```

If Rune moved, install the new rev's `rune` CLI into the scratchpad, for phase 5:

```sh
cargo install --git https://github.com/anomalyco/rune --rev NEW rune-cli --root <scratchpad>/rune-cli
```

Read the new `GHOSTTY_COMMIT` from the new libghostty-rs rev's `crates/libghostty-vt-sys/build.rs` (`git -C … show NEW:crates/libghostty-vt-sys/build.rs`). If it moves past a Ghostty release (`.version` in its `build.zig.zon`, less any `-dev`, is the next one), set `GHOSTTY_VERSION` in `src/session.rs` to the latest `v*` tag it contains.

If neither Rune nor libghostty-rs moved, skip to phase 5 and say so.

## 3. Report the upstream changes

Show a report covering both deps. Delegate it to one `general-purpose` agent per dep in parallel when the ranges are large (more than about 30 commits), giving each agent the clone path, both revs and the questions below. Each answer must cite the rev or commit it comes from.

**Rune** (`OLD..NEW` in the Rune clone):
- `git diff OLD NEW -- CHANGELOG.md changelog/`. Rune's changelog lists changes that can move an app's output (goldens, layout, input), newest first, with the rev that introduced each. This is the primary source.
- `git log --oneline OLD..NEW`, plus `git diff --stat OLD NEW -- crates/rune/src crates/rune-core crates/rune-gpu crates/rune-text`.
- Root `Cargo.toml`: changes to `[patch.crates-io]` (patched crates added or removed), any third-party crate that Benches also depends on, and `rust-toolchain.toml`.
- `crates/rune/Cargo.toml`: the `default` feature list, for defaults Benches must now enable.

**libghostty-rs** (`OLD..NEW` in its clone):
- `git log --oneline OLD..NEW` and `git diff OLD NEW -- crates/libghostty-vt/src` for public API changes: new, renamed or removed types, methods, callbacks (`on_*`) and encoder options.
- Its `README.md`/`book-src` diff for documented behaviour changes.

**Ghostty** (only if `GHOSTTY_COMMIT` moved; `OLD..NEW` in the Ghostty clone):
- `git log --oneline OLD..NEW -- src/terminal src/input include/ghostty src/font/nerd_font_*.zig src/font/res`.
- `build.zig.zon`'s `minimum_zig_version`.
- Whether `src/font/res/SymbolsNerdFont-Regular.ttf` or the Nerd Font tables changed.

Structure the report as:
1. **Breaking for us.** Each changed or removed API that Benches uses, found with `rg` or `sem find` in `src/` and `crates/`, with the call sites.
2. **Behaviour changes.** Changelog items that can change Benches' output or input handling, even when it still compiles.
3. **New capabilities.** New APIs, callbacks, scenes or flags, terminal features (new OSC/DCS/CSI sequences, protocols, Kitty extensions) and performance work.
4. **Toolchain knock-ons.** Rust, Zig, Rune features and any shared crate versions that Benches must match.

Publish the report as an Artifact only if the user asks; otherwise print it.

## 4. Offer features

Choose the new capabilities that Benches could use. Check each against the code first: drop anything Benches already does or can't use (a web-only Rune feature, for example). For each candidate, name the upstream API, where it would go in Benches (file and function) and roughly how big the change is.

Ask with `AskUserQuestion` (`multiSelect: true`, one question per dep, up to four options each, best first; mention any further candidates in the question text). Record the picks. Implement them after the bump is committed (phase 9), not mixed into it.

## 5. Bump

Each bullet below is a separate logical change. Commit them in the order of phase 8.

**Rust toolchain.** Set `rust-toolchain.toml` to the latest stable release, and never below Rune's. Fix new clippy lints in their own commit.

**crates.io.** `cargo update`, then raise any requirement in `Cargo.toml`, `crates/*/Cargo.toml` or `plugins/*/Cargo.toml` that is behind its latest version (`cargo info <crate>`, or `cargo search`; `cargo-edit` isn't installed). Rune has no third-party GPU, text or D-Bus crates (it retired wgpu, parley and zbus for its own), so Benches' `fontique`, `harfrust`, `skrifa`, `swash` and `icu_properties` follow their latest releases, not Rune. They share `read-fonts` types, so move them together, and check `cargo tree -d -e normal --features swash` too: swash's loose `skrifa` requirement can keep an old copy (`cargo update -p skrifa@OLD --precise NEW`). Hold `zbus` at 5 until #146 moves it to 6. `cargo tree -d -e normal` must show no new duplicates.

Hold `blocking` at 1.6.2 (`cargo update -p blocking --precise 1.6.2`; `cargo update` and `rune pins sync` both undo it): 1.7.0 wakes idle zbus worker threads every 500 ms on Linux (found in Rune 2e4cf2cc). Drop the hold once a `blocking` release fixes that.

**Rune.** Run `<scratchpad>/rune-cli/bin/rune pins sync --rev NEW` from the repo root. It moves the `rune` dependency to the new rev, makes the `[patch.crates-io]` list match the one Rune requires at that rev (none, as of c2f0b1c7) and refreshes `Cargo.lock`. Then run `rune pins check`, which reads the `.rune-pin.json` that the sync wrote, and delete that file: Benches doesn't commit it. `rg -l OLD_REV` should find nothing. If the sync adds patch entries, add a comment above `[patch.crates-io]` saying why each crate is patched. `src/render.rs` uses Rune's wgpu-shaped GPU API through `use rune::wgpu;`, never the crates.io `wgpu`.

Benches builds Rune with `default-features = false`, so a feature that leaves Rune's `default`, or a new one that something now requires, silently drops out: without `text-edit`, for example, every text input is an inert stub and the palette and find tests panic. Diff `crates/rune/Cargo.toml`'s `default` list between the revs and read the changelog for features made opt-in. Benches keeps Rune's defaults except those the comment above the `rune` dependency excludes; enable a new default unless it falls in an excluded group, and check with `rg 'feature = "NAME"'` in the checkout what it gates.

**libghostty-rs.** Update the rev on `libghostty-vt`, then `cargo update -p libghostty-vt`. If `GHOSTTY_COMMIT` moved:
- Zig: if `minimum_zig_version` changed, update `setup-zig`'s `version:` in `ci.yml` (both jobs) and `release.yml`, "Zig 0.17.x" in `AGENTS.md` and `README.md`, and the Zig note in the `libghostty-vt` skill's `references/terminal.md`.
- Nerd Font table: if Ghostty's `src/font/nerd_font_tables.zig` changed, build, then run `scripts/nerd-font-table` on the copy in the build folder of the new release (`target/debug/build/libghostty-vt-sys/*/out/src/ghostty-COMMIT/src/font/nerd_font_tables.zig`, with `GHOSTTY_COMMIT` from `build.rs`; upstream names the folder `libghostty-vt-VERSION`), then `cargo fmt`.
- Bundled symbols font: if Ghostty's `src/font/res/SymbolsNerdFont-Regular.ttf` changed, copy it to `crates/benches-font/assets/` (it must be the non-Mono font Ghostty embeds).
- Code ported from Ghostty (`rg -l "Ghostty" src crates --glob '*.rs'` and check the header comments): note upstream changes to the ported originals in the report. Port them only if the user agrees.
- `notices/`: check the hand-kept entries (Ghostty and the Zig and C libraries linked into libghostty-vt) against Ghostty's `build.zig.zon` dependencies.

**GitHub Actions.** Update every `uses:` in `.github/workflows/` to its latest release, pinned by the full commit SHA with a `# vX.Y.Z` comment (`gh api repos/OWNER/REPO/releases/latest`, then `gh api repos/OWNER/REPO/commits/TAG --jq .sha`). Leave the docs workflow's `garthdw/docs-kit` pin to the next step.

**docs-kit.** It pins Hugo, Vale, Hextra and Mermaid for the docs site. Take its latest tag (`git ls-remote --tags https://github.com/garthdw/docs-kit`), run `hugo mod get github.com/garthdw/docs-kit@TAG` in `docs-site/`, and pin `uses:` in `.github/workflows/docs.yml` to that tag's commit. The docs workflow fails when the two differ.

**Schemas.** If `schemars`, `serde` or `toml` moved, regenerate both committed schemas (`cargo run -- config schema > schema/config.schema.json`, `cargo run -- plugin schema > schema/plugin.schema.json`) and keep them if they changed.

## 6. Fix and verify

- Fix every breaking change. Where Rune's changelog explains the migration, follow it.
- `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`. Also `cargo test --features swash`, and `cargo build --release --features tooling` to check that the release profile and LTO still build.
- Snap every scene again into `<scratchpad>/after/` and compare with `before/` (`cmp`, then view the images that differ). Explain each difference from the report's behaviour changes. Treat any unexplained difference as a regression.
- Launch the real app (`cargo run`) and check typing, scrolling, selection and a TUI. Say which behaviour changes from the report could not be checked headless (see the `rune-testing` skill).
- Linux: don't build locally. The Ubuntu CI job checks the PR, so watch it after pushing when the bump touched Linux-only code, D-Bus, the swash backend or Rune's Wayland or Vulkan code.

## 7. Update the dep skills

The skills in `.claude/skills/` (`libghostty-vt`, `rune-app`, `rune-compositor`, `rune-input`, `rune-testing`) describe the pinned APIs so that agents don't read the source. They must describe the new pins.

For each skill whose dep moved:
- Update the "Verified against … rev" line, the checkout paths (`~/.cargo/git/checkouts/<repo>-<hash>/<short rev>/…`; `ls ~/.cargo/git/checkouts/` shows the new one), and any versions on that line.
- For each fact in `SKILL.md` and `references/*.md`, check the source at the new rev, guided by the phase 3 diff: the files the skill's file map names, and the ones in `git diff --stat OLD NEW` that the skill covers. Fix anything that changed, remove what was removed, and add new APIs that fall within the skill's scope, in its existing style: terse, with the Benches-specific consequences.
- Record a scene-identity claim (such as "the `fixture`, `unicode` and `tray` scenes snap byte-identical on both" in `rune-testing`) only if you re-ran that check.
- If a new area doesn't fit any skill, ask before creating another skill.
- Update `AGENTS.md` if any architecture fact it states changed (for example Rune's vendored crates or the D-Bus stack).

Delegating this to one agent per skill is fine. Give each agent the old and new revs, the clone path, the skill's folder, and these rules. Review their diffs yourself before committing.

## 8. Commit

On the `deps/…` branch, following the global git rules, in order, each commit focused on one change:
1. Toolchain and crates.io bumps (plus their fixes).
2. GitHub Actions.
3. Rune, with its code fixes and the `rune-*` skill updates.
4. libghostty-rs/Ghostty, with Zig, the Nerd Font table, the font asset, the code fixes and the `libghostty-vt` skill update.
5. Regenerated schemas, if any.

Put the old and new revs and the main changes in each commit body, as a dash list. Fold in a skill fix that predates this bump (a stale rev line) too, and mention it.

## 9. Follow-ups

- Implement each feature the user picked in phase 4 as its own commit on the same branch, or on a new branch if the user prefers. Follow the repo's usual rules: test-first where behaviour is testable, verify in the real app, and update the relevant skill if the feature uses an API that the skill doesn't yet describe.
- Finally, use `AskUserQuestion` to ask whether to push and open a PR, and whether any rejected candidates should become issues.
