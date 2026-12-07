#!/usr/bin/env bash
# Gate B — release-state drift detector.
#
# Fails when:
#   (1) Cargo.toml's version X has a dated, closed CHANGELOG section
#       ## [X] - YYYY-MM-DD but no refs/tags/vX exists on the remote.
#   (2) published @ledgerful/mcp-server ledgerfulEngineTag (latest dist-tag)
#       does not equal the newest remote vX.Y.Z tag (0101 npm channel gate).
# Exit 0 when (1) is still under ## [Unreleased] (normal in-dev) and (2) matches
# (or the registry is unreachable — warn-not-fail, see below).
#
# Report-only (non-failing) warning when the embedded dashboard frontend pin
# (.github/frontend-pin.sha, built by .github/workflows/embedded-dashboard.yml)
# is behind ledgerful-frontend main. Refresh it only by the pairing recipe in
# docs/package-distribution.md ("Embedded dashboard pairing"): the pin and the
# vendored CSP manifest move together.
# smoke.yml does not check out the frontend (0492).
#
# Optional env for deterministic red-path tests (DoD-4):
#   LEDGERFUL_GATE_B_NPM_EXPECTED=v0.0.0  — force expected pin (compare against
#     live registry pin; set to a value that is not published to see exit 1).
#
# Usage (from repo root):
#   bash scripts/check-release-state.sh
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/release-changelog.sh
source "${SCRIPT_DIR}/lib/release-changelog.sh"

REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "$REPO_ROOT"

# Print the validated embedded dashboard frontend pin (empty when it is absent
# or not exactly 40 lowercase hex; scripts/read-frontend-pin.mjs decides).
_frontend_pin() {
  node scripts/read-frontend-pin.mjs .github/frontend-pin.sha 2>/dev/null || true
}

# Report-only: name when the frontend pin lags frontend main.
# smoke.yml does not check out the frontend (0492).
# Offline / ls-remote failure → skip with a warning (does not fail the gate).
# Reason this is non-failing: frontend main moving ahead is normal; a bump is a
# deliberate PR that refreshes the pin and the vendored CSP manifest together
# (docs/package-distribution.md, "Embedded dashboard pairing"). Detection
# without enforcement keeps the drift visible.
warn_stale_frontend_pins() {
  local frontend_main=""
  local ls_out=""
  if ! ls_out="$(git ls-remote https://github.com/Ryan-AI-Studios/ledgerful-frontend.git refs/heads/main 2>/dev/null)"; then
    echo "warn: git ls-remote failed for ledgerful-frontend; skipping pin drift checks (offline?)" >&2
    return 0
  fi
  frontend_main="$(printf '%s\n' "$ls_out" | awk '{print $1; exit}')"
  if [ -z "$frontend_main" ]; then
    echo "warn: could not resolve ledgerful-frontend main; skipping pin drift checks" >&2
    return 0
  fi

  local wf pin
  pin="$(_frontend_pin)"
  for wf in .github/workflows/ci.yml; do
    if ! grep -q 'uses: ./.github/workflows/embedded-dashboard.yml' "$wf"; then
      echo "warn: ${wf} does not call embedded-dashboard.yml (the pinned dashboard export)" >&2
    fi
  done
  if [ -z "$pin" ]; then
    echo "warn: no valid frontend pin in .github/frontend-pin.sha" >&2
    return 0
  fi
  if [ "$pin" != "$frontend_main" ]; then
    # Report-only — do not affect exit code.
    echo "warn: .github/frontend-pin.sha frontend ref: ${pin} is behind ledgerful-frontend main ${frontend_main} (detection-only; not failing — bump the pin and the vendored CSP manifest together, see docs/package-distribution.md)" >&2
  else
    echo "ok: .github/frontend-pin.sha frontend ref matches ledgerful-frontend main"
  fi
}

version="$(cargo_toml_version "Cargo.toml")"
echo "Cargo.toml version: ${version}"

# OpenAPI info.version must match Cargo package version (0162 Gate B).
# Fail closed if the artifact is missing or misaligned — catches main/out-of-band
# drift even without a cut-PR CI run.
if [ ! -f "docs/api/openapi.json" ]; then
  echo "error: docs/api/openapi.json not found — Gate B requires openapi info.version == Cargo ${version}" >&2
  exit 1
fi
openapi_ver="$(openapi_info_version "docs/api/openapi.json")"
if [ "$openapi_ver" != "$version" ]; then
  echo "error: docs/api/openapi.json info.version is '${openapi_ver}', expected Cargo.toml version '${version}'" >&2
  echo "error: openapi drift — run prepare-release-cut or rewrite_openapi_info_version (0162)" >&2
  exit 1
fi
echo "ok: openapi info.version == Cargo.toml ${version}"

if has_dated_changelog_section "$version" "CHANGELOG.md"; then
  tag="v${version}"
  remote="$(resolve_git_remote)"
  echo "CHANGELOG has dated section for ${version}; requiring remote tag ${tag} (remote: ${remote})"
  if remote_has_tag "$tag" "$remote"; then
    echo "ok: remote tag ${tag} exists"
  else
    echo "error: dated CHANGELOG section for ${version} exists but remote tag ${tag} is missing" >&2
    echo "error: this is a half-executed release state (bumped without tagging)" >&2
    echo "error: cut the tag or roll the version into the next release (see 0098-ReleaseCutAutomation)" >&2
    # Still emit pin warnings before failing (report-only; do not mask the exit).
    warn_stale_frontend_pins || true
    exit 1
  fi
else
  echo "ok: version ${version} has no dated closed CHANGELOG section (still under [Unreleased] or not closed)"
fi

warn_stale_frontend_pins || true

# Published npm engine pin vs newest remote tag (0101 Gate B / DoD-4).
# Resolves the *latest* dist-tag deliberately — assertion is about what users
# get today, not a specific version number.
#
# Three states (spec §3.6):
#   pin ≠ expected tag     → exit 1 (hard fail; this is the defect)
#   registry unreachable   → ::warning:: + continue exit 0 (unverified third state)
#   pin == expected tag    → ok
#
# WHY warn-not-fail on outage (do not "tighten" later): a check that goes red on
# someone else's outage gets disabled (0098 frontend-pin + 0103 precedent). An
# annotated ::warning:: on the run summary is distinguishable from a silent pass;
# a bare stderr warn: is not. Prefer a visible unverified state over a gate that
# operators learn to ignore or switch off.
assert_published_npm_engine_pin() {
  local expected="${LEDGERFUL_GATE_B_NPM_EXPECTED:-}"
  local remote
  local published=""
  local query_rc=0

  if [ -z "$expected" ]; then
    remote="$(resolve_git_remote)"
    if ! expected="$(newest_remote_v_tag "$remote")"; then
      echo "error: could not resolve newest remote vX.Y.Z tag for npm pin check" >&2
      return 1
    fi
  fi
  echo "npm Gate B: expecting published ledgerfulEngineTag == ${expected}"

  # Capture stdout only; failures (network, missing package) → unverified.
  # Short fetch timeout so an unreachable registry cannot hang the scheduled job
  # (default npm retries can take minutes against a black-hole host).
  set +e
  published="$(
    npm_config_fetch_retries=0 \
    npm_config_fetch_retry_mintimeout=1 \
    npm_config_fetch_retry_maxtimeout=1 \
    npm_config_fetch_timeout=5000 \
      npm view @ledgerful/mcp-server ledgerfulEngineTag 2>/dev/null
  )"
  query_rc=$?
  set -e
  published="$(printf '%s' "$published" | tr -d '\r' | head -n1 | sed -E 's/^[[:space:]]+//; s/[[:space:]]+$//')"

  if [ "$query_rc" -ne 0 ] || [ -z "$published" ]; then
    echo "::warning::Gate B could not verify npm ledgerfulEngineTag (registry unreachable or query failed); published pin unverified against ${expected}"
    return 0
  fi

  if [ "$published" != "$expected" ]; then
    echo "error: published @ledgerful/mcp-server ledgerfulEngineTag is '${published}', expected '${expected}' (newest release tag / override)" >&2
    echo "error: npm channel is stale — users install the wrong engine pin (0101)" >&2
    echo "error: republish @ledgerful/mcp-server with the current pin, or fix the pin and bump the wrapper version" >&2
    return 1
  fi
  echo "ok: published @ledgerful/mcp-server ledgerfulEngineTag == ${expected}"
  return 0
}

assert_published_npm_engine_pin

echo "check-release-state: ok"
exit 0
