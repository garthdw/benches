---
title: Command line
description: The commands that the Benches executable takes, and where to find it.
page_type: reference
weight: 80
---

# Command line

Run without a command, `benches` opens the app. The other commands print or write a file, and exit. `benches --help` lists them.

| Option | Does |
|--------|------|
| `--window-size WIDTHxHEIGHT` | Sets the first window's size in points, such as `1600x1000`, instead of 960 by 640. Useful to compare terminals at the same grid size. |
| `-h`, `--help` | Prints the commands and options, and exits. |
| `-V`, `--version` | Prints the version, and exits. |

| System | Executable |
|--------|------------|
| macOS | `/Applications/Benches.app/Contents/MacOS/Benches` |
| Linux | `benches`, in the `bin` folder that `scripts/install-linux` installed it to |

Homebrew links `benches` into its `bin` folder. `scripts/install` links `~/.local/bin/benches` to the app that it installs in `~/Applications`, unless that file already exists. If you installed the app from the zip, to type `benches` instead of the path, link it into a folder on your `PATH`:

```sh
ln -s /Applications/Benches.app/Contents/MacOS/Benches ~/.local/bin/benches
```

## Commands

| Command | Does |
|---------|------|
| `benches config init` | Writes `config.toml`, with every setting commented out, and `config.schema.json` beside it. Fails if `config.toml` exists. |
| `benches config migrate` | Rewrites `config.schema.json` and the `#:schema` line of `config.toml`, keeping the rest of the file. |
| `benches config schema` | Prints the JSON schema of `config.toml`. |
| `benches plugin schema` | Prints the JSON schema of a plugin's `plugin.toml`. See [Plugin reference](plugins/reference.md). |
| `benches plugin invoke NAME CONTRIBUTION` | Sends plugin `NAME` one request for `CONTRIBUTION`, and prints its answer. See below. |

[Configuration](configuration.md) describes the config file.

## Invoke a plugin

`benches plugin invoke` finds a plugin, starts it and waits for its answer as the command centre does, with your config's shell and timeouts. It prints the answer as indented JSON. The request comes from a window whose only project is the current folder.

| Option | Sets |
|--------|------|
| `--arg TEXT` | The request's `arg`, as a prefix's `{arg}`. |
| `--query TEXT` | The request's `query`, and makes it a `query` request instead of an `invoke`. |
| `--project DIR` | The project folder, instead of the current folder. |
| `--subject DIR` | The request's `subject`, as a row action on folder `DIR` gets. |

An `error` answer is an answer like any other, so the command prints it and exits with status 0. It exits with status 1, and says why on stderr, when:

- Benches can't find or load the plugin.
- The contribution is a prefix with `tray`, which never starts the plugin. The message shows the command the drawer would run.
- The plugin times out, or fails without answering.
- The plugin answers in a form that Benches can't read.

When the plugin fails without answering, the message is the last line that it wrote to stderr. [Plugin reference](plugins/reference.md#protocol) describes requests and answers.
