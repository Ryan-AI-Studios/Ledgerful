#!/usr/bin/env bash
# Tag-placement matrix for Gate A (check-release-tag.sh step (e)).
#
# The gate must accept a tag that ships the release-cut tree and reject a tag
# placed after further merges. v0.2.19 shipped four commits past its cut;
# nothing in Gate A noticed, so the notes described less than the tag carried.
#
# Run from the repo root: bash scripts/test-check-release-tag.sh
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

pass=0
fail=0

ok() { echo "PASS: $1"; pass=$((pass + 1)); }
no() { echo "FAIL: $1" >&2; fail=$((fail + 1)); }

# Fixture repo: the four files Gate A reads, plus git history.
write_tree() {
  local dir="$1" version="$2"
  mkdir -p "$dir/mcp-server" "$dir/docs/api" "$dir/scripts/lib"
  cp "${SCRIPT_DIR}/check-release-tag.sh" "$dir/scripts/"
  cp "${SCRIPT_DIR}/lib/release-changelog.sh" "$dir/scripts/lib/"
  cat >"$dir/Cargo.toml" <<EOF
[package]
name = "fixture"
version = "${version}"
EOF
  cat >"$dir/CHANGELOG.md" <<EOF
# Changelog

## [${version}] - 2026-01-01

### Fixed

- fixture entry for ${version}
EOF
  cat >"$dir/mcp-server/package.json" <<EOF
{
  "name": "@fixture/mcp-server",
  "ledgerfulEngineTag": "v${version}"
}
EOF
  cat >"$dir/docs/api/openapi.json" <<EOF
{
  "openapi": "3.1.0",
  "info": {
    "title": "fixture",
    "version": "${version}"
  }
}
EOF
}

git_in() {
  local dir="$1"
  shift
  git -C "$dir" -c user.name=fixture -c user.email=fixture@example.invalid "$@"
}

new_repo() {
  local dir="$1"
  rm -rf "$dir"
  mkdir -p "$dir"
  git_in "$dir" init -q -b main
  write_tree "$dir" "9.9.8"
  git_in "$dir" add -A
  git_in "$dir" commit -q -m "base"
}

run_gate() {
  local dir="$1"
  (cd "$dir" && bash scripts/check-release-tag.sh v9.9.9 2>&1)
}

# --- case 1: tag at the cut commit -----------------------------------------
cut_repo="${TMP}/cut"
new_repo "$cut_repo"
write_tree "$cut_repo" "9.9.9"
git_in "$cut_repo" add -A
git_in "$cut_repo" commit -q -m "chore(release): cut v9.9.9"
git_in "$cut_repo" tag v9.9.9
if out="$(run_gate "$cut_repo")"; then
  if grep -q "tag ships the release-cut tree" <<<"$out"; then
    ok "tag at the cut commit passes"
  else
    no "cut tag passed without reporting tag placement: ${out}"
  fi
else
  no "cut tag was rejected: ${out}"
fi

# --- case 2: one merge landed after the cut --------------------------------
late_repo="${TMP}/late"
new_repo "$late_repo"
write_tree "$late_repo" "9.9.9"
git_in "$late_repo" add -A
git_in "$late_repo" commit -q -m "chore(release): cut v9.9.9"
echo "feature" >"$late_repo/FEATURE.md"
git_in "$late_repo" add -A
git_in "$late_repo" commit -q -m "fix(mcp): shipped after the cut (#999)"
git_in "$late_repo" tag v9.9.9
if out="$(run_gate "$late_repo")"; then
  no "post-cut commit was accepted: ${out}"
else
  if grep -q "does not ship the release-cut tree" <<<"$out" &&
    grep -q "#999" <<<"$out"; then
    ok "post-cut commit is rejected and named"
  else
    no "rejection did not explain the post-cut commit: ${out}"
  fi
fi

# --- case 3: merge-commit cut on an unmoved main still passes --------------
merge_repo="${TMP}/merge"
new_repo "$merge_repo"
git_in "$merge_repo" checkout -q -b release/v9.9.9
write_tree "$merge_repo" "9.9.9"
git_in "$merge_repo" add -A
git_in "$merge_repo" commit -q -m "chore(release): cut v9.9.9"
git_in "$merge_repo" checkout -q main
git_in "$merge_repo" merge -q --no-ff -m "Merge release/v9.9.9" release/v9.9.9
git_in "$merge_repo" tag v9.9.9
if out="$(run_gate "$merge_repo")"; then
  ok "merge-commit cut ships the same tree and passes"
else
  no "merge-commit cut was rejected: ${out}"
fi

echo
echo "check-release-tag tests: ${pass} passed, ${fail} failed"
[ "$fail" -eq 0 ]
