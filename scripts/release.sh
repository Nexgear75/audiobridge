#!/bin/sh
# Cut a release: bump the version, date the CHANGELOG, commit, tag and push.
# GitHub Actions then builds the 4 binaries, publishes the release and updates
# the formula in Nexgear75/homebrew-tap. Then, on each machine: brew upgrade audiobridge
#
#   scripts/release.sh 0.2.0
set -eu

version="${1:?usage: scripts/release.sh <version>}"
version="${version#v}"
cd "$(dirname "$0")/.."

[ "$(git branch --show-current)" = main ] || { echo "not on main" >&2; exit 1; }
[ -z "$(git status --porcelain)" ] || { echo "working tree not clean" >&2; exit 1; }
git fetch -q origin main
[ "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" ] || { echo "main is not in sync with origin/main" >&2; exit 1; }
git rev-parse -q --verify "refs/tags/v$version" >/dev/null && { echo "tag v$version already exists" >&2; exit 1; }

# The [Unreleased] section becomes the release notes: refuse an empty one.
notes="$(awk '/^## \[Unreleased\]/ { on = 1; next } on && /^## \[/ { exit } on { print }' CHANGELOG.md | grep -v '^[[:space:]]*$' || true)"
[ -n "$notes" ] || { echo "CHANGELOG.md: [Unreleased] is empty, describe the changes first" >&2; exit 1; }

# perl rather than sed: identical behaviour on macOS (BSD) and Linux (GNU).
perl -0pi -e "s/^version = \".*?\"/version = \"$version\"/m" Cargo.toml
perl -pi -e "s/^## \\[Unreleased\\]\$/## [Unreleased]\n\n## [$version] - $(date +%Y-%m-%d)/" CHANGELOG.md
grep -q "^## \[$version\]" CHANGELOG.md || { echo "failed to update CHANGELOG.md" >&2; exit 1; }

cargo check -q --locked 2>/dev/null || cargo check -q   # refresh Cargo.lock
cargo test -q

git add Cargo.toml Cargo.lock CHANGELOG.md
git commit -q -m "audiobridge $version"
git tag -a "v$version" -m "audiobridge $version"
git push -q origin main "v$version"
echo "v$version pushed. Follow the release: gh run watch \$(gh run list -w Release -L1 --json databaseId -q '.[0].databaseId')"
