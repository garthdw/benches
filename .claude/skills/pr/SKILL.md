---
name: pr
description: Open, update or stack pull requests in Benches, with screenshots or videos of visible changes filmed from the real app by `scripts/film`. Covers the body's shape, attaching media, checking a base branch still exists, and follow-up commits. Use before any `gh pr create`, when adding media to a PR, or when pushing more commits to one.
---

# Pull requests

Open a PR only when the user asks. CI (`ci.yml`) checks macOS and Ubuntu, but run the checks in `AGENTS.md` first. With `core.hooksPath` set to `.githooks`, `git push` runs them itself, so give it a long timeout.

## Body

Write it to a file in the scratchpad and pass it with `--body-file`:

1. What was wrong or missing and what changes for the user, in plain prose. Use bullets with a bold lead for several parts.
2. `## Screenshots`, when something visible changed.
3. `## Testing`: what ran and where, and what was **not** checked, such as Linux, a real mouse or native menus.
4. `Closes #N` when there is an issue. Add `--milestone` only when the work belongs to an open one.

The repository is public: no home paths, user names, private repositories or client work in the text or the media.

## Screenshots and videos

A change to rendering, the UI or what the terminal does with input gets media. Internal changes get none.

- **Still**, for one state: a scene with `--snap` (see the `rune-testing` skill), or `scripts/film EVENTS.json OUT.png --at 5` when it needs a real shell. For a rendering change show before and after, with the same command run on `main` in a worktree.
- **MP4**, for anything that moves or takes several steps: `scripts/film EVENTS.json OUT.mp4 --start 3 --duration 9`. GitHub plays it in the body. It needs `ffmpeg`.

`scripts/film` runs the app headless with a real shell and a home folder of its own, so it takes no focus and films nothing of the user's. Set `FILM_HOME` to a prepared folder to film a config (`.config/benches/config.toml`) or files (`project/`). Put the commands that print the text to show in a file there and run it with `source show.sh`, which keeps the setup out of the film.

```json
[
  {"t": 0, "focus": true},
  {"t": 2, "type": "type", "text": "source show.sh", "every": 0.02},
  {"t": 2.6, "type": "key", "name": "Enter"},
  {"t": 4.4, "hold": "cmd+logo"},
  {"t": 4.8, "type": "move", "x": 350, "y": 53},
  {"t": 6, "hold": ""}
]
```

- Give the shell about 2 s to start, and begin filming with `--start` after the setup.
- The default font's cells are 11 by 22.5 points and the terminal's text starts at (206, 42), so column `c` of row `r` is centred on `206 + 11 * (c + 0.5)`, `42 + 22.5 * (r + 0.5)`.
- Leave about a second on each state and keep the film under 15 s. The default size is 720x330; pass `--size` when the change needs more room.
- Look at the result before attaching it: take frames with `ffmpeg -ss 2 -i OUT.mp4 -frames:v 1 frame.png` and read them.

Keep media and event files in the scratchpad, never the repo; `docs/images` holds only the README's. Reference each file in the body as `![What it shows](./links.mp4)` and pass it with `--attach ./links.mp4` to `gh pr create`, or to `gh pr edit N` for an open PR, running from the folder that holds it. `gh` uploads it and rewrites the reference. Afterwards check with `gh pr view N --json body` that no `./` reference is left.

## Stacks and follow-ups

- Branches are deleted once merged, so before creating a PR on another branch run `git fetch --prune` and `git ls-remote --exit-code --heads origin BASE`. If the base is gone it was merged: merge `origin/main` into the branch and target `main`.
- Never rewrite pushed history. To update a pushed branch, merge its base into it.
- Before pushing more commits to an open PR, check `gh pr view N --json state`. If it has merged, branch from the latest `origin/main` and open a new PR.
