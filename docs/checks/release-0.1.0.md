# Publishing Naberius 0.1.0

The release notes come from [CHANGELOG.md](../../CHANGELOG.md). The tag workflow creates a draft. Pushing the tag exposes the tag publicly.

1. Review the [desktop results](inspector-0.1.0.md) with the owner. Record the decision on outstanding checks before tagging. Have the maintainer verify all four required checks and resolve any review threads on #437 before merging it.
2. After merge and explicit permission to tag, use a clean clone with the pinned Rust toolchain, PipeWire utilities, unzip and GitHub CLI. Run each block in the same Bash session. Stop on any failed check. Verify the approved main commit against the reviewed changes, including any intervening commits.

```bash
set -euo pipefail
git fetch origin main --no-tags
test -z "$(git status --porcelain)"
read -r -p 'Approved full main SHA: ' approved
test "$(git rev-parse origin/main)" = "$approved"
git switch --detach "$approved"
test "$(cargo pkgid --locked | cut -d@ -f2)" = 0.1.0
remote_tag=$(git ls-remote --tags origin refs/tags/v0.1.0)
test -z "$remote_tag"
cargo test --locked -j 6
cargo build --locked -j 6
bash tests/pipewire.sh
cat CHANGELOG.md
```

3. Confirm the notes describe only this release. Push only the approved tag.

```bash
git tag -a v0.1.0 "$approved" -m 'Naberius 0.1.0'
git push origin refs/tags/v0.1.0
gh run list --workflow release.yml --commit "$approved"
```

4. Check that **Draft Linux release** succeeded for that tag and SHA. If it failed, inspect the logs and any partial draft before taking further action. Never move the tag or publish an incomplete draft. Check the notes against the file and confirm the three asset names.

```bash
gh release view v0.1.0 --json isDraft,assets,body,tagName
test "$(gh release view v0.1.0 --json isDraft --jq .isDraft)" = true
root=$PWD
work=$(mktemp -d)
gh release download v0.1.0 --dir "$work"
cd "$work"
archive=naberius-v0.1.0-x86_64-unknown-linux-gnu.tar.gz
diff -u <(printf '%s\n' SHA256SUMS THIRD-PARTY-LICENSES.txt "$archive" | sort) <(ls -1A | sort)
sha256sum "$archive" THIRD-PARTY-LICENSES.txt | diff -u SHA256SUMS -
diff -u <(printf '%s\n' LICENSE THIRD-PARTY-LICENSES.txt naberius) <(tar tzf "$archive")
mkdir debug
tar xzf "$archive" -C debug
cmp "$root/LICENSE" debug/LICENSE
cmp THIRD-PARTY-LICENSES.txt debug/THIRD-PARTY-LICENSES.txt
cd "$root"
python3 .github/third-party-licenses.py x86_64-unknown-linux-gnu > "$work/notices.txt"
cmp "$work/notices.txt" "$work/THIRD-PARTY-LICENSES.txt"
test "$("$work/debug/naberius" --version)" = 'naberius 0.1.0'
"$work/debug/naberius" --help
CARGO_TARGET_DIR="$work" bash tests/pipewire.sh
```

5. Confirm the help lists doctor, diagnose, mark and report. Record the downloaded checksums. Build hosts and timestamps can change the archive hash. After the owner approves publication of this verified draft, publish and verify the public page and downloads.

```bash
gh release edit v0.1.0 --draft=false
gh release view v0.1.0 --json isDraft,url,assets
gh release download v0.1.0 --dir "$work/public"
for file in SHA256SUMS THIRD-PARTY-LICENSES.txt "$archive"; do
  cmp "$work/$file" "$work/public/$file"
done
```
