---
title: Writing docs
description: Where a page goes, which type it is, and the style every page follows.
page_type: reference
weight: 50
---

# Writing docs

These rules apply to every page under `docs/`. They build on the [Google developer documentation style guide](https://developers.google.com/style), with British spelling. Run `scripts/docs` to check a change against the rules that a linter can check.

When a change to the code makes a page wrong or incomplete, update the page in the same change. Tests check that [Keyboard shortcuts](../keyboard-shortcuts.md) lists every command's shortcut, and that [Configuration](../configuration.md) and [Plugin reference](../plugins/reference.md) have a table row for every setting.

## Readers

Pages outside `contributing/` are for people who use Benches. Assume that they know a terminal and a shell, and not how a terminal emulator works. The pages in `plugins/` are for people who can write a script. `architecture.md` and the pages in `contributing/` are for people who change Benches.

## Page types

Each page has one type, which decides what it contains:

| Type | Answers | Contains |
|------|---------|----------|
| `overview` | Where do I go next? | A short description, and links to the pages of the section. |
| `concept` | How does this work, and why? | Behaviour, reasons, limits and short examples. |
| `guide` | How do I do this? | Prerequisites, steps that start with a verb, and how to check the result. |
| `reference` | What exactly does this accept or do? | Tables of settings, keys and fields. |

Don't mix types on a page. Link from one page to another instead. When a page grows past about 200 lines, split it by topic.

## Front matter

Start every page with its title, one sentence on what it tells the reader, its type and its place in the sidebar:

```yaml
---
title: Projects and tabs
description: How Benches groups terminals into projects, tabs, drawer processes, split panes and windows.
page_type: concept
weight: 20
---
```

The `#` heading repeats the title for readers on GitHub. The site hides it.

## Links and images

- Name files in lowercase with hyphens, such as `command-centre.md`.
- Link to other pages with relative links to the `.md` file, which work on GitHub and on the site.
- Link to files outside `docs/` by their GitHub URL, because the site holds only `docs/`.
- Use the page's title, or words that describe it, as the link text.
- Draw diagrams in `mermaid` code blocks. Use an image only for a screenshot, with alt text that says what it shows.

## Sentences

- Use the active voice and the present tense.
- Address the reader as "you". Don't write "we" or "I".
- Give each sentence one idea, in fewer than 30 words.
- Start each page and paragraph with what the reader most needs.
- Put a condition before its instruction: "To run it in the drawer, press `⌘↵`."
- Use the words of the [glossary](glossary.md), and one word for one thing.
- Explain a term where it first appears, or use a plainer word.
- Describe Benches as it is now. History belongs in commit messages.
- Leave out words that add nothing, such as "simply", "just" and "note that".

## Formatting

- Write headings in sentence case, and don't go deeper than `###`.
- Put code, file names, settings, keys and values in code font.
- Write a shortcut as macOS shows it, such as `⇧⌘,`. [Keyboard shortcuts](../keyboard-shortcuts.md) gives each one on Linux.
- Name a menu item, command or button in bold, as Benches shows it: **Reload config**.
- Give each code block a language. Use `text` for output.
- Use a list for three or more parallel items, and a table for items that share properties.

## Spelling

Use British spelling: colour, behaviour, recognise, centre. Vale checks the common words.

## Images

Take screenshots with [`scripts/film`](testing.md#film-the-app), so that they show no real config, history or user name. Put them in `docs/images/`.

## Check a change

1. Run `scripts/docs`. It lints the pages with Vale, checks the links and the Mermaid diagrams, and builds the site. The docs have no warnings, so fix any that it prints.
2. Run `scripts/docs serve`, and read the page at `http://localhost:1313/benches/`.

`scripts/docs` needs `vale`, `hugo`, `go` and `npx`. `scripts/setup-docs`, or `just setup-docs`, installs the missing ones with Homebrew.

`docs-site/` holds the [Hugo](https://gohugo.io) project that builds the site, on the [Hextra](https://imfing.github.io/hextra/) theme. Its layouts, the checks and the Vale rules come from [docs-kit](https://github.com/garthdw/docs-kit), which `docs-site/go.mod` pins. The `docs` workflow checks the docs on each pull request that changes them, and publishes the site to GitHub Pages when a release is published. The site describes the latest release, so a change on `main` waits for the next one. To fix a page sooner, run the workflow by hand on a branch or tag that has the fix.
