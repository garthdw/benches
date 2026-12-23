---
title: Plugin reference
description: The plugin manifest, the JSON Lines protocol, and the effects that a plugin can ask Benches to run.
page_type: reference
weight: 20
---

# Plugin reference

A plugin is a folder that holds a `plugin.toml` manifest. [Write a plugin](write-a-plugin.md) walks through an example.

## Where Benches finds plugins

Benches loads the plugins in these folders, one plugin to a subfolder:

1. The bundled plugins: `Benches.app/Contents/Resources/plugins` on macOS, and `PREFIX/share/benches/plugins` on Linux.
2. `~/.config/benches/plugins`.

Plugins run with your permissions, without a sandbox. See [Trust](_index.md#trust).

A plugin of yours with the same `name` as a bundled one replaces it. The [`[plugins]` table](../configuration.md#plugins) can turn plugins off. **Reload config** loads the plugins again, and restarts persistent ones.

A manifest that doesn't parse, or that breaks a rule below, leaves its plugin out, and a banner names it. The other plugins still load.

## Manifest

`benches plugin schema` prints the JSON schema of `plugin.toml`. To have your editor check the file, start it with a line that points at a copy of the schema, such as `#:schema ./plugin.schema.json`.

| Setting | Default | Description |
|---------|---------|-------------|
| `name` | | The plugin's name, unique among plugins. |
| `description` | None | What the plugin does. |
| `exec` | | The executable. Benches looks for it in the plugin's folder, then beside its own executable, then on your login shell's `PATH`. |
| `requires` | `[]` | Commands that your login shell must find, such as `["wt"]`. Without them, Benches hides the plugin. Benches checks once, at launch and on **Reload config**. |
| `mode` | `oneshot` | `oneshot` starts the executable for each request. `persistent` starts it once and keeps it running. See [Processes](#processes). |
| `timeout` | `5s` | How long a request may take, such as `5s` or `2m`, unless a contribution sets its own. |
| `command` | `[]` | Commands, each in a `[[command]]` table. |
| `prefix` | `[]` | Prefix rows, each in a `[[prefix]]` table. |
| `row_action` | `[]` | Second actions on rows that Benches owns, each in a `[[row_action]]` table. |
| `provider` | `[]` | Search sources, each in a `[[provider]]` table. |
| `panel` | `[]` | Panels beside the terminals, each in a `[[panel]]` table. Needs `mode = "persistent"`. |
| `setting` | `[]` | Settings that the user can change, each in a `[[setting]]` table. |

An unknown setting is an error. A plugin can't have the name `disabled` or `registries`, which the `[plugins]` table keeps for itself. Each contribution has an `id`, unique among contributions of its kind, which requests name as their `contribution`.

### Commands

A `[[command]]` is a row in the command centre, ranked with Benches' own commands. It sets one of `invoke` and `fill`.

| Setting | Description |
|---------|-------------|
| `id` | The command's id. The [`[keys]` table](../configuration.md#keyboard-shortcuts) names the command by it, as `plugin:id`. |
| `label` | The row's text. |
| `icon` | The [icon](#icons) before the label, and before the labels of the rows that its `invoke` answers with. Defaults to `plugin`. |
| `when` | When to offer the command. See [Conditions](#conditions). |
| `files` | Names of files or folders, such as `["justfile", "Justfile"]`. Benches offers the command only when the current project's root holds one of them. See [Conditions](#conditions). |
| `invoke` | The `contribution` to send the plugin when you pick the row. |
| `fill` | Text to put in the command centre's input instead, without running the plugin. |
| `busy` | Text to show while the plugin runs, with the command centre waiting for its answer. `Esc`, or a click outside the command centre, cancels it. |
| `loading` | Text to show while a list loads, when `busy` is unset. Defaults to `Loading…`. |
| `timeout` | How long the request may take. |

### Prefixes

A `[[prefix]]` offers a row once the query starts with `prefix`, and the rest of the query matches `arg`. Picking the row invokes the plugin with that rest as `arg`, unless the prefix sets `tray`.

| Setting | Description |
|---------|-------------|
| `id` | The prefix's id. |
| `prefix` | The text that the query starts with, such as `wt `. |
| `arg` | A regular expression that the rest of the query must match. Defaults to `^$`, so that the prefix matches only itself. |
| `label` | The row's text. `{arg}` becomes the rest of the query, trimmed, and `{project.name}` the current project's name. |
| `label_with_arg` | The row's text when `{arg}` isn't empty. Defaults to `label`. |
| `icon` | As for a command. |
| `dynamic` | With `true`, Benches sends a `query` request with `{arg}` once typing pauses, and the rows of the answer replace this row. With the default `"filter":"host"`, Benches keeps the rows while the command centre stays open and filters them by `{arg}`. With `"filter":"plugin"`, it asks again as `{arg}` changes and keeps the plugin's order. Defaults to `false`. |
| `tray` | A command to run in the drawer instead, without running the plugin, such as `just {arg}`. See below. |
| `when` | When to offer the row. |
| `files` | As for a command. |
| `busy` | As for a command. |
| `loading` | As for a command. |
| `timeout` | How long a request may take. |

A list that a prefix opens starts filtered by `{arg}`.

In `tray`, `{arg}` becomes the rest of the query, trimmed, exactly as you typed it. Benches doesn't quote it, so your shell reads its spaces, quotes and `$` as it would at a prompt. `{project.name}` stays as written. A prefix with `tray` never runs the plugin, so it can't set `dynamic`, `busy`, `loading` or `timeout`.

### Row actions

A `[[row_action]]` adds a second action to rows that Benches owns, which `⌘↵` runs. The request carries the row as its `subject`. A plugin's row action replaces Benches' own for that subject.

| Setting | Description |
|---------|-------------|
| `id` | The action's id. |
| `subject` | The rows that it applies to. Only `folder`: the folders that the command centre finds. |
| `chord` | Only `mod+enter`, the default. |
| `hint` | The text shown after the chord, below the selected row. |
| `busy` | As for a command. |
| `loading` | As for a command. |
| `timeout` | How long the request may take. |

### Providers

Benches sends a `[[provider]]` a `query` request with what you type, once typing pauses. It answers with subjects, which the command centre shows beside the jump command's folders. Benches asks every provider at once, and shows each one's answer as it comes. Benches asks a provider often, so give its plugin `mode = "persistent"`.

| Setting | Description |
|---------|-------------|
| `id` | The provider's id. |
| `subject` | What it finds. Only `folder`. |
| `min_chars` | How many characters to wait for before asking. Defaults to 2. |
| `timeout` | How long a request may take. |

### Panels

A `[[panel]]` is a panel beside the terminals, which the plugin draws by pushing [views](#panel-views) while it's open. Its command, `Toggle {title}`, opens and closes it for the current project, or brings it to the front when another panel covers it. Only a plugin with `mode = "persistent"` can have panels, as it keeps running to push them.

| Setting | Description |
|---------|-------------|
| `id` | The panel's id. |
| `title` | The panel's heading, and its command's label. |
| `when` | As for a command. |
| `files` | As for a command. |

### Settings

A `[[setting]]` is a setting of the plugin's own. The user changes it on the plugin's page in the [settings window](../configuration.md#the-settings-window), or in the plugin's table in the config file. Every request carries the values, in its `context`.

| Setting | Description |
|---------|-------------|
| `key` | The setting's name in the plugin's table. It can't be `enabled`, which Benches uses. |
| `title` | The setting's name on the plugin's page. |
| `description` | What the setting does, shown under the title. |
| `type` | What the setting takes. See below. |
| `default` | The value until the user sets one. Every setting needs a default of its type. |
| `choices` | For a `choice`, the values to choose from. |
| `min` | For an `integer`, the least that it can be. |
| `max` | For an `integer`, the most that it can be. |

| Type | Takes | On the plugin's page |
|------|-------|----------------------|
| `bool` | `true` or `false`. | A switch. |
| `string` | Text. | A text field. |
| `integer` | A whole number. | A number field with buttons, kept from `min` to `max`. |
| `choice` | One of `choices`. | A menu. |
| `list` | A list of text. | A text field, with commas between the items. |

```toml
[[setting]]
key = "sort"
title = "Sort recipes by"
type = "choice"
choices = ["name", "recent"]
default = "name"
```

The user can then set it in the config file:

```toml
[plugins.just]
sort = "recent"
```

A change in the settings window loads the plugins again, which restarts persistent ones, so a running plugin always has the current values.

### Conditions

`when` takes one of these:

| Value | Offers the contribution when |
|-------|------------------------------|
| `project` | A project is open. |
| `torn_off` | The window isn't the main window. |
| `!torn_off` | The window is the main window. |
| `projects>1` | The window has more than one project. |

`files` limits a contribution to projects that a tool applies to. Benches offers it only when a project is open, and its root folder holds a file or folder with one of the names. Benches doesn't look in subfolders, so each entry is a name, not a path. With both `when` and `files`, Benches offers the contribution only when both hold.

```toml
[[command]]
id = "recipes"
label = "Run just recipe…"
invoke = "recipes"
files = ["justfile", "Justfile", ".justfile"]
```

Benches looks for the files once each time the command centre opens. A file that you create while it's open counts the next time that you open it.

### Icons

Every row in the command centre starts with an icon that says what it is, so a plugin's rows stand apart from Benches' commands, folders and tabs. `icon` takes one of these:

| Value | For |
|-------|-----|
| `branch` | A git branch or worktree. |
| `command` | A command. Benches' own commands each have their own icon instead. |
| `drawer` | Something that runs in the drawer. |
| `folder` | A folder. |
| `plugin` | Anything else. The default. |
| `project` | An open project. |
| `tab` | A tab. |
| `terminal` | A command that runs in a new tab. |

## Protocol

Benches and the plugin exchange JSON objects, one to a line: requests on the plugin's stdin, and answers on its stdout. Benches skips lines on stdout that aren't an answer, such as your shell's greeting. Write errors and logs to stderr. To send your plugin one request and see its answer, run [`benches plugin invoke`](../command-line.md#invoke-a-plugin).

### Requests

```json
{"v":1,"id":7,"method":"invoke","contribution":"create","arg":"feature-x","context":{…}}
{"v":1,"id":8,"method":"query","contribution":"list","query":"fe","context":{…}}
{"v":1,"method":"cancel","id":7}
```

| Field | Description |
|-------|-------------|
| `v` | The protocol version, `1`. |
| `id` | The request's number, which the answer repeats. |
| `method` | `invoke` to run a contribution, `query` to ask what matches `query`, `cancel`, or a panel's `open` and `close`. |
| `contribution` | The `invoke` value of a command, or the `id` of a prefix, row action or provider. |
| `arg` | A prefix's `{arg}`. |
| `subject` | A row action's row, such as `{"folder":{"path":"/dev/site"}}`. |
| `data` | The `data` of the row whose `enter` invoked the plugin. |
| `query` | What you typed, for a `query`. |
| `panel` | For a request from a panel's row or button, and for a `close`, the `id` of the panel's `open`. |
| `context` | The window that sent the request. See below. |

`context` holds:

| Field | Description |
|-------|-------------|
| `project` | The current project's `root` and `name`, or `null`. |
| `cwd` | The current tab's folder, if Benches knows it. |
| `working_directory` | The [`working-directory`](../configuration.md#shell-and-tabs) folder. |
| `platform` | `macos` or `linux`. |
| `projects` | Every open project's `root` and `name`. |
| `settings` | The value of each of the plugin's [settings](#settings), by its `key`, such as `{"sort":"recent"}`. |

A `cancel` tells a persistent plugin that Benches no longer waits for request `id`. It has no answer, and Benches drops a late answer to the request.

### Answers

Each answer repeats a request's `id`, and holds one of `effects`, `rows`, `subjects` or `error`:

```json
{"id":7,"effects":[{"open_project":{"path":"/dev/site.feature-x"}}]}
{"id":7,"error":"Branch feature-x already exists"}
{"id":9,"rows":[{"label":"main","detail":"~/dev/site","enter":[{"open_project":{"path":"/dev/site"}}]}]}
{"id":11,"subjects":[{"folder":{"path":"/dev/site"}}]}
```

| Field | Description |
|-------|-------------|
| `effects` | Effects to run, in order. The command centre closes, unless an effect fills it or reports an error. |
| `rows` | A list to show in place of the command centre's rows. `Esc` goes back. |
| `filter` | Who filters the `rows` as you type: `host`, the default, or `plugin`. See below. |
| `subjects` | A provider's finds, best first. |
| `error` | A message to show in the command centre. |

With `"filter":"host"`, Benches ranks the rows against what you type, by their `label`, `detail` and `keywords`. For a list too long to send whole, answer with `"filter":"plugin"`. Benches then sends a `query` with what you type, once typing pauses, and shows the rows of the answer in the plugin's order.

### Rows

| Field | Description |
|-------|-------------|
| `label` | The row's text. |
| `detail` | Text shown dimmed after the label. |
| `icon` | The [icon](#icons) before the label. Defaults to the `icon` of the command or prefix that answered. |
| `keywords` | Words that match what you type without showing, such as a full path. A match on a keyword ranks below a match on the label. |
| `data` | Any JSON, sent back as the request's `data` when `enter` invokes the plugin. |
| `enter` | What picking the row does: a list of effects, or `{"invoke":"CONTRIBUTION"}` to send the plugin another request. |
| `alt` | A second action, which `⌘↵` runs: `{"hint":"…","enter":…}`. |

### Effects

Plugins never change Benches' UI directly. They ask for these effects:

| Effect | Does |
|--------|------|
| `{"open_project":{"path":"…"}}` | Opens a folder as a project, or switches to it. |
| `{"open_tab":{"title":"…","command":"…","cwd":"…"}}` | Opens a tab in the current project. `command` and `cwd` are optional. Without `cwd`, the tab starts in the project's folder. |
| `{"open_tray":{"command":"…","cwd":"…"}}` | Runs a command in the drawer. `cwd` is optional. Without it, the command runs in the current tab's folder, else the project's folder. |
| `{"switch_project":{"root":"…"}}` | Switches to an open project. |
| `{"move_project":{"path":"…"}}` | Moves the current project to another folder, with its shell when the shell is at its prompt. |
| `{"run_command":{"id":"…"}}` | Runs one of Benches' commands, by its [id](../keyboard-shortcuts.md#command-ids). |
| `{"fill":{"text":"…"}}` | Puts text in the command centre's input, and keeps it open. |
| `{"open_url":{"url":"…"}}` | Opens a URL in your browser. |
| `{"error":{"message":"…"}}` | Shows a message in the command centre. |
| `"close"` | Closes the command centre. |

### Panel views

Benches opens a panel with an `open` request, whose `contribution` is the panel's `id` and whose `context.project` is the panel's project. Its `id` names the panel from then on. Answer it as any request, such as with `{"id":12,"effects":[]}`. Closing the panel sends `close`, with that `id` in `panel`, and waits for no answer.

While the panel is open, the plugin pushes what it shows, unasked, on lines of their own without an `id`. A line holds either the whole `view` or a `patch` to the view that the panel shows:

```json
{"panel":12,"view":{"status":"main","sections":[{"id":"changes","title":"Changes","rows":[{"key":"src/app.rs","label":"app.rs","badge":{"text":"M","tone":"changed"}}]}]}}
{"panel":12,"patch":[{"op":"upsert","section":"changes","rows":[{"key":"README.md","label":"README.md"}]}]}
```

Benches applies what arrives once a frame, in order. A whole view replaces what came before it. Benches doesn't read a view that a later one replaces, or one that is the same as the view it shows. Push a whole view when most of the view changes, and patches when a few rows do.

A view holds:

| Field | Description |
|-------|-------------|
| `status` | A line under the panel's title, such as the branch. |
| `sections` | Sections of rows, each with an `id`, unique in the view, a `title`, an optional `action` button, and `rows`. |

A section's `action` is `{"label":…,"data":…,"enter":…}`, where `data` and `enter` are as for a row.

Each row has a `key`, unique in its section, which keeps the row's place as views change and names it in patches:

| Field | Description |
|-------|-------------|
| `key` | The row's name in its section. |
| `label` | The row's text. |
| `detail` | Text shown dimmed after the label. |
| `badge` | A short marker before the label, such as a file's status: `{"text":"M","tone":"changed"}`. `tone` is `plain`, the default, `added`, `changed`, `removed` or `conflict`. |
| `depth` | How far to indent the row, for trees. Defaults to 0. |
| `data` | Any JSON, sent back as the request's `data` when `enter` or `select` invokes the plugin. |
| `enter` | What pressing the row does, as for a command centre row. |
| `select` | What selecting the row does, such as showing its diff. |

`↑` and `↓` select a row, and `↵` presses it. A click selects the row and presses it too, unless the row has a `select`. Then a click only selects it, and a click on its `badge` presses it. When a view changes, the row with the same section and `key` stays selected. If that row has gone, `↓` selects the row that took its place.

A `patch` is a list of operations, each with an `op`:

| Operation | Does |
|-----------|------|
| `{"op":"status","status":…}` | Replaces the status line. Without `status`, removes it. |
| `{"op":"section","id":…,"title":…,"action":…}` | Replaces a section's title and button, or adds the section, without rows, after the others. |
| `{"op":"remove_section","id":…}` | Removes a section. |
| `{"op":"upsert","section":…,"rows":[…]}` | Replaces the section's rows that have these rows' keys, where they are, and adds the others after its rows. |
| `{"op":"remove","section":…,"keys":[…]}` | Removes the section's rows with these keys. |
| `{"op":"order","section":…,"keys":[…]}` | Puts the section's rows in this order, which names each of them once. |

Benches refuses a view whose sections share an `id`, or whose rows in a section share a `key`, and keeps the view that it shows. A patch that comes before any view, or that names a section or row that isn't there, stops at that operation, and those before it stay applied. Benches shows what went wrong in the panel. Push a whole view to put it right.

If the plugin's process ends, its panels show why, with a **Reopen** button that sends `open` again. Benches also closes and opens panels again, with a new `id`, when you choose **Reload config** or move the project to another folder.

## Processes

Benches starts the executable through your login shell, in the plugin's folder, and never on the UI thread.

- A `oneshot` plugin gets one request on stdin, writes its answer, and exits. When it exits without an answer, Benches shows the last line that it wrote to stderr.
- A `persistent` plugin starts on the first request and keeps running. It may answer requests in any order, and should exit when its stdin closes. If it exits, the requests that it hasn't answered fail, and the next request starts it again.

When a request times out, or you cancel it, Benches ends a oneshot plugin's process group, and sends a persistent plugin a `cancel`.
