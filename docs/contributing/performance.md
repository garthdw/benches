---
title: Performance
description: Measure Benches' throughput with vtebench, compare two builds, and profile where the CPU time goes.
page_type: guide
weight: 20
---

# Performance

`scripts/bench` runs [vtebench](https://github.com/alacritty/vtebench) inside real Benches windows. Each window gets a home folder of its own, so your config, layout and history stay out of the numbers. The windows open without taking focus, so you can keep working while it runs.

## Before you start

Install vtebench, and samply to profile:

```sh
cargo install vtebench samply
```

The first run clones vtebench's benchmark scripts into `target/vtebench`.

## Measure a build

To measure the current code, run `scripts/bench`. It builds the release binary, runs every vtebench suite three times for 10 seconds each, and prints the mean time per suite:

```sh
scripts/bench
scripts/bench -s dense_cells -s scrolling --secs 5 --rounds 5
```

`-s` picks a suite by the name of its folder in `target/vtebench/benchmarks`. The results, with vtebench's `.dat` files, go to `target/bench/`, in a folder named after the time of the run. Lower is faster.

## Compare two builds

To compare builds, copy each release binary somewhere outside `target/`, then pass the copies:

```sh
cp target/release/benches /tmp/benches-before
# change the code and build again
cp target/release/benches /tmp/benches-after
scripts/bench -s scrolling /tmp/benches-before /tmp/benches-after
```

The script alternates the binaries round by round, so a change in load hits both alike. Other work on the machine still moves the numbers:

- Each line shows the load average when the run started. Compare runs with similar load.
- Trust a difference that holds in every round, not only in the means.
- Compare whole-suite runs. One suite can leave state behind that slows the next, such as a full glyph atlas.

## Profile

To see where the time goes, add `--profile`. The script records each run with samply, then prints CPU time by thread, by component and by the functions that use it:

```sh
scripts/bench --profile -s medium_cells
```

The report counts CPU time, not waiting, and gives each function its self time. `scripts/profile-report RUN_DIR` prints the report again for one run's folder. To browse a profile, open its `profile.json.gz` with `samply load`.

The terminal threads have no names in the report. Tell them apart by their top functions:

| Thread | Top functions |
|--------|---------------|
| PTY reader | `read` and `__select`, in the kernel |
| Terminal actor | `terminal.c.terminal.vt_write` and other `terminal.` functions from libghostty-vt |
| Glyph rasterisers | CoreGraphics or swash, with lowered priority |
| UI | `benches`, the main thread: Rune, the compositor and AppKit |

[Architecture](../architecture.md) describes what each thread does.
