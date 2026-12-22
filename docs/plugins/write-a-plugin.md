---
title: Write a plugin
description: Add your own rows to the command centre with a plugin, in any language.
page_type: guide
weight: 10
---

# Write a plugin

A plugin adds rows to the [command centre](../command-centre.md). It's a folder with a `plugin.toml` manifest and an executable, in any language. Benches sends the executable a request as one line of JSON. The executable answers with one line: rows to show, or effects for Benches to run, such as opening a tab.

The manifest declares the rows that the command centre shows before you press `↵`, so typing starts no process, except for a [provider](reference.md#providers). Plugins run with your permissions, without a sandbox. See [Trust](_index.md#trust).

This guide builds a plugin that lists the scripts in the project's `package.json`, and runs the one that you pick in the [drawer](../projects-and-tabs.md#the-drawer). It needs [`jq`](https://jqlang.org) and [pnpm](https://pnpm.io).

## Create the plugin

1. Create a folder for the plugin in `~/.config/benches/plugins`:

   ```sh
   mkdir -p ~/.config/benches/plugins/pnpm-scripts
   ```

2. In that folder, create `plugin.toml`. It adds a **Run pnpm script…** command that asks the plugin for a list:

   ```toml
   name = "pnpm-scripts"
   description = "Run a script from the project's package.json in the drawer"
   exec = "pnpm-scripts"
   requires = ["jq", "pnpm"]

   [[command]]
   id = "scripts"
   label = "Run pnpm script…"
   when = "project"
   invoke = "list"
   ```

3. Beside it, create the executable, `pnpm-scripts`. It reads the request, and answers with a row for each script:

   ```sh
   #!/bin/sh
   # Answers one request from Benches with the project's pnpm scripts.
   read -r request
   id=$(printf '%s' "$request" | jq '.id')
   root=$(printf '%s' "$request" | jq -r '.context.project.root')

   if [ ! -f "$root/package.json" ]; then
     jq -nc --argjson id "$id" '{id: $id, error: "This project has no package.json"}'
     exit
   fi

   jq -c --argjson id "$id" '{
     id: $id,
     rows: [.scripts // {} | to_entries[] | {
       label: .key,
       detail: .value,
       enter: [{open_tray: {command: ("pnpm run " + .key)}}]
     }]
   }' "$root/package.json"
   ```

4. Make it executable:

   ```sh
   chmod +x ~/.config/benches/plugins/pnpm-scripts/pnpm-scripts
   ```

5. In Benches, choose **Reload config**, or press `⇧⌘,`.

## Check the result

1. Select a project that has a `package.json`.
2. Press `⌘P`, and type `pnpm`.
3. Pick **Run pnpm script…**. The command centre lists the scripts, and filters them as you type.
4. Pick a script. It starts in the drawer.

If the plugin can't load, a banner names it and says why. If a request fails, the command centre shows the plugin's error, or the last line that the plugin wrote to stderr.

To try the plugin without the command centre, run [`benches plugin invoke`](../command-line.md#invoke-a-plugin) in a folder that has a `package.json`. It runs the plugin as the command centre does, with that folder as the project, and prints the answer:

```sh
benches plugin invoke pnpm-scripts list
```

```text
{
  "id": 1,
  "rows": [
    {
      "label": "build",
      "detail": "tsc",
      "enter": [
        {
          "open_tray": {
            "command": "pnpm run build"
          }
        }
      ]
    }
  ]
}
```

## Go further

- Add a `[[prefix]]` to offer a row when the query starts with some text, as the `worktrunk` plugin does for `wt BRANCH`.
- To run what you type after a prefix in the drawer, give the `[[prefix]]` a `tray`, such as `tray = "pnpm {arg}"` for the prefix `pnpm `. Benches runs it without the plugin.
- Add a `[[provider]]` to offer folders for what you type, as the `places` plugin does.
- Add a `[[setting]]` to let people change how the plugin works. It shows on the plugin's page in the settings window, and requests carry its value in `context.settings`.
- Set `mode = "persistent"` to keep the plugin running between requests. A plugin that Benches asks as you type, such as a provider, needs it, as each request otherwise starts your login shell.
- In Rust, use the `benches-plugin` crate's types and `serve` loop, as [the bundled plugins](https://github.com/garthdw/benches/tree/main/plugins) do.

[Plugin reference](reference.md) lists every manifest setting, request field and effect.
