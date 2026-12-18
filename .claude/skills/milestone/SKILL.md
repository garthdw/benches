---
name: milestone
description: Plan, start or finish a milestone. Covers what a milestone is (a deliverable, not an ongoing concern), its "decisions and order" tracker, gathering design questions upfront and working through the order as stacked PRs.
---

# Milestones

A milestone is a deliverable: something that ships, such as a release or a new platform. Its description says when it's done, and it closes when it ships. List them with their issue counts:

```sh
gh api 'repos/{owner}/{repo}/milestones?state=all' --jq '.[] | "\(.number)\t\(.state)\t\(.title)\topen=\(.open_issues) closed=\(.closed_issues)"'
```

Ongoing concerns, such as performance, accessibility or an area of the code, are labels (`perf`, `area:*`), never milestones. An issue with such a label joins a milestone only when that deliverable needs it; the rest stay unscheduled.

Each milestone is driven by a tracker: an issue labelled `tracker`, in the milestone, titled `<Milestone>: decisions and order`. Its body says what ships and when it's done, then has three sections: **To decide** (open questions, with the options), **Decisions** (settled answers, each dated) and **Order** (the issues, in the order they'll be worked). Find it with `gh issue list --milestone "<title>" --label tracker`.

## Planning one

1. Name it after what ships, and write the description as the condition for done: "Done when it installs with Homebrew and runs on Linux."
2. Pick the issues it needs, from open ones (by label) and new ones. Leave out what can ship later.
3. Open its tracker with the open questions under To decide and the issues under Order.

## Starting

1. Pull the latest `main` and branch from it.
2. Read the tracker and the issues it lists, with their comments. Decisions recorded there are settled, so follow them without asking again.
3. Ask whatever design questions remain together, upfront, with the question tool. Record the answers under the tracker's Decisions (with the date) and the chosen order under Order, and any issue-specific detail on that issue.
4. Work through the order as stacked PRs, one per issue (the `pr` skill). Stop only for genuine design doubts; anything deferred goes on the issue that will settle it.

## Finishing

When every issue in the tracker's Order is done, check the milestone's description holds, then close the tracker and the milestone. Move any issue still open to the next milestone, or leave it unscheduled with its labels.
