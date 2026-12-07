#!/usr/bin/env bash
# Drop unreadable `*.profraw` files before `cargo llvm-cov report` merges them.
#
# The test suite kills process groups on purpose (grouped timeouts, job
# objects). An instrumented child killed while it writes its profile leaves a
# truncated `.profraw`, and one such file fails the whole merge with
# "file header is corrupt" / "no profile can be merged" even when every test
# passed (CI flake survey 2026-12-06, item 7; track 0626).
#
# Inputs match the report's merge exactly (cargo-llvm-cov 0.9.1, the version
# `taiki-e/install-action` installs in the `coverage` job):
# - `merge_profraw` (src/report.rs) merges the glob `<target_dir>/*.profraw`,
#   that is the immediate children of the target dir only, never a subdirectory;
# - `<target_dir>` (src/cargo.rs) is `$CARGO_LLVM_COV_TARGET_DIR` (relative to
#   the current directory) when set, else `<cargo target_directory>/llvm-cov-target`.
# Each file is checked with the operation the report runs on it,
# `llvm-profdata merge -sparse`, so a file kept here is one the merge accepts.
#
# Every dropped file is printed as a `::warning::` line. The script fails when no
# readable file remains, so an all-corrupt run still fails the job.
#
# Usage (from the workspace root): bash scripts/coverage-drop-bad-profraw.sh [DIR]
# DIR overrides the resolved target dir (the script test uses it).
set -euo pipefail

resolve_dir() {
  if [[ -n "${CARGO_LLVM_COV_TARGET_DIR:-}" ]]; then
    printf '%s\n' "$CARGO_LLVM_COV_TARGET_DIR"
    return
  fi
  local meta target
  meta="$(cargo metadata --format-version 1 --no-deps)"
  target="$(printf '%s' "$meta" | grep -o '"target_directory":"[^"]*"' | head -n 1 | sed 's/^"target_directory":"//; s/"$//')"
  if [[ -z "$target" ]]; then
    echo "::error::cannot resolve the cargo target directory from cargo metadata" >&2
    exit 1
  fi
  printf '%s/llvm-cov-target\n' "$target"
}

resolve_profdata() {
  if [[ -n "${LLVM_PROFDATA:-}" ]]; then
    printf '%s\n' "$LLVM_PROFDATA"
    return
  fi
  local sysroot candidate
  sysroot="$(rustc --print sysroot)"
  for candidate in "$sysroot"/lib/rustlib/*/bin/llvm-profdata; do
    if [[ -x "$candidate" ]]; then
      printf '%s\n' "$candidate"
      return
    fi
  done
  echo "::error::llvm-profdata not found under $sysroot (install the llvm-tools-preview component)" >&2
  exit 1
}

dir="${1:-$(resolve_dir)}"
profdata="$(resolve_profdata)"

scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT

shopt -s nullglob dotglob
kept=0
dropped=0
for file in "$dir"/*.profraw; do
  [[ -f "$file" ]] || continue
  if "$profdata" merge -sparse "$file" -o "$scratch/probe.profdata" >/dev/null 2>"$scratch/err"; then
    kept=$((kept + 1))
  else
    reason="$(tr '\n' ' ' <"$scratch/err")"
    echo "::warning::dropping unreadable profraw: $file (${reason})"
    rm -f -- "$file"
    dropped=$((dropped + 1))
  fi
done

echo "coverage profraw filter: dir=$dir kept=$kept dropped=$dropped"
if [[ "$kept" -eq 0 ]]; then
  echo "::error::no readable *.profraw remains in $dir; coverage cannot be reported" >&2
  exit 1
fi
