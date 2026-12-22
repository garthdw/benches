---
title: Glossary
description: The terms that Benches' docs and code use, each with one meaning.
page_type: reference
weight: 60
---

# Glossary

Use these terms with these meanings. When a page introduces a new term, add it here. The "In code" column names the code's word, where it differs.

| Term | Meaning | Not | In code |
|------|---------|-----|---------|
| command | One of Benches' own actions, such as **New shell tab**. | action | `Command` |
| command centre | The search field that `⌘P` opens. | palette, command palette | `palette` |
| contribution | What a plugin's manifest adds: a command, prefix, row action, provider or panel. | | |
| dock | The panels at the right of the window, one shown at a time. | | `Dock` |
| drawer | The area that slides up from the bottom of the window. | tray, panel | `drawer` |
| drawer process | A process that runs in the drawer. | tray process | tray tab |
| effect | What a plugin asks Benches to do, such as `open_tab`. | action | `Effect` |
| folder | A directory. | directory | |
| git overlay | The program that `⌘G` shows over the terminal. | | overlay |
| jump command | The command that finds a folder for the command centre's query. | | |
| main window | The first window, which holds the projects when Benches starts. | | |
| pane | A tab shown in a split. | | |
| panel | A list that a plugin draws in the dock, for one project. | | `OpenPanel` |
| plugin | A folder with a `plugin.toml` and an executable, which adds rows to the command centre, and panels. | extension | |
| project | A folder with its own tabs and drawer processes. | workspace | `Project` |
| provider | A plugin contribution that finds folders for what you type. | | |
| row | One line in the list of the command centre or of a panel. | item, result | |
| scene | A fixed terminal state, drawn headless with `--scene`. | fixture | |
| session | The terminal, process and threads behind one tab or drawer process. | | `Session` |
| sidebar | The list of projects at the left of the window. | | |
| split | Two or more tabs shown side by side. | | `Layout` |
| tab | A terminal in a project's tab strip. | | `Tab` |
| torn-off window | A window that isn't the main window. | | |
| workspace | All the projects of one window, in code only. Don't use it in user docs. | | `Workspace` |
