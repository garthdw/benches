---
name: release
description: Cut a Benches release - pick the version, draft notes from the PRs merged since the last tag, bump the workspace version through a PR, then tag and publish the GitHub release that triggers `release.yml`, and confirm the zip is attached. Use for /release or any request to cut, tag or publish a release in this repo.
---

# Release

A published GitHub release for a `vX.Y.Z` tag runs `.github/workflows/release.yml`. That workflow's `build` job bundles an Apple Silicon `Benches.app` versioned from the tag. Its `publish` job, which waits for the user to approve the `release` environment, signs the app with the Apple Development certificate there and uploads `benches-vX.Y.Z-aarch64-apple-darwin.zip`. It commits `Casks/benches.rb` for that zip to `garthdw/homebrew-tap`, and appends an Install section to the notes, below an `<!-- install -->` marker, so leave that section out of the notes you write.

Publishing is public, so get the user's answers in phase 2 before anything is pushed. Keep the user posted after each phase.

## 1. Check

- `git fetch --tags origin`. `origin/main` must have a successful `ci` run at its head: `gh run list --branch main --limit 3`.
- Last release: `gh release list --limit 5` and `git describe --tags --abbrev=0 origin/main`.
- Changes: `git log --merges --first-parent --format='%s%n  %b' LAST..origin/main`. The second line of each merge is the PR title.
- Current version: `version` under `[workspace.package]` in the root `Cargo.toml`.

## 2. Ask

Draft user-facing notes from the merged PRs, grouped under headings such as **New**, **Faster**, **Linux** and **Fixes**. Leave out internal work: CI, skills, refactors, test-only fixes and dependency bumps with no visible change. Match the tone of earlier releases (`gh release view LAST --json body --jq .body`).

Show the draft, then ask with `AskUserQuestion`:
- The version. Recommend a minor bump while the version is 0.x and new features have landed, and a patch bump for fixes only.
- Whether to publish the notes as drafted or to create a GitHub draft release for the user to edit and publish. `release.yml` runs only when the release is published.

Save the agreed notes in the scratchpad, for example `<scratchpad>/vX.Y.Z-notes.md`.

## 3. Bump the version

Make the crates and `--version` match the tag:

- Branch from `origin/main` as `release/vX.Y.Z`.
- Set `version` under `[workspace.package]` in the root `Cargo.toml`, then `cargo update --workspace`. The `Cargo.lock` diff must change only the workspace crates' `version` lines.
- `cargo check --all-targets`.
- Commit as "Bump version to X.Y.Z", push, and `gh pr create`.
- Don't merge the PR yourself. Wait for the user to merge it: `gh event listen --resource PR_URL --event com.github.pull_request.state.changed.v1 --timeout 2h` in the background. Then confirm with `gh pr view N --json state,mergeCommit`.

## 4. Publish

- `git fetch origin`. Confirm that `origin/main` is the PR's merge commit and that `git show origin/main:Cargo.toml` has the new version.
- `gh release create vX.Y.Z --target MERGE_SHA --title "Benches X.Y.Z" --notes-file <notes>`. Add `--draft` if the user chose a draft.

## 5. Watch the build

- Find the run for this tag: `gh run list --workflow release.yml --limit 3 --json databaseId,headBranch,status`. The new run can take a few seconds to show up, and until it does the top row is the previous release's run. Pick the run whose `headBranch` is `vX.Y.Z`, and look again if there isn't one yet.
- In the background: `gh run watch RUN --exit-status --interval 30`. A build takes about 8 to 10 minutes.
- Afterwards, check that `gh release view vX.Y.Z --json assets` lists the zip, that the body contains `<!-- install -->`, and that `gh api repos/garthdw/homebrew-tap/contents/Casks/benches.rb --jq .content | base64 --decode` names the new version. If the run failed, show the failing step's log (`gh run view RUN --log-failed`) and ask before rerunning (`gh run rerun RUN`).

## 6. Clean up

Switch to `main` and pull with `--ff-only`, then delete the local `release/vX.Y.Z` branch. GitHub deletes the remote branch when the PR merges.

Report the release URL and the asset name, and say that the download itself hasn't been launched. Offer to smoke-test it: download the zip into a fresh scratchpad folder, `xattr -dr com.apple.quarantine`, and launch it with `RUNE_OPEN_INACTIVE=1`.
