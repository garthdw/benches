set positional-arguments

# List the recipes
default:
    @just --list --unsorted

# Install what the build needs: system packages, Zig and cargo-about
setup:
    scripts/setup

# Install what `just docs` needs, through Homebrew: Hugo, Vale, Go and Node
setup-docs:
    scripts/setup-docs

# Run what CI runs on the code
check:
    .github/check-import-cycles
    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test

# Format the code
fmt:
    cargo fmt

# Run the tests, such as `just test ctrl_c_interrupts` or `just test -p benches-core`
test *args:
    cargo test "$@"

# Check the Linux font backend, and compare it with CoreText on macOS
test-swash:
    cargo clippy -p benches-font --all-targets --features swash -- -D warnings
    cargo test -p benches-font --features swash

# Run the app from the checkout
run *args:
    cargo run -- "$@"

# Render a scene headless, such as `just snap unicode`
snap scene="fixture" out="target/snap.png" size="620x300":
    cargo run -- --snap "$2" --scene "$1" --size "$3"

# Run vtebench in Benches windows, such as `just bench -s scrolling` or `just bench --profile OLD NEW`
bench *args:
    scripts/bench "$@"

# Film the app with scripted input, such as `just film events.json out.mp4 --start 3`
film events out *args:
    scripts/film "$@"

# Regenerate the committed config and plugin schemas
schemas:
    cargo run -- config schema > schema/config.schema.json
    cargo run -- plugin schema > schema/plugin.schema.json

# Lint the docs, check their links and diagrams, and build the site
docs:
    scripts/docs

# Preview the docs at http://localhost:1313
docs-serve:
    scripts/docs serve

# macOS: build a signed Benches.app into target/release, or target/fast with `--fast`, without installing it
bundle *args:
    scripts/bundle "$@"

# macOS: build Benches.app into ~/Applications, relaunching a running copy, and link ~/.local/bin/benches; `just install --fast` skips link-time optimisation
[macos]
install *args:
    scripts/install "$@"

# Linux: build and install into a prefix (default ~/.local), with the plugins, terminfo and desktop entry
[linux]
install *prefix:
    scripts/install-linux "$@"

# macOS: regenerate assets/benches.icns from scripts/icon.swift
icon:
    scripts/icon
