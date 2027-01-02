---
title: Plugin design
description: Why command centre plugins are processes that speak JSON Lines, and how the host runs them.
page_type: concept
weight: 40
---

# Plugin design

Plugins are separate executables. A `plugin.toml` manifest describes each one, and Benches speaks to it in JSON Lines. They return rows and effects, and the command centre stays the only code that touches the UI. The bundled `worktrunk` and `places` plugins use the same interface as a plugin of yours. [Plugin reference](../plugins/reference.md) describes the manifest and the protocol. This page explains the choices.

## Decisions

| Question | Decision | Why |
| --- | --- | --- |
| Runtime | External process: a manifest plus any executable | Extends `process::run` (login shell, process group, timeout, `Cancel`); crash-isolated; any language |
| Wire format | JSON Lines on stdin/stdout | Spawn cost dominates; scripts and `wt` already speak JSON (see [Alternatives](#alternatives-considered)) |
| Plugin powers | Return data only: rows and effects | The host runs a closed effect vocabulary on the UI thread; plugins never touch `State` |
| When a process runs | Only on invoke or a dynamic lookup | Commands, template prefix rows and row-action labels come from the manifest; a command's `fill` and a prefix's `tray` need no process |

## Concepts

A plugin adds **contributions** to the command centre; the host owns the rows and runs the results.

| Contribution | What it adds | Process? |
| --- | --- | --- |
| `command` | A static palette command, fuzzy-ranked with `COMMANDS`; `fill` prefills the input or `invoke` runs the plugin | Only with `invoke` |
| `prefix` | Claims a query prefix. A template row (label + `arg` pattern) or a dynamic, debounced `query`; `tray` runs a command in the drawer instead of invoking the plugin | Template: on Enter only; never with `tray` |
| `row_action` | A secondary action on a host **subject** row, bound to ⌘↵ or shown as an alternative | On invoke |
| `provider` | A debounced search source merged into ordinary queries, yielding subjects | Per lookup |

- **Subject**: a typed row the host owns, passed to plugins as context. Only `folder{path}` exists; projects, tabs and drawer processes could follow.
- **Page**: a sub-list pushed by an invoke that returns rows, filtered on its visible labels as the user types (see [Filtering pages](#filtering-pages)); Esc pops.
- **Busy**: a long-running invoke showing the manifest's `busy` text, cancelled with Esc.
- **Effect**: what the host does with a result: `open_project{path}`, `open_tab{title,command?,cwd?}`, `open_tray{command,cwd?}`, `switch_project{root}`, `move_project{path}`, `run_command{id}`, `fill{text}`, `open_url{url}`, `error{message}`, `close`.

### Filtering pages

A page filters on what each row shows, so every keystroke visibly narrows the list. Matching hidden text, such as the `/Users/<name>` behind a `~` path, would keep rows that don't visibly match.

- **Host-side by default**: each keystroke ranks the page's rows with `fuzzy_match`, the scorer commands use, against the row's `label` and optional `detail`. The page hides rows that don't match and puts the best match first, with no round trip to the plugin.
- **Highlighting**: the page emphasises matched characters, so it's clear why a row stayed.
- **`keywords`**: a row may list extra words that match but aren't shown, such as a full path. A keyword-only match ranks below any label match.
- **`"filter":"plugin"`**: a page too large to send whole answers its rows with `"filter":"plugin"`. The host then sends a debounced `query` with the typed text, through the `Lookup` that the command centre's folders use. It shows the rows that come back in the plugin's order, highlighting what matches without hiding the rest.
- **Selection**: it stays on the same row while that row still matches, else returns to the top, as `poll_selection` does for the main list.

## Process model

Plugin calls never block the UI thread: requests run on worker threads and answers come back over mpsc plus the window's `Waker`, through `spawn_waking`.

```mermaid
flowchart LR
  palette["Command centre<br>UI thread"] -- invoke or query --> worker[Worker thread] --> plugin[Plugin process]
  plugin -- "rows, effects or error" --> worker
  worker -- "mpsc and Waker" --> poll["poll runs the effects"]
```

- **oneshot** (the default): spawn per request through the login shell in the plugin's folder, request on stdin, response on stdout, exit. A run that fails without answering shows its last stderr line. Cancel kills the process group, as `process::Cancel` does.
- **persistent** (`mode = "persistent"`): the host starts it through the login shell on the first request, then keeps it for the app's life.
  - The host multiplexes requests by `id`, and the plugin may answer them in any order.
  - The host sends a timed-out or cancelled request's `cancel` line, and drops its late answer; the process keeps running.
  - When the process exits, every waiting request fails with its last stderr line, and the next request starts it again.
  - Only a persistent plugin can have panels. A line it writes without an `id` but with a `panel` is a push, which joins that panel's `PanelFeed` queue. The router reads only a line's `id`, `panel`, `view` and `patch` fields, keeping a view's JSON as raw text. A later whole view replaces the queue, so a run of views costs one parse when the panel takes them once a frame. When the process exits, its panels hear why.
  - **Reload config** ends the old process group, and a plugin should exit when its stdin closes.
  - The host notices an exit by waiting on the process, not by its stdout closing, which a child that another thread forks can briefly hold open on macOS.
  - It saves starting the login shell for each call: `fish -l -i -c true` measured 60–170 ms, and `wt list` 250 ms end to end.
- **`benches_plugin::serve`**: a Rust plugin's loop for either mode, answering each request on its own thread. A `cancel` line fires the request's `Cancel`. That kills the process group of the command that the request runs through `command::output`, from `benches-command`, which Benches runs its own commands with. So Esc on the `worktrunk` plugin's `wt switch --create` still ends `wt` and its hooks.
- **Timeouts**: the manifest's `timeout`, defaulting to 5 s, as the jump command's does.
- **Sharing**: `Fleet` holds one set of plugins for the app, shared across windows. The host drops stale responses by their `id`.

## Where it lives

The host is in `benches-core`, so it stays free of Rune; only the glue for the command centre and the panels sits in the app.

| Location | Holds |
| --- | --- |
| `crates/benches-plugin` (`plugin.rs` root) | Protocol and manifest types, serde only, and `strip_escapes` and `abbreviate_home`; shared by the host and Rust plugins |
| `benches-core::process` | `run`, `login_args` and `Cancel`, with errors naming the command |
| `benches-core::plugins` | Discovery, manifest validation, `requires` probing, oneshot and persistent runners |
| `benches-model::contributions` | Finding plugins, and the rows, commands and row actions that their manifests offer |
| `benches-model::action` | `Action::Plugin`, and matching rows with what is typed |
| `src/palette_state.rs` | `Mode`, with its `Page` and `Busy`; ranking bands |
| `src/plugins.rs`, `src/commands.rs` and `src/palette.rs` | Calling plugins; running their effects; the command centre's view |
| `benches-model::work` | The debounced `Lookup` that folders and dynamic prefixes share |
| `benches-model::dock`, `src/docking.rs` and `src/panel.rs` | The dock of each project's panels: opening and closing them, their rows, keys and selection |
| `plugins/worktrunk/` (`benches-worktrunk`) and `plugins/places/` (`benches-places`) | The bundled plugins |

**Ranking**: prefix rows first, such as `wt` and `wts`; plugin commands fuzzy-ranked with `COMMANDS`; row actions as ⌘↵ hints.

**Discovery**: bundled plugins first (`Benches.app/Contents/Resources/plugins`, or `PREFIX/share/benches/plugins` on Linux beside terminfo, through `dirs.rs`; a debug build reads the source tree's `plugins/`), then `~/.config/benches/plugins/*`. A bundled plugin's executable sits beside the app's (`Contents/MacOS`, `PREFIX/bin`), where code belongs in a signed bundle. A user plugin with the same name overrides a bundled one. `enabled = false` in `[plugins.worktrunk]` turns one off, as does the older `plugins.disabled = ["worktrunk"]`, and Reload Config rescans.

**Shortcuts**: the config's `[keys]` table takes `plugin:command`. Benches checks the chord but not that the command exists, as one config can serve machines with different plugins.

**Settings**: a manifest's `[[setting]]` tables declare what `[plugins.<name>]` may hold beside `enabled`, so one description gives the settings window its controls and the plugin its defaults. `Config` keeps the values unchecked, as it's read before the plugins are. `Plugin::configure` checks them on each load, and `invoke` and `open_panel` add them to the request. A change loads the plugins again, so a persistent plugin never needs to hear of new values.

**Trust**: plugins run with the user's privileges, like their shell config. Arguments go in as argv, never spliced into a script, as `login_args` does. No sandbox, and [Write a plugin](../plugins/write-a-plugin.md) says so.

## Alternatives considered

### Protobuf instead of JSON

Rejected: the cost is the process, not the encoding.

- Process and login-shell start take 60–250 ms. Encoding a few hundred rows as JSON takes microseconds, so protobuf saves nothing visible.
- A shell script can write JSON with `jq`, people can read it in logs, and `wt` already emits it. Protobuf needs codegen per language and length-prefixed framing that scripts can't easily produce.
- The real speed lever is persistent mode, which works with any format. `"v":1` on every message leaves room for a binary framing if a measured need appears.

### C-ABI dynamic libraries

Rejected. A C ABI (`extern "C"`, `#[repr(C)]`, or `abi_stable`/`stabby`) does survive Rust compiler changes, unlike a C++ ABI, but it loses here:

- **No speed gain.** Palette plugins mostly shell out, so in-process calls save microseconds and still need a worker thread.
- **Crash blast radius.** A segfault, UB or a panic across FFI aborts the app and every terminal session in every window. A crashed process is an error line.
- **Breaks the fd rule.** Every fd the app opens must be close-on-exec from the start, or shells that other threads spawn inherit it. Nothing can hold in-process plugin code to that.
- **macOS signing.** Notarisation needs the hardened runtime, whose library validation refuses dylibs that another team signed, unless the app has `disable-library-validation`. macOS also quarantines downloaded dylibs. `scripts/sign` enables the hardened runtime without that entitlement.
- **Distribution and lifecycle.** Builds per OS, architecture and glibc; unsafe glue; and `dlclose` is unsafe in practice, so Reload Config couldn't reload plugins.

If a hot-path hook (per frame, per keystroke, output filters) is ever needed, WASM is the in-process option: a stable ABI, contained faults and no ambient fds. Contributions and effects don't depend on the transport, so it could come without changing the command centre.

## Open questions

- Project-local plugins (`.benches/plugins` in a repo) would need a trust prompt.
- Hooks beyond the command centre (tab lifecycle, sidebar badges, notifications) are out of scope; subjects and effects could extend to them.
- Should `!` shell history and the jump command become built-in plugins? Both stay native, and the jump command is a built-in folder provider beside the plugins' ones, whose folders plugins' row actions extend.
