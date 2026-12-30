---
name: naberius-release
description: Prepare, tag, publish and verify a Naberius Linux Inspector release on GitHub. Use for release readiness reviews as well as authorized releases.
---

# Release Naberius

Stop at the stage the maintainer requested. A tag push is public even when the GitHub release is a draft.

## Prepare the release PR

1. Read `docs/roadmap.md`. For 0.1.0 inspect PR #437 on `release/inspector-010` and its `docs/checks/real-mic.md`, `docs/checks/inspector-0.1.0.md` and `docs/checks/release-0.1.0.md`. The kit and tag workflow are on that branch until merged.
2. **Real microphone verification is the main remaining gate for 0.1.0.** Confirm the ASTAROT beta is available and point the kit at the approved build. Record the six normal checks, unplug/replug, two-hour monitoring and first-time user results. A virtual source cannot clear this gate. Treat DEVICE_NO_MIC as blocked. Share only each run's summary.md. Keep #437 open until the evidence is complete and reviewed.
3. Set the approved package version in Cargo.toml if needed. Run `cargo check` to refresh Cargo.lock and review the diff for unrelated updates. Check `cargo pkgid --locked`, CLI version, README and CHANGELOG.md against the intended Linux Inspector scope. Include only this version's notes in the workflow input. Resolve review threads and verify all required CI checks before merge.

## Tag and create the draft

Use a clean clone with mise and the release checklist for the approved version. Stop on any failure. Fetch main, verify its full SHA against the maintainer's approval and inspect any intervening commits. Detach at that SHA. Confirm the tag workflow exists there and creates a draft on a version tag. Run the repository checks in docs/development.md, `cargo test --locked`, `cargo build --locked` and `bash tests/pipewire.sh`.

With explicit tag authorization, set VERSION to the approved numeric version and SHA to that full commit. Check for existing local and remote tags and GitHub releases. If any exist, inspect them and stop before repeating a step.

```bash
set -euo pipefail
tag="v${VERSION:?}"
test "$(git rev-parse HEAD)" = "${SHA:?}"
test "$(cargo pkgid --locked | cut -d@ -f2)" = "$VERSION"
test -z "$(git status --porcelain)"
test -z "$(git tag --list "$tag")"
remote=$(git ls-remote --tags origin "refs/tags/$tag")
test -z "$remote"
git tag -a "$tag" "$SHA" -m "Naberius $VERSION"
git push origin "refs/tags/$tag"
```

Verify **Draft Linux release** succeeded for this tag and SHA. The workflow runs `gh release create` with `--draft`. On failure inspect logs and partial assets. Never move the tag or create a duplicate release.

## Verify and publish

Run the version's release checklist against the downloaded draft. Confirm draft status, tag, notes, exact asset names, SHA256SUMS, archive contents, licenses, CLI version and help. Run the isolated PipeWire test on the extracted binary. Retain the verified files and checksums.

Only after the maintainer approves this verified draft, run `gh release edit "$tag" --draft=false`. Read back `gh release view "$tag" --json isDraft,tagName,url,body,assets`. Confirm public status, notes and assets, and verify the peeled remote tag still points to the approved SHA. Download again into a fresh directory, run `sha256sum --check SHA256SUMS` there and compare every file byte for byte with the draft. Report the URL, SHA, checksums and any discrepancy.
