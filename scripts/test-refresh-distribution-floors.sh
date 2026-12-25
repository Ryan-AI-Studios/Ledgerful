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
  # The date is when the index was read, not when the manifest was published.
  if grep -Fq 'Ledgerful`, checked 2026-01-01)' "${TMP}/zero/installation.md" \
    && grep -Fq '(checked 2026-01-01); GitHub' "${TMP}/zero/package-distribution.md" \
    && grep -Fq 'Ledgerful`, checked 2026-01-01)' "${TMP}/zero/package-distribution.md" \
    && grep -Eq 'live on winget at [*][*][^*]+[*][*], checked 2026-01-01' "${TMP}/zero/package-distribution.md"; then
    assert_pass "as-of date is written as the date of the check"
  else
    assert_fail "as-of date is written as the date of the check"
  fi
else
  assert_fail "zero-pr write+check"
fi

# --- the index holds the latest version: whole sentences, no lag note --------
seed_docs "${TMP}/current"
mkdir -p "${TMP}/current-facts"
printf 'v0.2.14\n' > "${TMP}/current-facts/latest.tag"
printf '0.2.13\n0.2.14\n' > "${TMP}/current-facts/winget-dirs.txt"
printf '2026-01-01\n' > "${TMP}/current-facts/as-of.txt"
: > "${TMP}/current-facts/open-prs.txt"
if bash "$SCRIPT" --write --docs-dir "${TMP}/current" --fixtures-dir "${TMP}/current-facts" \
  && bash "$SCRIPT" --check --docs-dir "${TMP}/current" --fixtures-dir "${TMP}/current-facts" \
  && grep -Fq 'GitHub Release **v0.2.14** is published.<!-- /lf-floor:I-57 -->' "${TMP}/current/installation.md" \
  && grep -Fq 'GitHub **v0.2.14** published.<!-- /lf-floor:P-13 -->' "${TMP}/current/package-distribution.md" \
  && grep -Fq 'GitHub Release **v0.2.14** is published (checked 2026-01-01).<!-- /lf-floor:P-217 -->' "${TMP}/current/package-distribution.md"; then
  assert_pass "a current index gives whole sentences"
else
  assert_fail "a current index gives whole sentences"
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
repo="microsoft/winget-pkgs"
printf '%s\n' "$*" >> "$WINGET_READ_LOG"

search_rows() {
  local number
  for number in "$@"; do
    printf '%s\t%s 0.2.24\n' "$number" "$title"
  done
}

pr_metadata() {
  printf '%s\t%s\t%s 0.2.24\t%s\t%s\t%s\t%s\n' \
    "$1" "$2" "$title" "$3" "$4" "$5" "$6"
}

manifest_files() {
  printf '%s\n' "$prefix.yaml" "$prefix.installer.yaml" "$prefix.locale.en-US.yaml" "$@"
}

owner="Ryan-AI-Studios"
case "$*" in
  "api repos/Ryan-AI-Studios/Ledgerful/releases/latest "*) printf 'v0.2.24\n' ;;
  "api --paginate repos/$repo/contents/manifests/l/Ledgerful/Ledgerful "*)
    printf '0.2.21\n0.2.9\n'
    ;;
  "pr list --repo $repo "*)
    printf '504094\t%s 0.2.23\n' "$title"
    case "$WINGET_SCENARIO" in
      indexed) search_rows 504272 504273 504274 504275 ;;
      transient-indexed) search_rows 504272 ;;
      indexed-api-fail) search_rows 504272 504276 ;;
      unverified-indexed) search_rows 504276 ;;
      distinct) search_rows 504277 504272 504272 504278 504279 504280 ;;
      search-error) exit 90 ;;
    esac
    ;;
  "api repos/$repo/pulls/504272 "*)
    [[ "$WINGET_SCENARIO" != direct-metadata-fail ]] || exit 90
    pr_metadata 504272 open "$owner" "$repo" true 3
    ;;
  "api repos/$repo/pulls/504273 "*) pr_metadata 504273 open other-contributor "$repo" true 3 ;;
  "api repos/$repo/pulls/504274 "*) pr_metadata 504274 open "$owner" "$repo" true 4 ;;
  "api repos/$repo/pulls/504275 "*) pr_metadata 504275 closed "$owner" "$repo" true 3 ;;
  "api repos/$repo/pulls/504276 "*) exit 90 ;;
  "api repos/$repo/pulls/504277 "*) pr_metadata 504277 open "$owner" "$repo" true 4 ;;
  "api repos/$repo/pulls/504278 "*) pr_metadata 504278 open "$owner" other/winget-pkgs true 3 ;;
  "api repos/$repo/pulls/504279 "*) pr_metadata 504279 open "$owner" "$repo" false 3 ;;
  "api repos/$repo/pulls/504280 "*) pr_metadata 504280 open "$owner" "$repo" true 4 ;;
  "api --paginate repos/$repo/pulls/504272/files?per_page=100 "*)
    [[ "$WINGET_SCENARIO" != direct-files-fail ]] || exit 90
    if [[ "$WINGET_SCENARIO" == transient-* &&
          "$(grep -Fc '/pulls/504272/files?' "$WINGET_READ_LOG")" == 1 ]]; then
      printf '%s\n' "$prefix.yaml" "$prefix.installer.yaml"
    else
      manifest_files
    fi
    ;;
  "api --paginate repos/$repo/pulls/504274/files?per_page=100 "*) manifest_files 'README.md' ;;
  "api --paginate repos/$repo/pulls/504277/files?per_page=100 "*) manifest_files "$prefix.locale.fr-FR.yaml" ;;
  "api --paginate repos/$repo/pulls/504280/files?per_page=100 "*) manifest_files ;;
  *) echo "unexpected gh fixture call: $*" >&2; exit 91 ;;
esac
EOF
chmod +x "${TMP}/mock-bin/gh"

run_remote_fixture() {
  local docs="$1" scenario="$2" url="$3" mode="$4"
  local read_log="${docs}/gh-read.log"
  : > "$read_log"
  PATH="${TMP}/mock-bin:$PATH" WINGET_SCENARIO="$scenario" WINGET_PR_URL="$url" \
    WINGET_READ_LOG="$read_log" bash "$SCRIPT" "$mode" --docs-dir "$docs"
}

current_url="https://github.com/microsoft/winget-pkgs/pull/504272"
seed_docs "${TMP}/handoff"
if run_remote_fixture "${TMP}/handoff" lag "$current_url" --write \
  && grep -Fq 'Open version PR #504272.' "${TMP}/handoff/installation.md" \
  && run_remote_fixture "${TMP}/handoff" lag '' --check \
  && [[ "$(grep -Fc '/pulls/504272 --jq' "${TMP}/handoff/gh-read.log")" == 1 ]] \
  && run_remote_fixture "${TMP}/handoff" indexed '' --check; then
  assert_pass "lagging search agrees with separately verified docs and the indexed check"
else
  assert_fail "lagging search agrees with separately verified docs and the indexed check"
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

# An unsafe or stale doc seed cannot become a fact by appearing between markers.
sed 's/Open version PR #504272\./Open version PR #504275./' \
  "${TMP}/handoff/installation.md" > "${TMP}/handoff/closed-version.md"
printf '\nOutside a fact site #504276.\n' >> "${TMP}/handoff/closed-version.md"
mv "${TMP}/handoff/closed-version.md" "${TMP}/handoff/installation.md"
if run_remote_fixture "${TMP}/handoff" lag '' --check; then
  assert_fail "a closed documented PR fails the lag-window check"
elif grep -Fq '/pulls/504275 --jq' "${TMP}/handoff/gh-read.log" \
  && ! grep -Fq '/pulls/504276 --jq' "${TMP}/handoff/gh-read.log"; then
  assert_pass "a closed documented PR fails the lag-window check and unmarked IDs are ignored"
else
  assert_fail "a closed documented PR fails the lag-window check and unmarked IDs are ignored"
fi

for scenario in transient-indexed transient-lag; do
  seed_docs "${TMP}/$scenario"
  if run_remote_fixture "${TMP}/$scenario" "$scenario" "$current_url" --write \
    && grep -Fq 'Open version PR #504272.' "${TMP}/$scenario/installation.md" \
    && [[ "$(grep -Fc '/pulls/504272/files?' "${TMP}/$scenario/gh-read.log")" == 2 ]]; then
    assert_pass "$scenario recovers an incoherent first manifest roster"
  else
    assert_fail "$scenario recovers an incoherent first manifest roster"
  fi
done

for scenario in direct-metadata-fail direct-files-fail; do
  seed_docs "${TMP}/$scenario"
  if run_remote_fixture "${TMP}/$scenario" "$scenario" "$current_url" --write; then
    assert_fail "$scenario fails closed"
  elif cmp -s "$REPO_ROOT/docs/installation.md" "${TMP}/$scenario/installation.md"; then
    assert_pass "$scenario fails closed before writing"
  else
    assert_fail "$scenario fails closed before writing"
  fi
done

for scenario in indexed-api-fail search-error; do
  seed_docs "${TMP}/$scenario"
  if run_remote_fixture "${TMP}/$scenario" "$scenario" "$current_url" --write \
    && grep -Fq 'Open version PR #504272.' "${TMP}/$scenario/installation.md" \
    && run_remote_fixture "${TMP}/$scenario" "$scenario" '' --check; then
    assert_pass "$scenario preserves verified write and check claims"
  else
    assert_fail "$scenario preserves verified write and check claims"
  fi
done

seed_docs "${TMP}/unverified-indexed"
if run_remote_fixture "${TMP}/unverified-indexed" unverified-indexed '' --write; then
  assert_fail "unverifiable search candidate fails without independent evidence"
else
  assert_pass "unverifiable search candidate fails without independent evidence"
fi

seed_docs "${TMP}/distinct"
if run_remote_fixture "${TMP}/distinct" distinct "$current_url" --write \
  && grep -Fq 'Open version PRs #504272, #504277.' "${TMP}/distinct/installation.md" \
  && [[ "$(grep -Fc '/pulls/504272 --jq' "${TMP}/distinct/gh-read.log")" == 1 ]] \
  && run_remote_fixture "${TMP}/distinct" distinct '' --check; then
  assert_pass "valid locale and distinct submissions preserved with invalid base and count excluded"
else
  assert_fail "valid locale and distinct submissions preserved with invalid base and count excluded"
fi

echo ""
echo "refresh-distribution-floors tests: ${pass} passed, ${fail} failed"
if [[ "$fail" -ne 0 ]]; then
  exit 1
fi
exit 0
