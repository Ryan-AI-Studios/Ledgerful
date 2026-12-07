#!/usr/bin/env bash
# Cases for scripts/coverage-drop-bad-profraw.sh (track 0626).
#
# 1. Stub section (always): a fake llvm-profdata accepts files whose first line is
#    GOOD. Covers drop-and-warn, keep, all-bad, empty, and a readable file in a
#    subdirectory that the report never merges (it must not count as kept).
# 2. Real LLVM section: a tiny program built with `-C instrument-coverage`
#    writes real profiles; a truncated copy is planted. The kept files must
#    merge, and the truncated one alone must fail. Needs rustc and the
#    llvm-tools-preview component; it fails closed when they are missing.
# 3. cargo-llvm-cov section: the `coverage` job's own three commands
#    (`cargo llvm-cov nextest --workspace --no-report`, this script, `cargo llvm-cov
#    report --workspace --html --output-dir`) on a one-test temp crate, with good and corrupt
#    profiles mixed (HTML must be written), with the filter skipped (the report
#    must fail, which is the CI failure), and with only corrupt profiles (the
#    filter must fail). Needs `cargo llvm-cov` and `cargo nextest` on PATH; it
#    fails closed unless COVERAGE_TEST_SKIP_LLVM_COV=1 is set (loud notice).
#
# Not wired into CI. Run from the repo root: bash scripts/test-coverage-drop-bad-profraw.sh
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FILTER="${SCRIPT_DIR}/coverage-drop-bad-profraw.sh"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

pass=0
fail=0

ok() { echo "PASS: $1"; pass=$((pass + 1)); }
no() { echo "FAIL: $1" >&2; fail=$((fail + 1)); }

# --- 1. stub section --------------------------------------------------------
stub="$TMP/stub-profdata"
cat >"$stub" <<'EOF'
#!/usr/bin/env bash
# merge -sparse <file> -o <out>: accept a file whose first line is GOOD.
[[ "$1" == merge ]] || exit 2
[[ "$(head -n 1 "$3")" == GOOD ]] && exit 0
echo "stub: file header is corrupt" >&2
exit 1
EOF
chmod +x "$stub"

d="$TMP/stub-mixed"
mkdir -p "$d/nested"
echo GOOD >"$d/a.profraw"
echo GOOD >"$d/b.profraw"
echo BAD >"$d/c.profraw"
echo GOOD >"$d/nested/n.profraw"
echo BAD >"$d/other.txt"
if out="$(LLVM_PROFDATA="$stub" bash "$FILTER" "$d" 2>&1)"; then
  ok "stub mixed: exit 0"
else
  no "stub mixed: exit non-zero: $out"
fi
[[ ! -e "$d/c.profraw" ]] && ok "stub mixed: unreadable file removed" || no "stub mixed: c.profraw kept"
grep -q "::warning::dropping unreadable profraw: $d/c.profraw" <<<"$out" \
  && ok "stub mixed: unreadable file named in a warning" || no "stub mixed: no warning: $out"
[[ -e "$d/a.profraw" && -e "$d/b.profraw" ]] && ok "stub mixed: readable files kept" || no "stub mixed: a readable file was removed"
[[ -e "$d/nested/n.profraw" && -e "$d/other.txt" ]] && ok "stub mixed: nested and non-profraw files untouched" || no "stub mixed: touched a file outside the merge inputs"
grep -q "kept=2 dropped=1" <<<"$out" && ok "stub mixed: counts kept=2 dropped=1" || no "stub mixed: counts: $out"

d="$TMP/stub-all-bad"
mkdir -p "$d/nested"
echo BAD >"$d/x.profraw"
echo GOOD >"$d/nested/readable-but-not-merged.profraw"
if out="$(LLVM_PROFDATA="$stub" bash "$FILTER" "$d" 2>&1)"; then
  no "stub all-bad: exit 0 although no merge input is readable: $out"
else
  ok "stub all-bad: exit non-zero (a nested readable file does not count)"
fi
grep -q "::error::no readable" <<<"$out" && ok "stub all-bad: error line" || no "stub all-bad: no error line: $out"

d="$TMP/stub-empty"
mkdir -p "$d"
if LLVM_PROFDATA="$stub" bash "$FILTER" "$d" >/dev/null 2>&1; then
  no "stub empty: exit 0 with no profiles"
else
  ok "stub empty: exit non-zero"
fi

d="$TMP/stub-dot"
mkdir -p "$d"
echo GOOD >"$d/.hidden.profraw"
echo BAD >"$d/.hidden-bad.profraw"
if out="$(LLVM_PROFDATA="$stub" bash "$FILTER" "$d" 2>&1)" && [[ ! -e "$d/.hidden-bad.profraw" ]]; then
  ok "stub dotfiles: checked like the report's glob (leading dot matches)"
else
  no "stub dotfiles: $out"
fi

# --- 2. real LLVM section ---------------------------------------------------
sysroot="$(rustc --print sysroot)"
profdata=""
for candidate in "$sysroot"/lib/rustlib/*/bin/llvm-profdata; do
  [[ -x "$candidate" ]] && profdata="$candidate"
done
if [[ -z "$profdata" ]]; then
  no "real: llvm-profdata missing under $sysroot (rustup component add llvm-tools-preview)"
else
  r="$TMP/real"
  mkdir -p "$r/profiles"
  cat >"$r/prog.rs" <<'EOF'
fn main() {
    let n: u64 = std::env::args().count() as u64;
    let mut s = 0u64;
    for i in 0..(n * 1000) { if i % 3 == 0 { s += i; } else { s ^= i; } }
    println!("{s}");
}
EOF
  rustc -C instrument-coverage -o "$r/prog" "$r/prog.rs"
  LLVM_PROFILE_FILE="$r/profiles/run1.profraw" "$r/prog" a >/dev/null
  LLVM_PROFILE_FILE="$r/profiles/run2.profraw" "$r/prog" a b >/dev/null
  size="$(stat -c %s "$r/profiles/run1.profraw")"
  head -c "$((size / 2))" "$r/profiles/run1.profraw" >"$r/profiles/truncated.profraw"
  cp "$r/profiles/truncated.profraw" "$r/truncated.copy"

  # Control: without the filter the merge fails on the planted file.
  if "$profdata" merge -sparse "$r"/profiles/*.profraw -o "$r/unfiltered.profdata" 2>"$r/unfiltered.err"; then
    no "real control: merge accepted the truncated file"
  else
    ok "real control: unfiltered merge fails ($(head -n 1 "$r/unfiltered.err"))"
  fi

  if out="$(bash "$FILTER" "$r/profiles" 2>&1)"; then
    ok "real mixed: filter exit 0"
  else
    no "real mixed: filter failed: $out"
  fi
  [[ ! -e "$r/profiles/truncated.profraw" ]] && ok "real mixed: truncated file removed" || no "real mixed: truncated file kept"
  [[ -e "$r/profiles/run1.profraw" && -e "$r/profiles/run2.profraw" ]] && ok "real mixed: real profiles kept" || no "real mixed: a real profile was removed"
  if "$profdata" merge -sparse "$r"/profiles/*.profraw -o "$r/merged.profdata" 2>/dev/null; then
    ok "real mixed: merge over the remainder succeeds"
  else
    no "real mixed: merge over the remainder fails"
  fi

  mkdir -p "$r/only-bad"
  cp "$r/truncated.copy" "$r/only-bad/t.profraw"
  if bash "$FILTER" "$r/only-bad" >/dev/null 2>&1; then
    no "real only-bad: filter exit 0"
  else
    ok "real only-bad: filter exit non-zero"
  fi
fi

# --- 3. cargo-llvm-cov section ----------------------------------------------
if ! cargo llvm-cov --version >/dev/null 2>&1 || ! cargo nextest --version >/dev/null 2>&1; then
  if [[ "${COVERAGE_TEST_SKIP_LLVM_COV:-}" == 1 ]]; then
    echo "NOTICE: COVERAGE_TEST_SKIP_LLVM_COV=1: the cargo-llvm-cov section did NOT run" >&2
  else
    no "llvm-cov: cargo llvm-cov and cargo nextest must be on PATH (or set COVERAGE_TEST_SKIP_LLVM_COV=1)"
  fi
else
  c="$TMP/crate"
  mkdir -p "$c/src"
  cat >"$c/Cargo.toml" <<'EOF'
[package]
name = "covfixture"
version = "0.1.0"
edition = "2021"

[workspace]
EOF
  cat >"$c/src/lib.rs" <<'EOF'
pub fn pick(n: u32) -> u32 {
    if n % 2 == 0 { n / 2 } else { 3 * n + 1 }
}

#[cfg(test)]
mod tests {
    #[test]
    fn even() { assert_eq!(super::pick(4), 2); }
    #[test]
    fn odd() { assert_eq!(super::pick(3), 10); }
}
EOF
  covdir="$c/target/llvm-cov-target"
  (cd "$c" && cargo llvm-cov nextest --workspace --no-report >"$TMP/collect.log" 2>&1) \
    && ok "llvm-cov: nextest --no-report collected" || no "llvm-cov: collection failed: $(tail -n 5 "$TMP/collect.log")"
  shopt -s nullglob
  real=("$covdir"/*.profraw)
  shopt -u nullglob
  if [[ "${#real[@]}" -gt 0 ]]; then
    ok "llvm-cov: ${#real[@]} profraw file(s) are immediate children of $covdir"
    size="$(stat -c %s "${real[0]}")"
    head -c "$((size / 2))" "${real[0]}" >"$TMP/corrupt.profraw"
    cp "$TMP/corrupt.profraw" "$covdir/zz-corrupt.profraw"
    mkdir -p "$covdir/nested"
    cp "${real[0]}" "$covdir/nested/not-an-input.profraw"

    # Control: the CI failure, reproduced with the planted file and no filter.
    if (cd "$c" && cargo llvm-cov report --workspace --html --output-dir "$TMP/html-unfiltered" >"$TMP/unfiltered.log" 2>&1); then
      no "llvm-cov control: report accepted a corrupt profile"
    else
      ok "llvm-cov control: report without the filter fails ($(grep -m 1 -iE 'corrupt|no profile|failed to merge' "$TMP/unfiltered.log" || true))"
    fi

    if (cd "$c" && bash "$FILTER" >"$TMP/filter.log" 2>&1); then
      ok "llvm-cov mixed: filter resolved $covdir and exited 0"
    else
      no "llvm-cov mixed: filter failed: $(cat "$TMP/filter.log")"
    fi
    grep -q "dir=$covdir kept=${#real[@]} dropped=1" "$TMP/filter.log" \
      && ok "llvm-cov mixed: kept=${#real[@]} dropped=1 in the report's own directory" \
      || no "llvm-cov mixed: unexpected filter result: $(cat "$TMP/filter.log")"
    if (cd "$c" && cargo llvm-cov report --workspace --html --output-dir "$TMP/html" >"$TMP/report.log" 2>&1) \
      && [[ -s "$TMP/html/html/index.html" ]]; then
      ok "llvm-cov mixed: report --html wrote html/index.html"
    else
      no "llvm-cov mixed: report failed: $(tail -n 5 "$TMP/report.log")"
    fi

    for f in "$covdir"/*.profraw; do cp "$TMP/corrupt.profraw" "$f"; done
    if (cd "$c" && bash "$FILTER" >"$TMP/filter-bad.log" 2>&1); then
      no "llvm-cov only-bad: filter exit 0 (a nested readable file must not count)"
    else
      ok "llvm-cov only-bad: filter exit non-zero"
    fi
  else
    no "llvm-cov: no profraw under $covdir"
  fi
fi

echo "passed=$pass failed=$fail"
[[ "$fail" -eq 0 ]]
