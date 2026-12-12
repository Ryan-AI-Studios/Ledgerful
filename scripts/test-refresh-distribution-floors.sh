#!/usr/bin/env bash
# Hermetic matrix for scripts/refresh-distribution-floors.sh (0434).
# Run from repo root: bash scripts/test-refresh-distribution-floors.sh
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
SCRIPT="${SCRIPT_DIR}/refresh-distribution-floors.sh"
FIXTURES="${REPO_ROOT}/tests/fixtures/distribution-floors"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

pass=0
fail=0

assert_pass() {
  local name="$1"
  echo "PASS: ${name}"
  pass=$((pass + 1))
}

assert_fail() {
  local name="$1"
  local detail="${2:-}"
  echo "FAIL: ${name}${detail:+ — ${detail}}" >&2
  fail=$((fail + 1))
}

chmod +x "$SCRIPT"

seed_docs() {
  local dest="$1"
  mkdir -p "$dest"
  cp "${REPO_ROOT}/docs/installation.md" "$dest/installation.md"
  cp "${REPO_ROOT}/docs/package-distribution.md" "$dest/package-distribution.md"
}

# --- newest semver from alphabetical-and-paged listing ---------------------
seed_docs "${TMP}/semver"
if ! bash "$SCRIPT" --write --docs-dir "${TMP}/semver" --fixtures-dir "$FIXTURES"; then
  assert_fail "write with paged listing"
else
  if grep -Fq '**0.2.14**' "${TMP}/semver/installation.md" && ! grep -Fq '**0.2.8**' "${TMP}/semver/installation.md"; then
    assert_pass "paged listing picks newest semver 0.2.14 not 0.2.8"
  else
    assert_fail "paged listing picks newest semver 0.2.14 not 0.2.8"
  fi
fi

# --- write + check round-trip ---------------------------------------------
seed_docs "${TMP}/round"
if bash "$SCRIPT" --write --docs-dir "${TMP}/round" --fixtures-dir "$FIXTURES" \
  && bash "$SCRIPT" --check --docs-dir "${TMP}/round" --fixtures-dir "$FIXTURES"; then
  assert_pass "write then check round-trip"
else
  assert_fail "write then check round-trip"
fi

# idempotent second write
cp "${TMP}/round/installation.md" "${TMP}/round/installation.md.before"
cp "${TMP}/round/package-distribution.md" "${TMP}/round/package-distribution.md.before"
bash "$SCRIPT" --write --docs-dir "${TMP}/round" --fixtures-dir "$FIXTURES"
if cmp -s "${TMP}/round/installation.md" "${TMP}/round/installation.md.before" \
  && cmp -s "${TMP}/round/package-distribution.md" "${TMP}/round/package-distribution.md.before"; then
  assert_pass "second write is a no-op"
else
  assert_fail "second write is a no-op"
fi

# five sites present
for site in I-57 P-13 P-191 P-215 P-217; do
  if grep -Fq "<!-- lf-floor:${site} -->" "${TMP}/round/installation.md" \
    || grep -Fq "<!-- lf-floor:${site} -->" "${TMP}/round/package-distribution.md"; then
    assert_pass "marker ${site} present"
  else
    assert_fail "marker ${site} present"
  fi
done

if grep -Fq 'Open version PR #440829' "${TMP}/round/installation.md"; then
  assert_pass "one open PR is named"
else
  assert_fail "one open PR is named"
fi

# --- one of five sites stale → check exit 1 --------------------------------
seed_docs "${TMP}/stale"
bash "$SCRIPT" --write --docs-dir "${TMP}/stale" --fixtures-dir "$FIXTURES"
# Corrupt only I-57 interior (leave the other four sites current).
awk '
  BEGIN { start = "<!-- lf-floor:I-57 -->"; stop = "<!-- /lf-floor:I-57 -->" }
  {
    s = index($0, start)
    e = index($0, stop)
    if (s > 0 && e > s) {
      prefix = substr($0, 1, s + length(start) - 1)
      suffix = substr($0, e)
      print prefix "community index is live at **0.2.13** (`microsoft/winget-pkgs` `manifests/l/Ledgerful/Ledgerful`, 2026-09-18). GitHub Release **v0.2.14** is published;" suffix
      next
    }
    print
  }
' "${TMP}/stale/installation.md" >"${TMP}/stale/installation.md.stale"
mv "${TMP}/stale/installation.md.stale" "${TMP}/stale/installation.md"
set +e
bash "$SCRIPT" --check --docs-dir "${TMP}/stale" --fixtures-dir "$FIXTURES"
stale_rc=$?
set -e
if [[ "$stale_rc" -eq 1 ]]; then
  assert_pass "one-site stale check exits 1"
else
  assert_fail "one-site stale check exits 1" "rc=${stale_rc}"
fi

# --- zero open PRs omits the sentence; date token any ISO date -------------
seed_docs "${TMP}/zero"
if bash "$SCRIPT" --write --docs-dir "${TMP}/zero" --fixtures-dir "${FIXTURES}/zero-prs" \
  && bash "$SCRIPT" --check --docs-dir "${TMP}/zero" --fixtures-dir "${FIXTURES}/zero-prs"; then
  if grep -Fq 'Open version PR' "${TMP}/zero/installation.md" \
    || grep -Fq 'Open version PR' "${TMP}/zero/package-distribution.md"; then
    assert_fail "zero open PRs omits Open version PR"
  else
    assert_pass "zero open PRs omits Open version PR"
  fi
  if grep -Fq '2026-01-01' "${TMP}/zero/installation.md"; then
    assert_pass "as-of date is written"
  else
    assert_fail "as-of date is written"
  fi
else
  assert_fail "zero-pr write+check"
fi

# --- several open PRs are sorted ------------------------------------------------
seed_docs "${TMP}/multi"
if bash "$SCRIPT" --write --docs-dir "${TMP}/multi" --fixtures-dir "${FIXTURES}/multi-prs"; then
  if grep -Fq 'Open version PRs #440829, #440830' "${TMP}/multi/installation.md"; then
    assert_pass "several open PRs are sorted"
  else
    assert_fail "several open PRs are sorted"
  fi
else
  assert_fail "multi-pr write"
fi

# --- exact release submit handoff and authoritative fallback -----------------
# The mock returns gh's query projections. Include stale search rows that
# disagree with their authoritative metadata or do not belong to this release.
mkdir -p "${TMP}/mock-bin"
cat > "${TMP}/mock-bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
prefix="manifests/l/Ledgerful/Ledgerful/0.2.24/Ledgerful.Ledgerful"
title="New version: Ledgerful.Ledgerful version"
case "$*" in
  "api repos/Ryan-AI-Studios/Ledgerful/releases/latest "*) printf 'v0.2.24\n' ;;
  "api --paginate repos/microsoft/winget-pkgs/contents/manifests/l/Ledgerful/Ledgerful "*)
    printf '0.2.21\n0.2.9\n'
    ;;
  "pr list --repo microsoft/winget-pkgs "*)
    printf '504094\t%s 0.2.23\n' "$title"
    if [[ "$WINGET_SCENARIO" == "indexed" ]]; then
      printf '%s\t%s 0.2.24\n' 504272 "$title" 504273 "$title" 504274 "$title" 504275 "$title"
    fi
    ;;
  "api repos/microsoft/winget-pkgs/pulls/504272 "*) printf '504272\topen\t%s 0.2.24\tRyan-AI-Studios\tmicrosoft/winget-pkgs\ttrue\t3\n' "$title" ;;
  "api repos/microsoft/winget-pkgs/pulls/504273 "*) printf '504273\topen\t%s 0.2.24\tother-contributor\tmicrosoft/winget-pkgs\ttrue\t3\n' "$title" ;;
  "api repos/microsoft/winget-pkgs/pulls/504274 "*) printf '504274\topen\t%s 0.2.24\tRyan-AI-Studios\tmicrosoft/winget-pkgs\ttrue\t4\n' "$title" ;;
  "api repos/microsoft/winget-pkgs/pulls/504275 "*) printf '504275\tclosed\t%s 0.2.24\tRyan-AI-Studios\tmicrosoft/winget-pkgs\ttrue\t3\n' "$title" ;;
  "api --paginate repos/microsoft/winget-pkgs/pulls/504272/files?per_page=100 "*)
    printf '%s\n' "$prefix.yaml" "$prefix.installer.yaml" "$prefix.locale.en-US.yaml"
    ;;
  "api --paginate repos/microsoft/winget-pkgs/pulls/504274/files?per_page=100 "*)
    printf '%s\n' "$prefix.yaml" "$prefix.installer.yaml" "$prefix.locale.en-US.yaml" "README.md"
    ;;
  *) echo "unexpected gh fixture call: $*" >&2; exit 91 ;;
esac
EOF
chmod +x "${TMP}/mock-bin/gh"

run_remote_fixture() {
  local docs="$1" scenario="$2" url="$3" mode="$4"
  PATH="${TMP}/mock-bin:$PATH" WINGET_SCENARIO="$scenario" WINGET_PR_URL="$url" \
    bash "$SCRIPT" "$mode" --docs-dir "$docs"
}

current_url="https://github.com/microsoft/winget-pkgs/pull/504272"
seed_docs "${TMP}/handoff"
if run_remote_fixture "${TMP}/handoff" lag "$current_url" --write \
  && grep -Fq 'Open version PR #504272.' "${TMP}/handoff/installation.md" \
  && run_remote_fixture "${TMP}/handoff" indexed '' --check; then
  assert_pass "exact submission bridges search lag and agrees once indexed"
else
  assert_fail "exact submission bridges search lag and agrees once indexed"
fi

seed_docs "${TMP}/wrong-files"
if run_remote_fixture "${TMP}/wrong-files" indexed "${current_url%/*}/504274" --write \
  && grep -Fq 'Open version PR #504272.' "${TMP}/wrong-files/installation.md" \
  && run_remote_fixture "${TMP}/wrong-files" indexed '' --check; then
  assert_pass "wrong manifest scope, wrong author and closed results cannot displace current submission"
else
  assert_fail "wrong manifest scope, wrong author and closed results cannot displace current submission"
fi

seed_docs "${TMP}/no-output"
if run_remote_fixture "${TMP}/no-output" lag '' --write \
  && run_remote_fixture "${TMP}/no-output" lag 'https://elsewhere.invalid/microsoft/winget-pkgs/pull/504272' --check \
  && ! grep -Fq 'Open version PR' "${TMP}/no-output/installation.md"; then
  assert_pass "missing or malformed handoff does not revive a superseded PR"
else
  assert_fail "missing or malformed handoff does not revive a superseded PR"
fi

echo ""
echo "refresh-distribution-floors tests: ${pass} passed, ${fail} failed"
if [[ "$fail" -ne 0 ]]; then
  exit 1
fi
exit 0
