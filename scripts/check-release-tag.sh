#!/usr/bin/env bash
# Gate A — release preflight for a tag cut.
#
# Usage (from repo root):
#   bash scripts/check-release-tag.sh v0.2.3
#
# Asserts against the working tree:
#   (a) Cargo.toml version == tag without leading v
#   (b) CHANGELOG.md has a dated ## [version] - YYYY-MM-DD section
#   (b2) that dated section has a non-empty body (not heading-only / empty)
#   (c) mcp-server/package.json ledgerfulEngineTag == tag
#   (d) docs/api/openapi.json info.version == tag without leading v (0162)
#   (e) the tagged commit IS the release-cut commit — no commits may sit
#       between the commit that set Cargo.toml to this version and the tag.
#       A tag placed later ships code the dated changelog section never
#       described (v0.2.19: four merges past the cut, #707 unmentioned).
#
# Does NOT require non-empty [Unreleased] — at tag time empty Unreleased is
# healthy (0101 §2.6a). Use scripts/changelog-unreleased.sh before the cut.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/release-changelog.sh
source "${SCRIPT_DIR}/lib/release-changelog.sh"

REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "$REPO_ROOT"

if [ "$#" -ne 1 ] || [ -z "${1:-}" ]; then
  echo "usage: $0 <tag>" >&2
  echo "  example: $0 v0.2.3" >&2
  exit 2
fi

tag="$1"
# Strip optional leading v for the Cargo/CHANGELOG version form.
if [[ "$tag" == v* ]]; then
  version="${tag#v}"
else
  echo "error: tag must start with 'v' (got '${tag}')" >&2
  exit 1
fi

if [ -z "$version" ]; then
  echo "error: empty version after stripping 'v' from '${tag}'" >&2
  exit 1
fi

echo "check-release-tag: tag=${tag} version=${version}"

# (a) Cargo.toml version
cargo_ver="$(cargo_toml_version "Cargo.toml")"
if [ "$cargo_ver" != "$version" ]; then
  echo "error: Cargo.toml version is '${cargo_ver}', expected '${version}' (tag ${tag})" >&2
  exit 1
fi
echo "ok: Cargo.toml version == ${version}"

# (b) dated CHANGELOG section (shared parser with Gate B)
if ! has_dated_changelog_section "$version" "CHANGELOG.md"; then
  echo "error: CHANGELOG.md has no dated section '## [${version}] - YYYY-MM-DD' for tag ${tag}" >&2
  exit 1
fi
echo "ok: CHANGELOG has dated section for ${version}"

# (b2) dated section body must be non-empty (0101 tag-time half of §2.6a)
if ! changelog_section_has_content "$version" "CHANGELOG.md"; then
  echo "error: CHANGELOG dated section for ${version} has an empty body (no bullets/items)" >&2
  echo "error: Gate A requires real release notes under '## [${version}] - …', not a bare heading" >&2
  exit 1
fi
echo "ok: CHANGELOG dated section for ${version} has content"

# (c) MCP engine pin
mcp_tag="$(mcp_engine_tag "mcp-server/package.json")"
if [ "$mcp_tag" != "$tag" ]; then
  echo "error: mcp-server/package.json ledgerfulEngineTag is '${mcp_tag}', expected '${tag}'" >&2
  exit 1
fi
echo "ok: ledgerfulEngineTag == ${tag}"

# (d) OpenAPI info.version (0162 — fail closed if missing)
if [ ! -f "docs/api/openapi.json" ]; then
  echo "error: docs/api/openapi.json not found — Gate A requires openapi info.version == ${version}" >&2
  exit 1
fi
openapi_ver="$(openapi_info_version "docs/api/openapi.json")"
if [ "$openapi_ver" != "$version" ]; then
  echo "error: docs/api/openapi.json info.version is '${openapi_ver}', expected '${version}' (tag ${tag})" >&2
  exit 1
fi
echo "ok: openapi info.version == ${version}"

# (e) Tag placement — the tag must ship exactly what the cut shipped.
# Gate A used to accept a tag anywhere on main as long as the tree said the
# right version, so v0.2.19 shipped four merges that its changelog section
# never described. The cut commit is the one that set this version in
# Cargo.toml; comparing trees (not SHAs) keeps this correct for both squash
# and merge-commit cuts while still catching anything merged afterwards.
cut_sha="$(git log -1 --format=%H -G"^version = \"${version}\"\$" -- Cargo.toml 2>/dev/null || true)"
if [ -z "$cut_sha" ]; then
  echo "error: cannot locate the commit that set Cargo.toml version ${version}." >&2
  echo "error: Gate A needs history; in CI use actions/checkout with fetch-depth: 0" >&2
  exit 1
fi
head_sha="$(git rev-parse HEAD)"
if ! git diff --quiet "${cut_sha}" "${head_sha}" --; then
  echo "error: tag ${tag} does not ship the release-cut tree." >&2
  echo "  cut commit: ${cut_sha:0:12} $(git log -1 --format=%s "$cut_sha")" >&2
  echo "  tagged:     ${head_sha:0:12} $(git log -1 --format=%s "$head_sha")" >&2
  echo "  commits between the cut and the tag (must be none):" >&2
  git log --oneline "${cut_sha}..${head_sha}" >&2
  echo "  files that differ:" >&2
  git diff --stat "${cut_sha}" "${head_sha}" -- >&2
  echo "error: retag at the cut commit, or re-cut so the notes cover what the tag ships." >&2
  exit 1
fi
echo "ok: tag ships the release-cut tree (${cut_sha:0:12})"

echo "check-release-tag: ok"
exit 0
