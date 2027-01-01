---
title: Contributing
description: Build Benches, run its checks, and find the guides for changing its code and docs.
page_type: overview
weight: 130
---

# Contributing

To build Benches, install what [Build from source](../installation.md#build-from-source-on-macos) lists, then run it from the checkout with `cargo run`. Start with [Architecture](../architecture.md) to see how the parts fit together.

Before you send a change, run the checks that CI runs:

```sh
.github/check-import-cycles
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
scripts/docs      # when the change touches the docs
```

With [just](https://just.systems) installed, `just check` runs the first two lines and `just docs` the third. `just` lists the other recipes, such as `just snap` and `just schemas`.

To run `just check` before each push, turn on the repository's Git hooks once per clone:

```sh
git config core.hooksPath .githooks
```

The hook skips pushes that change only files the tests never read, such as `scripts/`. `git push --no-verify` skips it for one push.

A change is ready when it works in the real app, not only when the tests pass. [Testing](testing.md) covers checking a change by hand. On macOS, `scripts/install --fast` installs the app without link-time optimisation, which takes most of a release rebuild. Before you measure speed, install without `--fast`.

These pages go into detail:

- [Testing](testing.md): the tests, headless snapshots, filming the app, and the Linux build.
- [Performance](performance.md): measure throughput, compare two builds and profile them.
- [Plugin design](plugin-design.md): why plugins are processes that speak JSON Lines.
- [Writing docs](writing-docs.md): where a page goes, which type it is, and the style to follow.
- [Glossary](glossary.md): the terms that the code and docs use, each with one meaning.

[`AGENTS.md`](https://github.com/garthdw/benches/blob/main/AGENTS.md) holds the commands and the Rust coding guidelines, for people and coding agents alike.

## Releases

Publishing a GitHub release for a `vX.Y.Z` tag runs the `release` workflow. One job bundles an Apple silicon build versioned from the tag, without access to any secrets. Once you approve the `release` environment, a second job signs the app with the hardened runtime and the Apple Development certificate in that environment's secrets. It attaches the app to the release as a zip. It then commits the cask for that zip to the `garthdw/homebrew-tap` repository, with the `HOMEBREW_TAP_GITHUB_TOKEN` secret. Bump the workspace version in a pull request before you tag.
