# Installing Ledgerful

Ledgerful is meant to be available as a normal CLI command, similar to `gh`.
The backward-compatible `ledgerful` command remains supported, and installs also provide `ledgerful` and `ldg`.
Once installed, AI agents and developers can run:

```bash
ledgerful doctor
ledgerful scan
ledgerful impact
ledgerful verify
```

## One-Line Install

Direct archive installs require stable Cosign v3.1.3 or newer on `PATH`. Install it through a trusted
package manager or follow the [Sigstore installation guide](https://docs.sigstore.dev/cosign/system_config/installation/).

Windows PowerShell:

```powershell
iwr https://raw.githubusercontent.com/Ryan-AI-Studios/Ledgerful/main/install/install.ps1 -UseB | iex
```

macOS or Linux:

```bash
curl -fsSL https://raw.githubusercontent.com/Ryan-AI-Studios/Ledgerful/main/install/install.sh | sh
```

The Linux program is for x86_64 and needs glibc 2.34 or newer (read from v0.2.26), as in Ubuntu 22.04,
Debian 12 or RHEL 9. On an older system, build from source.

The installer resolves a release tag, downloads the archive and its Sigstore bundle,
and verifies the tagged Ledgerful release workflow before extracting. Missing assets,
missing Cosign, or a signature error stop installation. To build from source explicitly,
use the following command. A source build does not embed the dashboard.

```bash
cargo install --git https://github.com/Ryan-AI-Studios/Ledgerful --branch main --locked --bin ledgerful
```

GitHub release binaries are built with `--all-features`, which includes `embed-spa`. A checkout that already ran `npm run build` in `ledgerful-frontend` can embed the dashboard with `cargo install --path . --locked --features embed-spa`.

## Package managers

### cargo-binstall (live when release assets match)

Ledgerful ships `[package.metadata.binstall]` in `Cargo.toml` mapping to the same GitHub release archives as the one-line installer. This installs a **prebuilt** binary (no full workspace compile) and does **not** require a crates.io publish:

```bash
cargo binstall --git https://github.com/Ryan-AI-Studios/Ledgerful
```

Requires [`cargo-binstall`](https://github.com/cargo-bins/cargo-binstall) on the machine. If no matching prebuilt asset exists, binstall can fall back to compiling from source (quick-install mirrors are disabled in metadata). That compile uses default features and does not embed the dashboard.

### Homebrew

```bash
brew install Ryan-AI-Studios/tap/ledgerful
```

### Scoop

```powershell
scoop bucket add ledgerful https://github.com/Ryan-AI-Studios/scoop-bucket
scoop install ledgerful
```

### winget

Package accepted on winget (2026-07-30); <!-- lf-floor:I-57 -->community index is live at **0.2.27** (`microsoft/winget-pkgs` `manifests/l/Ledgerful/Ledgerful`, checked 2026-12-31). GitHub Release **v0.2.28** is published; do not claim winget 0.2.28 until that directory exists. Open version PR #523447.<!-- /lf-floor:I-57 --> History: 0.2.12 was [#430322](https://github.com/microsoft/winget-pkgs/pull/430322) merged 2026-09-06.

```powershell
winget install Ledgerful.Ledgerful
```

The 0.2.17, 0.2.18 and 0.2.19 WinGet manifests declared `Microsoft.VCRedist.2015+.x64` as a dependency. The [0.2.21 WinGet manifest](https://github.com/microsoft/winget-pkgs/pull/503659) lists zero package dependencies.

The community index can lag a merge by minutes–hours. History: 0.2.11 was [#423248](https://github.com/microsoft/winget-pkgs/pull/423248) merged 2026-08-26; leftover PRs [#415913](https://github.com/microsoft/winget-pkgs/pull/415913) (0.2.8, merged) and [#416853](https://github.com/microsoft/winget-pkgs/pull/416853) (0.2.9, closed-superseded) are not current lag of Latest. Architecture and secrets: [package-distribution.md](package-distribution.md).

### macOS Gatekeeper / quarantine (interim)

Release macOS binaries are **not** currently Apple-codesigned or notarized. A plain Homebrew *formula* install usually avoids browser quarantine, but if Gatekeeper reports "developer cannot be verified" on first run of a downloaded binary:

```bash
xattr -d com.apple.quarantine "$(which ledgerful)"
```

The durable fix is codesign + notarize in the release pipeline; the `xattr` path is an interim workaround only.

## Fleet / hooks upgrade (existing Ledgerful installs)

Release installs can refresh PATH with `ledgerful update --binary` (GitHub Latest
archive). Engine checkouts may still cargo-install this tree. Channel upgrades
stay on the same channel you installed.

After upgrading the `ledgerful` binary on PATH, existing repos that already call
`ledgerful verify --scope fast` from pre-push get **quiet success**, a
**structured fail block**, and **formatter path lists** with no shell rewrite
(binary-first). When product hook *templates* themselves need a stamp refresh:

```powershell
# 1. PATH upgrade alone → quieter hooks + better fail UX (no repo changes)
# 2. Detect stamp drift (Warn finding `hook-template-stale`; never blocks publish)
ledgerful doctor

# 3. Optional one-shot refresh of known Ledgerful marker-bounded blocks only
ledgerful doctor --apply-hook-refresh --dry-run
ledgerful doctor --apply-hook-refresh

# Same product-refresh also runs after legacy repair:
ledgerful update --repair-hooks --dry-run
```

Notes:

- Default `doctor` never writes. Apply requires `--apply-hook-refresh`.
- `doctor --apply-hook-refresh --dry-run` is an isolated no-write preview (path + block id; no health catalog; no `.ledgerful` create). `--json --dry-run` emits `kind: hookRefreshPreview`.
- `doctor --json --apply-hook-refresh` without `--dry-run` is rejected (write-path apply is human-only).
- Husky / lefthook / pre-commit managed hooks are **refused** — paste the
  product snippet from init templates / this section; do not rewrite manager files.
- Customised marker blocks that no longer match a known product body are
  **skipped** (unknown), never partial-rewritten.
- Second apply is a no-op (“already current”).
- All blocks are POSIX shell. `doctor` does not report a `ledger-gate:v2`,
  `verify-gate:v3`, `intent-gate:v2` or `post-commit-gate:v2` block in a hook
  whose first line names bash, because it works there. A refresh still replaces it.
- `ledgerful init` does not add a block to a hook that is not a sh, bash, dash or
  zsh script, or that cannot be read as text. It prints the block in a warning.
  A hook without a first line that starts with `#!` gets the block, as Git runs
  it with sh.
- Merge commits need a `post-merge` hook. Where Ledgerful's post-commit block is
  installed and no post-merge block is, the refresh adds one
  (`post-merge:post-merge-gate (missing)`). A hook of your own is kept and the
  block is inserted after its shebang line. A file that is not a sh, bash, dash
  or zsh script, sets `PATH`, is a polyglot, a symbolic link or not text is left
  alone and the snippet is printed.
- Under a hook manager, add this command at its `post-merge` stage (husky:
  `.husky/post-merge`):
  `LEDGERFUL_POST_MERGE="post-merge:${1:-0}" ledgerful internal hook-post-commit`
- If a **local** pre-push prefix runs `scripts/check-coordination-paths.mjs`
  (or a similar operator check), that prefix **must not** `exit 0` before
  `# ledgerful-ledger-gate` / `# ledgerful-verify-gate`. An early `exit 0`
  skips the product stamps. `doctor --apply-hook-refresh` remains the
  vehicle for refreshing **marker-bounded product blocks only** — it does
  not delete an untracked operator prefix. Edit the local hook yourself if
  it still exits early.

## Upgrading from pre-rename installs

If a repository still has residue from the pre-rename product name, run this sequence:

```powershell
# 1. Any repo-scoped command renames `.changeguard/` → `.ledgerful/` when only the
#    legacy directory exists, and on that successful rename ensures `.ledgerful/` is
#    listed in `.gitignore` (the legacy gitignore line is left in place).
ledgerful doctor

# 2. Repair installed git hooks (markers + invocations). Discoverability surface is this flag —
#    do not confuse with `ledgerful ledger hook-repair` (sidecar transaction repair).
ledgerful update --repair-hooks

# 3. Re-check. Doctor is silent only when the repo is fully clean.
#    Unknown or stale keys in `.ledgerful/config.toml` remain as WARNING until you
#    edit that file yourself (config is never auto-rewritten). That edit is part of
#    finishing migration when those warnings appear — not a hidden extra step.
ledgerful doctor
```

Steps 1–2 auto-fix state rename (when safe), gitignore for `.ledgerful/` (on rename), and
hooks. Step 3 reports what is left; residual config warnings need an explicit config edit.

Notes:

- Legacy state directories that still exist **alongside** `.ledgerful/` are reported but never
  auto-merged or deleted (two provenance chains). Remove manually only after you confirm the
  active ledger is correct.
- Hook discovery honours `core.hooksPath` and linked worktrees; hooks outside the repository are
  reported and never rewritten. Husky / lefthook / pre-commit managed hooks are refused.
- `update --repair-hooks` de-duplicates dual-brand gates (legacy
  pre-rename hook-gate markers beside current `ledgerful-*`
  blocks), including commit-msg intent and post-commit. `init`
  treats a living legacy gate marker as already installed and
  does not append a second pair.
- Stale or unknown config keys load with defaults and surface as doctor WARNINGs — they are never
  a hard parse failure and are never auto-rewritten (`deny_unknown_fields` is intentionally not
  used). Edit `.ledgerful/config.toml` (or re-init carefully) to clear them.

## Requirements

For release binaries:

- `git` should be installed for normal Ledgerful operation.
- `gemini` is optional and only needed for `ledgerful ask`.

For explicit source builds:

- Rust/Cargo must be installed from <https://rustup.rs>.

## Install Location

Windows default:

```text
%USERPROFILE%\.ledgerful\bin
```

macOS/Linux default:

```text
~/.local/bin
```

The installer updates the user PATH when possible. Open a new terminal after installation if `ledgerful` is not immediately found.

## PATH / version FAQ (multiple install channels)

Ledgerful can land in more than one directory depending on how you install it (one-line installer, Homebrew, Scoop, `cargo install` / `cargo binstall`). When several copies exist, `PATH` order picks a winner — often a **stale shim** older than the release you just installed.

### Diagnose which binary runs

Check the resolved version first:

```bash
ledgerful --version
```

Then list every `ledgerful` on `PATH`:

**macOS / Linux:**

```bash
which -a ledgerful
type -a ledgerful
```

**Windows (PowerShell / cmd):**

```powershell
Get-Command ledgerful -All
where.exe ledgerful
```

Typical install directories (examples, not exhaustive):

| Channel | Common install location |
|---|---|
| One-line installer | `~/.local/bin` (Unix) · `%USERPROFILE%\.ledgerful\bin` (Windows) |
| Homebrew | Homebrew's `bin` (e.g. `/opt/homebrew/bin`, `/usr/local/bin`) |
| Scoop | Scoop's `shims` directory |
| Cargo / cargo-binstall | `~/.cargo/bin` |

### Fix stale or shadowed installs

1. **Prefer a single install channel.** Pick one (Homebrew, Scoop, installer, or cargo) and stick with it.
2. **Remove or rename the rest** so only one `ledgerful` remains on `PATH` (delete/rename the older binary, or uninstall the unused channel).
3. **Open a new shell** after any PATH change — existing terminals keep the old lookup cache.
4. Re-check with `ledgerful --version` and the diagnose commands above until the version and path match the channel you intended.

## Verifying your install

After installation, verify it works and the telemetry identifies your platform correctly:

**Windows**:
```powershell
> ledgerful --version
ledgerful <version>

> ledgerful doctor
Ledgerful Doctor - Environment Health Check
==================================================
Environment:         Windows
Active Shell:        Powershell
LEDGERFUL_PLATFORM: os=windows, arch=x86_64, family=windows, target_triple=x86_64-pc-windows-msvc
...
```

**macOS**:
```bash
$ ledgerful --version
ledgerful <version>

$ ledgerful doctor
Ledgerful Doctor - Environment Health Check
==================================================
Environment:         MacOS
Active Shell:        Zsh
LEDGERFUL_PLATFORM: os=macos, arch=aarch64, family=unix, target_triple=aarch64-apple-darwin
...
```

**Linux**:
```bash
$ ledgerful --version
ledgerful <version>

$ ledgerful doctor
Ledgerful Doctor - Environment Health Check
==================================================
Environment:         Linux
Active Shell:        Bash
LEDGERFUL_PLATFORM: os=linux, arch=x86_64, family=unix, target_triple=x86_64-unknown-linux-gnu
...
```

## Options

Windows:

```powershell
.\install\install.ps1 -BuildFromSource
.\install\install.ps1 -InstallDir "$HOME\.local"
.\install\install.ps1 -Daemon
.\install\install.ps1 -NoPathUpdate
```

macOS/Linux:

```bash
LEDGERFUL_BUILD_FROM_SOURCE=1 ./install/install.sh
LEDGERFUL_INSTALL_DIR="$HOME/.ledgerful" ./install/install.sh
LEDGERFUL_DAEMON=1 ./install/install.sh
LEDGERFUL_NO_PATH_UPDATE=1 ./install/install.sh
```

## Agent Bootstrap

If an AI agent is asked to use Ledgerful in a repository, it should:

1. Check availability:

   ```bash
   ledgerful doctor
   ```

2. If unavailable and installation is allowed, run the platform installer above.
3. Re-run:

   ```bash
   ledgerful doctor
   ```

4. Initialize the repository only when the user wants Ledgerful state in that repo:

   ```bash
   ledgerful init
   ```

   Bare `init` stays product-default-off (coverage, bridge, nightly, SCIP).
   Pass `--operator-pack` to fill coverage/bridge and install nightly if
   missing. `--force` skips adding `.ledgerful/` to `.gitignore`; it does
   not overwrite an existing config.

5. Run the normal workflow:

   ```bash
   ledgerful scan
   ledgerful impact
   ledgerful verify
   ```

## Models on this machine

A new project names no model server. One file per machine,
`machine.toml` in the user config directory (`~/.ledgerful`, or
`LEDGERFUL_CONFIG_HOME`), says for every project on the machine whether models
are used, apart for answers (`ask`) and for embeddings (semantic search). Write
it with `ledgerful config models`; without options that command shows the choice
in effect.

No model:

```bash
ledgerful config models --answers off --embeddings off
```

A local server (use your own address and model name):

```bash
ledgerful config models --answers local --url http://127.0.0.1:9000 --model my-model
ledgerful config models --embeddings local --url http://127.0.0.1:9000 --model my-model
```

Cloud answers (the key stays in the environment or in `.env`; cloud embeddings
are not implemented):

```bash
ledgerful config models --answers cloud --provider openrouter
```

The file the second example writes:

```toml
[answers]
use = "local"            # off | local | cloud
url = "http://127.0.0.1:9000"
model = "my-model"

[embeddings]
use = "local"            # off | local
url = "http://127.0.0.1:9000"
model = "my-model"
```

- A side without a section is left to the project config and the environment.
- `off`: that side has no model URL and no model name, whatever the environment
  or a project names.
- `off` and `local` also forbid cloud answers, apart from a cloud backup you
  set (below). A cloud `--backend` on the `ask`
  command line lifts that for one command. `LEDGERFUL_NO_NETWORK` and
  `LEDGERFUL_CLOUD_POLICY=forbidden` stay above it.
- `cloud` uses the one provider named; the others are not tried, unless the
  `ask` command line names one with `--backend`. `gemini`, `openrouter` and
  `ollama_cloud` are accepted.
- `local` means the address you give. If that is another computer, code is sent
  there.
- The model URL and model name variables fill values inside a mode, above the
  file. No variable changes the mode.
- With answers chosen, a project's `[ask.providers]` list is not used. With
  either side chosen, no rerank model is used.
- A file that is empty, invalid, unreadable, a link or inside a repository turns both
  sides off; `ledgerful config verify` and `ledgerful doctor` say so.
- `watch`, the daemon, MCP and the web server take a change after a restart.

### A default and a backup

Answers can have a second model, the other kind of the first: local with a cloud
backup, or cloud with a local backup. Choosing a backup is your permission to
use it.

Local first, then the cloud:

```bash
ledgerful config models --answers local --url http://127.0.0.1:9000 --model my-model --backup cloud --backup-provider openrouter
```

The cloud first, then your own server:

```bash
ledgerful config models --answers cloud --provider openrouter --backup local --backup-url http://127.0.0.1:9000 --backup-model my-model
```

The second writes:

```toml
[answers]
use = "cloud"
provider = "openrouter"

[answers.backup]
use = "local"
url = "http://127.0.0.1:9000"
model = "my-model"
```

- The backup is asked only when the default did not answer: it is not reachable,
  timed out, broke off its reply or sent one that is not JSON, replied HTTP 408,
  409, 429 or 5xx, has a missing or refused key, or has no credit (401, 402,
  403). An error object with one of these codes counts as well when the reply
  itself is HTTP 200. An answer, however poor or odd, any other error and an
  address refused by the origin rules do not switch.
- A line on stderr names the reason and the backup before it is asked, and the
  `ask` trailer names the model that answered.
- The backup has its own time limit.
- `--backend` means that one model and no other. `LEDGERFUL_NO_NETWORK` stops
  both. Where the cloud is forbidden (`LEDGERFUL_CLOUD_POLICY=forbidden`, as for
  MCP), only the local part is asked.
- If both fail, the error gives both reasons, and `ask` shows the retrieved
  context.
- `--backup none` removes it. Changing `--answers` removes a backup that no
  longer fits.
- Embeddings have no backup: vectors made by two models cannot be compared, and
  cloud embeddings do not exist.
- A local backup is not used to draft commit messages.
- `ledgerful config verify` and `ledgerful doctor` report a cloud part without a
  key. An older Ledgerful refuses a file with a backup and turns both sides off.

Order for a model value: command line, environment, machine file, project
config. A new project config names no server. `ledgerful doctor` names the
model lines that an earlier `init` wrote into a project config.

The machine file is refused when it is inside the repository you are working in.
In a home directory under Git this counts for every folder in it that is no
repository of its own; `LEDGERFUL_CONFIG_HOME` moves the config directory.

Without the file, a local model that does not answer, fails or is refused stops
the request: nothing is sent to a cloud provider. When a cloud provider is
configured, the error names the two ways to allow it:

```bash
ledgerful config models --answers cloud --provider openrouter   # this computer
ledgerful ask --backend open-router "your question"             # one question
```

It also names the command that keeps the local model first and allows the cloud
as a backup (see "A default and a backup").

A cloud `--backend` goes straight to the named provider and does not ask the
local server first. A key in the environment or a config file is not a choice,
and neither is a project's `[ask.providers]` list: with a local model
configured, its cloud entries are not used. Without a local model, a configured
cloud provider answers as before; with a list, only the services it names are
asked, in its order.

One thing comes before any failure: for `ask` without `--backend`, a Gemini key
is used ahead of a local model unless the project sets `prefer_local = true`.
Choose `off` or `local` if nothing should go to a cloud provider on its own.

## Default Init Template

The installers seed a user-level default config template at:

```text
~/.ledgerful/default-config.toml
```

When `ledgerful init` creates a new repository config, it uses that template if
present. Set `LEDGERFUL_DEFAULT_CONFIG` to point at another template for
one-off initialization.

Template precedence is the explicit environment path, then the user-level
template, then the built-in template. Doctor inspects only the source the runtime
selects (an existing project config first, then the template in that order) for
plaintext provider keys, and never opens an inactive template. A missing
override falls back to the built-in template and does not search the home
template. Init parses the selected TOML before
publication and omits secret-bearing assignments and credentialed connection
URLs. A malformed custom template fails closed and does not create a partial
repo config. Existing repo configs are never replaced.

The effective `watch.ignore_patterns` always gains Ledgerful's own state
entries — the state directory and its contents plus the retired legacy state
pair — whichever source selected the config (project config, the
`LEDGERFUL_DEFAULT_CONFIG` template, the user-level template, or the built-in
default). A custom list keeps every entry it had; the floor only appends
entries that are missing and never rewrites a file. `ledgerful init` output is
unchanged by this invariant. `ledgerful config view` prints the resolved,
effective configuration rather than the file text; `ledgerful config set` still
edits the file only. It takes `key=value` as one argument or the key and the
value as two (`ledgerful config set gate.mode enforce`).

`verify.allowed_commands` adds to the built-in programs. When a step is refused,
the message gives the `config set` command that allows the program and keeps
your own entries.

`LEDGERFUL_STATE_DIR` is not folded into that floor. A state directory placed
inside the work tree under a non-conventional name must be moved outside the
work tree, or covered by `.gitignore`. If it is listed in
`watch.ignore_patterns`, list **the exact state directory only** (`<sd>` and
`<sd>/**`) — never a parent or any broader prefix — because tracked changes
that match are suppressed too.

Store credentials in the process environment or in a `.env` file at the
repository root. Ledgerful reads that file only when it is a regular file that
git ignores and does not track, and from it reads only provider API keys:
`GEMINI_API_KEY`, `OPENROUTER_API_KEY`, `OLLAMA_CLOUD_API_KEY` and the legacy
`OLLAMA_API_KEY`. Every other name in it is ignored. A `.env` in a subdirectory,
a tracked or unignored `.env`, and a `.env` in a repository that has no git
index yet (make a first commit or `git add` a file) are ignored with a warning, and so are model URLs and
model settings found in it; the warning names the setting, never its value. Ledgerful does not expand `${VAR}`
syntax in TOML.

Model endpoint URLs (`LEDGERFUL_LOCAL_MODEL_URL`,
`LEDGERFUL_LOCAL_GENERATION_URL`, `LEDGERFUL_LOCAL_EMBEDDING_URL`,
`OLLAMA_CLOUD_URL`, `OPENROUTER_BASE_URL`) come only from the process
environment or `.ledgerful/config.toml`. Each provider key is sent only to that
provider's own origin (Gemini, OpenRouter, Ollama Cloud). To use a key with a
self-hosted or proxy endpoint, set the URL in the process environment and put the
key in `LEDGERFUL_OPENROUTER_ENDPOINT_KEY` or
`LEDGERFUL_OLLAMA_CLOUD_ENDPOINT_KEY` (process environment only); that key goes
only to the origin of `OPENROUTER_BASE_URL` or `OLLAMA_CLOUD_URL`, and only over
HTTPS unless the origin is loopback; it is never sent to a provider's own
origin. A model URL in the repository's
`.ledgerful/config.toml` on any origin other than loopback or a provider origin
needs that origin listed (comma-separated) in `LEDGERFUL_MODEL_ALLOWED_ORIGINS`
or set through one of the URL variables above. The user config
(`~/.ledgerful/default-config.toml`, or the file named by
`LEDGERFUL_DEFAULT_CONFIG`; used when the repository has no
`.ledgerful/config.toml`) is host-controlled when it is a regular file (not a link) and both the path
that selects it and the file it opens lie outside the repository, so its model URLs may name any origin; provider keys still go only to
the provider's own origin.
Model URLs with user information (`user@host`) are refused. Model requests do
not follow redirects to another origin.

### Offline mode: `LEDGERFUL_NO_NETWORK`

Set `LEDGERFUL_NO_NETWORK=1` (or `true`, any case) in the process environment
to turn off all model network access. Ledgerful then makes no DNS lookup,
connection or request to any model endpoint: no cloud completion
(Ollama Cloud, OpenRouter, Gemini), no direct Gemini call, no embedding,
rerank or completion request, and no model reachability or `/health` probe.
This includes endpoints configured as local, such as `http://127.0.0.1:8081`,
so run local-model and loopback-mock workflows with the variable unset.
Neither `LEDGERFUL_CLOUD_POLICY` nor `LEDGERFUL_MCP_ALLOW_CLOUD_EGRESS` can
re-enable model access while it is set.

A command that needs a model fails with
`cloud_policy_forbidden: Model network access is disabled by LEDGERFUL_NO_NETWORK.`
`ask` still returns retrieved context when it found some, under the header
`Retrieved context (synthesis skipped: Model network access is disabled by LEDGERFUL_NO_NETWORK.):`,
and exits 0. A global question that retrieves nothing keeps its usual
`Note: no retrieved snippets for this query.` result and exits 0. `ask` fails
with the message above only for an explicit
`--backend gemini|ollama-cloud|open-router`, or when a change-focused question
has a saved change but no retrieved context to show. Optional model
steps (embeddings, rerank, AI enrichment) are skipped, and `doctor` reports the
completion model as `unreachable` with that reason. This section describes
model traffic; other features (for example the doctor release check) keep their
own documented handling of the variable.
Usage metrics have a separate opt-in. If enabled with `ledgerful usage enable`,
their periodic telemetry flush can use the network even while
`LEDGERFUL_NO_NETWORK` is set. Use `ledgerful usage status` to check consent
and `ledgerful usage disable` to turn it off.

## Compatibility alias repair

`ledgerful` is the canonical installed executable; `ledgerful` is a
same-directory compatibility alias. Alias refresh stages and verifies a new
copy before atomically publishing it. It does not modify similarly named
binaries in other `PATH` directories.

If Windows has `ledgerful.exe` open without compatible sharing permissions,
close the process and retry:

```powershell
ledgerful update --binary
```

`ledgerful init` treats alias repair as best-effort.

## Binary release updates

`ledgerful update --binary` checks the published SHA-256 and verifies the
archive's Sigstore bundle before extraction. The bundle must identify the
Ledgerful release workflow and the tag resolved from GitHub Latest. If verification fails, the
installed executable stays in place. A dry run prints the bundle location
without fetching the archive or bundle.

### Windows release updates

Use a local installation filesystem that supports hard links and atomic replacement,
such as NTFS. `ledgerful update --binary` reports where it saved the previous
executable after replacing an existing release binary. That recovery executable
survives ordinary startup and is kept until the next replacement. A fresh install
does not create a recovery copy.

If a visibly stale update lock remains after a crash, first close all update
processes for that installation. Check that the path printed by the error is
the installation's `.ledgerful.exe.update.lock` before removing that file and
retrying the update.

## A damaged database

A computer crash can blank or cut short `.ledgerful/state/ledger.db`. When a command fails for this reason (`file is not a database` or `database disk image is malformed`), Ledgerful checks the file. If it is damaged, a line `help: ..` names it. Ledgerful does not repair, move or delete it. If `change-context` answers `not_ready` for this reason, run `ledgerful doctor` to see that line.

1. Stop other Ledgerful processes that use the project, such as the web dashboard or the MCP server.
2. Move `ledger.db` out of its folder and keep it, together with `ledger.db-wal` and `ledger.db-shm` if they exist. Do not leave the `-wal` file beside a restored copy.
3. If you have a backup, copy it to that folder as `ledger.db`. A file such as `ledger.db.<number>.bak` beside the database is a backup that Ledgerful made. It does not contain what was recorded after it was made.
4. If you have no backup, run `ledgerful index`. This makes a new database. The transactions recorded in the old one are not in it.

In a linked worktree, the database is in the `.ledgerful` folder of the main checkout. An empty (0 byte) `ledger.db` is treated as a new database, with a warning that earlier records are not in it.

## A damaged graph store

The code graph is kept in `.ledgerful/state/ledger.cozo`, apart from the recorded transactions, which are in `ledger.db`. If the graph store is damaged and `ledger.db` is sound, the `help:` line names the graph store.

1. Stop other Ledgerful processes that use the project.
2. Move the files whose names start with `ledger.cozo` out of the folder and keep them.
3. Run `ledgerful index --analyze-graph`. Plain `ledgerful index` does not build the graph again.
4. If you used semantic search, run `ledgerful index --semantic`.

Not everything comes back this way. Graph nodes added by `ledger commit` and imported advisory data do not. Neither do edges from `--semantic` graph analysis or SCIP unless you run those again.

## Release Assets

Tagged releases publish these binary assets:

- `ledgerful-x86_64-pc-windows-msvc.zip`
- `ledgerful-x86_64-unknown-linux-gnu.tar.gz`
- `ledgerful-x86_64-apple-darwin.tar.gz`
- `ledgerful-aarch64-apple-darwin.tar.gz`

Create a release by pushing a tag:

```bash
git tag vX.Y.Z
git push origin vX.Y.Z
```
If `LEDGERFUL_DEFAULT_CONFIG` names a file that does not exist, initialization
preserves the historical contract and uses the built-in starter template. It
does not fall through to the home template. A readable explicit template that
is malformed or invalid fails closed.

Alias repair serializes mutations in each installation directory and never
overwrites an alias that appeared concurrently. If publication and rollback
both fail, the error identifies the operation-owned backup and prints the
PowerShell `Move-Item` recovery command; do not delete that backup.
Serialization uses a held OS advisory lock. The marker path is intentionally
persistent: process termination releases the lock, so stale or malformed marker
contents do not block a later repair. Windows publishes with no-replace
`MoveFileExW`; Linux/glibc uses `renameat2(RENAME_NOREPLACE)`. Other Unix
targets use same-directory hard-link create-if-absent semantics. If that
filesystem does not support hard links, Ledgerful fails closed with an
`atomic no-clobber` diagnostic instead of risking replacement of a concurrent
file. The same limitation applies to starter-config creation on those targets.
Operation-owned old executables are retried only when a regular working alias
exists. A still-running old executable remains deferred and its exact quoted
path is reported; a later repair retries cleanup after the process exits.
