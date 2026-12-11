#!/usr/bin/env sh
set -eu

REPO="${LEDGERFUL_REPO:-Ryan-AI-Studios/Ledgerful}"
VERSION="${LEDGERFUL_VERSION:-latest}"
INSTALL_DIR="${LEDGERFUL_INSTALL_DIR:-$HOME/.local}"
NO_PATH_UPDATE="${LEDGERFUL_NO_PATH_UPDATE:-0}"
BUILD_FROM_SOURCE="${LEDGERFUL_BUILD_FROM_SOURCE:-0}"
FEATURES=""

if [ "${LEDGERFUL_DAEMON:-0}" = "1" ]; then
  FEATURES="--features daemon"
fi

step() {
  printf '==> %s\n' "$1"
}

has_cmd() {
  command -v "$1" >/dev/null 2>&1
}

download_release_file() {
  if has_cmd curl; then
    curl -fsSL "$1" -o "$2"
  else
    wget -q "$1" -O "$2"
  fi
}

resolve_release_tag() {
  if [ "$VERSION" = latest ]; then
    releases_url="https://github.com/$REPO/releases"
    if has_cmd curl; then
      headers="$(curl -fsSI "$releases_url/latest")" || return 1
    else
      # A stopped redirect intentionally yields a nonzero wget exit.
      headers="$(wget --spider --server-response --max-redirect=0 "$releases_url/latest" 2>&1)" || :
    fi
    location="$(printf '%s\n' "$headers" | awk '
      tolower($1) ~ /^http\// { status = $2 }
      tolower($1) == "location:" { sub(/\r$/, "", $2); location = $2; count++ }
      END { if (status == 302 && count == 1) print location }
    ')"
    case "$location" in
      "$releases_url/tag/"*) VERSION="${location#"$releases_url/tag/"}" ;;
      *) return 1 ;;
    esac
  fi
  case "$VERSION" in *[!A-Za-z0-9.+-]*) return 1 ;; esac
  printf '%s\n' "$VERSION" | grep -Exq 'v[0-9]+\.[0-9]+\.[0-9]+(-[A-Za-z0-9.-]+)?(\+[A-Za-z0-9.-]+)?'
}

check_cosign_version() {
  version_output="$("$1" version)" || return 1
  printf '%s\n' "$version_output" | awk '
    /^GitVersion:/ {
      count++
      version = $0
      sub(/^GitVersion:[[:blank:]]+v/, "", version)
      sub(/[[:space:]]+$/, "", version)
      if (version !~ /^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(\+[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*)?$/) next
      sub(/\+.*/, "", version)
      split(version, parts, ".")
      supported = parts[1] > 3 || (parts[1] == 3 && (parts[2] > 1 || (parts[2] == 1 && parts[3] >= 3)))
    }
    END { exit !(count == 1 && supported) }
  '
}

install_from_release() (
  if [ "$REPO" != "Ryan-AI-Studios/Ledgerful" ]; then
    printf '%s\n' 'Direct archive verification is available for Ryan-AI-Studios/Ledgerful releases.' >&2
    exit 1
  fi
  cosign_path="$(command -v cosign)" || cosign_path=""
  case "$cosign_path" in /*) ;; *) cosign_path="" ;; esac
  if [ ! -f "$cosign_path" ] || [ ! -x "$cosign_path" ] || ! check_cosign_version "$cosign_path"; then
    printf '%s\n' 'Direct Ledgerful archives require stable Cosign v3.1.3 or newer on PATH. Install it through a trusted package manager or follow https://docs.sigstore.dev/cosign/system_config/installation/, then rerun.' >&2
    exit 1
  fi
  if ! has_cmd curl && ! has_cmd wget; then
    printf '%s\n' 'Direct Ledgerful archives require curl or wget.' >&2
    exit 1
  fi
  os="$(uname -s)"
  arch="$(uname -m)"

  case "$os:$arch" in
    Linux:x86_64) asset="ledgerful-x86_64-unknown-linux-gnu.tar.gz" ;;
    Darwin:x86_64) asset="ledgerful-x86_64-apple-darwin.tar.gz" ;;
    Darwin:arm64) asset="ledgerful-aarch64-apple-darwin.tar.gz" ;;
    *) printf '%s\n' 'No direct Ledgerful archive is available for this platform.' >&2; exit 1 ;;
  esac

  if ! resolve_release_tag; then
    printf '%s\n' 'Could not resolve a Ledgerful release tag. Retry or use LEDGERFUL_VERSION=vX.Y.Z.' >&2
    exit 1
  fi

  url="https://github.com/$REPO/releases/download/$VERSION/$asset"
  signer="https://github.com/Ryan-AI-Studios/Ledgerful/.github/workflows/release.yml@refs/tags/$VERSION"
  tmp_dir="$(umask 077; mktemp -d)" || exit 1
  trap 'rm -rf "$tmp_dir"' 0
  trap 'exit 1' HUP INT TERM
  archive="$tmp_dir/$asset"
  bundle="$archive.bundle"

  step "Downloading $url"
  if ! download_release_file "$url" "$archive" || ! download_release_file "$url.bundle" "$bundle"; then
    printf '%s\n' "Could not download the archive and verification bundle for $VERSION ($asset)." >&2
    exit 1
  fi
  if ! "$cosign_path" verify-blob --bundle "$bundle" --certificate-identity "$signer" \
    --certificate-oidc-issuer 'https://token.actions.githubusercontent.com' "$archive"; then
    printf '%s\n' "Ledgerful signature verification failed for $VERSION ($asset)." >&2
    exit 1
  fi

  parent="${asset%.tar.gz}"
  member="$parent/ledgerful"
  # Read listings first so a failed tar command cannot masquerade as a partial listing.
  tar -tzf "$archive" > "$tmp_dir/members" || exit 1
  tar -tvzf "$archive" > "$tmp_dir/types" || exit 1
  if ! awk -v member="$member" -v parent="$parent" '
    $0 == member { files++ }
    $0 == parent || $0 == parent "/" { parents++ }
    END { exit !(files == 1 && parents == 1) }
  ' "$tmp_dir/members" || ! awk -v member="$member" -v parent="$parent" '
    substr($0, 1, 1) == "-" && $NF == member { files++ }
    substr($0, 1, 1) == "d" && ($NF == parent || $NF == parent "/") { parents++ }
    END { exit !(files == 1 && parents == 1) }
  ' "$tmp_dir/types"; then
    printf '%s\n' "Verified release archive did not contain one regular $member under its real directory." >&2
    exit 1
  fi
  # Stream only the verified executable. No archive-supplied path is created.
  bin_path="$tmp_dir/ledgerful"
  tar -xOzf "$archive" -- "$member" > "$bin_path" || exit 1
  [ -s "$bin_path" ] || exit 1

  mkdir -p "$INSTALL_DIR/bin" || exit 1
  for name in ledgerful ldg; do
    cp "$bin_path" "$INSTALL_DIR/bin/$name" || exit 1
    chmod +x "$INSTALL_DIR/bin/$name" || exit 1
  done
)

install_from_cargo() {
  echo "Source build does not embed the dashboard. ledgerful web needs --spa-dir, or use a GitHub release asset."
  if ! has_cmd cargo; then
    echo "Rust cargo was not found. Install Rust from https://rustup.rs or publish a Ledgerful release asset, then rerun this installer." >&2
    exit 1
  fi

  if [ -f Cargo.toml ] && grep -q 'name = "ledgerful"' Cargo.toml; then
    step "Installing Ledgerful from the current checkout"
    # shellcheck disable=SC2086
    cargo install --path . --locked --root "$INSTALL_DIR" $FEATURES
  else
    step "Installing Ledgerful from https://github.com/$REPO"
    # shellcheck disable=SC2086
    cargo install ledgerful --git "https://github.com/$REPO" --branch main --locked --root "$INSTALL_DIR" $FEATURES
  fi
}

install_default_config() {
  config_dir="$HOME/.ledgerful"
  default_config="$config_dir/default-config.toml"

  mkdir -p "$config_dir"

  if [ -f "$default_config" ]; then
    step "Default init config already exists at $default_config"
    return
  fi

  if [ -f ".ledgerful/config.toml" ]; then
    cp ".ledgerful/config.toml" "$default_config"
    step "Seeded default init config from current checkout: $default_config"
    return
  fi

  if [ -f "docs/examples/config.toml" ]; then
    cp "docs/examples/config.toml" "$default_config"
    step "Seeded default init config from docs example: $default_config"
    return
  fi

  cat > "$default_config" <<'EOF'
[core]
strict = false
auto_fix = false

[watch]
debounce_ms = 1000
ignore_patterns = ["target/**", ".git/**", "node_modules/**", ".ledgerful", ".ledgerful/**"]

[temporal]
max_commits = 1000
max_files_per_commit = 50
coupling_threshold = 0.75
min_shared_commits = 3
min_revisions = 5
decay_half_life = 100

[hotspots]
max_commits = 500
limit = 10

# [verify]
# default_timeout_secs = 300
# Steps to run when `ledgerful verify` is invoked without -c.
# Each step has a description, command, and optional timeout_secs (defaults to 300).
# [[verify.steps]]
# description = "Run project tests"
# command = "cargo test -j 1 -- --test-threads=1"
# timeout_secs = 300
# [[verify.steps]]
# description = "Check formatting"
# command = "cargo fmt --check"

[gemini]
# Prefer GEMINI_API_KEY in the environment or local .env.
# api_key = "..."
# Optional override for every ask mode:
# model = "gemini-3.1-pro"
fast_model = "gemini-3.1-flash-lite"
deep_model = "gemini-3.1-pro"
timeout_secs = 120
context_window = 128000
EOF

  step "Seeded starter default init config: $default_config"
}

if [ "$BUILD_FROM_SOURCE" = "1" ]; then
  install_from_cargo
else
  install_from_release
fi

install_default_config

if [ "$NO_PATH_UPDATE" != "1" ]; then
  case ":$PATH:" in
    *":$INSTALL_DIR/bin:"*) ;;
    *)
      shell_rc=""
      if [ -n "${SHELL:-}" ]; then
        case "$SHELL" in
          */zsh) shell_rc="$HOME/.zshrc" ;;
          */bash) shell_rc="$HOME/.bashrc" ;;
        esac
      fi
      if [ -n "$shell_rc" ]; then
        touch "$shell_rc"
        if ! grep -q "$INSTALL_DIR/bin" "$shell_rc"; then
          printf '\nexport PATH="$PATH:%s/bin"\n' "$INSTALL_DIR" >> "$shell_rc"
          step "Added $INSTALL_DIR/bin to $shell_rc. Open a new terminal for other sessions."
        fi
      else
        step "Add $INSTALL_DIR/bin to PATH for future shells."
      fi
      export PATH="$PATH:$INSTALL_DIR/bin"
      ;;
  esac
fi

step "Verifying installation"
for name in ledgerful ledgerful ldg; do
  "$INSTALL_DIR/bin/$name" --version | sed -n '1p'
done

printf '\nLedgerful installed. AI agents can now run: ledgerful doctor\n'
printf 'Default init config: %s\n' "$HOME/.ledgerful/default-config.toml"
