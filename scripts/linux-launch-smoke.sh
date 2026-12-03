#!/usr/bin/env bash
# Launch smoke for the published Linux archive on the distro strata users
# actually run.
#
# Why this exists: the v0.2.19 linux-x86_64 archive requires GLIBC_2.43
# (readelf --version-info), so it launches on `ubuntu-latest` (which is new
# enough) but fails on Debian 12 (glibc 2.36) and Ubuntu 24.04 (2.39) with
#
#   libm.so.6: version `GLIBC_2.43' not found
#
# The release's own `verify-assets` job only ran `--version` on the runner, so
# the incompatibility shipped. See conductor/0546-StaticCrtWindowsRelease/
# evidence.gate-b-2026-12-03.md.
#
# Usage: linux-launch-smoke.sh <archive.tar.gz> [<archive.tar.gz.sha256>]
#
# Exits non-zero if any stratum cannot verify, launch, or first-init.
# Requires docker.
#
# Strata default to the LTS releases users run. Override with
# SMOKE_IMAGES="fedora:latest" to use the same script as a positive control
# (i.e. to prove the smoke itself can pass, not just fail).
#
# SMOKE_WORKDIR overrides the bind-mount source. The default (mktemp -d) is right
# for a native Linux runner, but Docker Desktop on WSL cannot bind /tmp, so a WSL
# witness run needs a Windows-visible directory (e.g. /mnt/c/...).
set -euo pipefail

archive="${1:?usage: linux-launch-smoke.sh <archive.tar.gz> [<checksum>]}"
checksum="${2:-}"

if [[ ! -f "$archive" ]]; then
  echo "error: no archive at ${archive}" >&2
  exit 1
fi

if [[ -n "$checksum" ]]; then
  if [[ ! -f "$checksum" ]]; then
    echo "error: no checksum file at ${checksum}" >&2
    exit 1
  fi
  # The published .sha256 names dist/<asset>.tar.gz; verify against our copy.
  expected="$(awk '{print $1}' "$checksum")"
  actual="$(sha256sum "$archive" | awk '{print $1}')"
  if [[ "$expected" != "$actual" ]]; then
    echo "error: checksum mismatch: published ${expected}, archive ${actual}" >&2
    exit 1
  fi
  echo "checksum ok: ${actual}"
fi

cleanup=0
if [[ -n "${SMOKE_WORKDIR:-}" ]]; then
  workdir="${SMOKE_WORKDIR}"
  mkdir -p "$workdir"
else
  workdir="$(mktemp -d)"
  cleanup=1
fi
trap '[[ "$cleanup" == 1 ]] && rm -rf "$workdir"' EXIT
cp "$archive" "${workdir}/archive.tar.gz"

# Docker Desktop on Windows resolves -v sources on the Windows side, so a WSL
# path like /mnt/c/... must become C:\... . On a native Linux runner wslpath is
# absent and the path is already correct.
mount_src="$workdir"
if command -v wslpath >/dev/null 2>&1; then
  converted="$(wslpath -w "$workdir" 2>/dev/null || true)"
  if [[ -n "$converted" ]]; then
    mount_src="$converted"
  fi
fi

read -r -a images <<< "${SMOKE_IMAGES:-debian:12 ubuntu:24.04}"

# The inner script runs inside each stratum. It is a heredoc rather than a
# `bash -c '...'` string so it can use quotes freely, and it detects the package
# manager so the same gate also works as a positive control on Fedora.
cat > "${workdir}/smoke-inside.sh" <<'EOS'
set -euo pipefail
if command -v apt-get >/dev/null 2>&1; then
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq >/dev/null 2>&1
  apt-get install -y -qq ca-certificates git >/dev/null 2>&1
elif command -v dnf >/dev/null 2>&1; then
  dnf -q -y install git >/dev/null 2>&1
elif command -v apk >/dev/null 2>&1; then
  apk add --no-cache git >/dev/null 2>&1
else
  echo "error: no known package manager in this stratum" >&2
  exit 1
fi

mkdir -p /tmp/x
tar -xzf /w/archive.tar.gz -C /tmp/x
bin="$(find /tmp/x -maxdepth 2 -type f -name ledgerful -print -quit)"
chmod +x "$bin"
# A failed --version must abort here, not fall through to a confusing
# empty "binary:" line.
version="$("$bin" --version)"
echo "glibc: $(ldd --version | head -1)"
echo "binary: ${version}"

rm -rf /tmp/r && mkdir -p /tmp/r && cd /tmp/r
git init -q
git config user.email ci@ledgerful.invalid
git config user.name ci
echo "fn main() {}" > m.rs
git add -A
git -c core.hooksPath=/dev/null commit -qm init
"$bin" init --force
test -d .ledgerful/state
echo "first init ok"
EOS

failed=0
for image in "${images[@]}"; do
  echo "::group::launch smoke on ${image}"
  if docker run --rm -v "${mount_src}:/w" -w /w "$image" bash /w/smoke-inside.sh; then
    echo "::endgroup::"
    echo "PASS ${image}"
  else
    echo "::endgroup::"
    echo "::error::launch smoke FAILED on ${image}"
    failed=1
  fi
done

if [[ "$failed" -ne 0 ]]; then
  echo "error: the Linux archive does not launch on at least one supported stratum" >&2
  exit 1
fi
echo "launch smoke passed on all supported strata"
