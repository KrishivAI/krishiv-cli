#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Checks the commits BASE..HEAD: each one carries a `Signed-off-by:` line for its author (DCO) and no trailer
# that names a program as a co-author. `<noreply@` matches only a local part that is exactly `noreply`
# (a vendor's tool address); a person's GitHub address is `<id>+<name>@users.noreply.github.com`.
# A `Generated with` line may start with non-letters (an emoji); in the middle of a sentence it passes.
# Tested by .github/scripts/test-check-commits.sh.
set -euo pipefail
base="$1"
head="$2"
status=0
for c in $(git rev-list --no-merges "$base..$head"); do
  author="$(git log -1 --format='%an <%ae>' "$c")"
  body="$(git log -1 --format='%B' "$c")"
  if ! grep -qiF "Signed-off-by: $author" <<<"$body"; then
    echo "::error::commit $c has no 'Signed-off-by: $author' line (git commit -s)"
    status=1
  fi
  if grep -qiE '^(co-authored-by:([^<]*(\bbot\b|\bagent\b)|.*(<noreply@|<(bot|agent)@|\[bot\]|copilot|assistant))|[^[:alpha:]]*generated with )' <<<"$body"; then
    echo "::error::commit $c names a tool as an author; commits are authored by people"
    status=1
  fi
done
exit "$status"
