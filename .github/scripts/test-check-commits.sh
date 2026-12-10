#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Tests check-commits.sh on a scratch repository: a person's co-author trailer passes, a tool's fails, so
# the guard cannot go inert without CI noticing.
set -euo pipefail
script="$(cd "$(dirname "$0")" && pwd)/check-commits.sh"
repo="$(mktemp -d)"
trap 'rm -rf "$repo"' EXIT
export GIT_AUTHOR_NAME="Test Person" GIT_COMMITTER_NAME="Test Person"
export GIT_AUTHOR_EMAIL="1+test@users.noreply.github.com" GIT_COMMITTER_EMAIL="1+test@users.noreply.github.com"
cd "$repo"
git init -q
git commit -q --allow-empty -m "base"
base="$(git rev-parse HEAD)"
fail=0
n=0

# One commit on a new branch from base; $1 is pass or fail, the rest are git commit arguments.
case_of() {
  local want="$1"
  shift
  n=$((n + 1))
  git checkout -q -b "case$n" "$base"
  git commit -q --allow-empty "$@"
  local got=fail
  if bash "$script" "$base" HEAD >/dev/null 2>&1; then got=pass; fi
  if [[ "$got" != "$want" ]]; then
    echo "case $n: expected $want, got $got: $*"
    fail=1
  fi
}

case_of pass -s -m "change" -m "Co-Authored-By: Asha <123+asha@users.noreply.github.com>"
case_of pass -s -m "change" -m "Co-Authored-By: Ravi <ravi@example.com>"
case_of fail -s -m "change" -m "Co-Authored-By: Helper 5 <noreply@vendor.example>"
case_of fail -s -m "change" -m "Co-authored-by: some-app[bot] <1+some-app[bot]@users.noreply.github.com>"
case_of fail -s -m "change" -m "Co-Authored-By: Copilot <copilot@example.com>"
case_of fail -s -m "change" -m "Generated with a tool"
case_of fail -s -m "change" -m "🤖 Generated with [Tool](https://example.com)"
case_of fail -s -m "change" -m "Co-Authored-By: Some Agent <agent@vendor.example>"
case_of pass -s -m "change" -m "Co-Authored-By: Mira <mira@user-agent.example>"
case_of fail -s -m "change" -m "Co-Authored-By: build bot <ci@example.com>"
case_of fail -s -m "change" -m "Co-Authored-By: Kai Tool <bot@vendor.example>"
case_of fail -s -m "change" -m "Co-Authored-By: Kai Tool <agent@vendor.example>"
case_of pass -s -m "change" -m "Docs generated with cargo doc are in target/."
case_of fail -m "no sign-off"

if [[ "$fail" == 0 ]]; then echo "check-commits.sh: all $n cases as expected"; fi
exit "$fail"
