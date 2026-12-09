#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Checks the commits BASE..HEAD: each one carries a `Signed-off-by:` line for its author (DCO) and no trailer
# that names a program as a co-author.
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
  if grep -qiE '^(co-authored-by:.*(noreply@anthropic\.com|copilot|bot\b)|generated with )' <<<"$body"; then
    echo "::error::commit $c names a tool as an author; commits are authored by people"
    status=1
  fi
done
exit "$status"
