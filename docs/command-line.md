---
title: Command line
description: The commands that the Benches executable takes, and where to find it.
page_type: reference
weight: 80
---

# Command line

Run without arguments, `benches` opens the app. The other commands print or write a file, and exit.

| System | Executable |
|--------|------------|
| macOS | `/Applications/Benches.app/Contents/MacOS/Benches` |
| Linux | `benches`, in the `bin` folder that `scripts/install-linux` installed it to |

`scripts/install` links `~/.local/bin/benches` to the app that it installs in `~/Applications`, unless that file already exists. With the release app, to type `benches` instead of the path, link it into a folder on your `PATH`:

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

[Configuration](configuration.md) describes the config file.
