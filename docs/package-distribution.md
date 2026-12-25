# Package distribution

How Ledgerful reaches package managers. Distribution only — no engine runtime, signing-basis, or network-posture changes.

## Channels

| Channel | Status | Notes |
|---|---|---|
| One-line installer (`install/install.{ps1,sh}`) | Live | Requires stable Cosign v3.1.3 or newer. Verifies the selected tag’s release signature before extracting. |
| `cargo binstall --git …` | Engine-ready | `[package.metadata.binstall]` in `Cargo.toml`; uses release assets |
| Homebrew tap | Live | Formula (CLI), not cask; tap-first (not homebrew-core); auto-bumped on each release |
| Scoop bucket | Live | 64-bit portable `.zip` only; auto-bumped on each release |
| winget (`Ledgerful.Ledgerful`) | <!-- lf-floor:P-13 -->Live at **0.2.25** (checked 2026-12-25); GitHub **v0.2.26** published, index may lag. Open version PR #516757.<!-- /lf-floor:P-13 --> | `winget install Ledgerful.Ledgerful`; `WINGET_TOKEN` is set; subsequent tags bump via SHA-pinned `winget-releaser` |
| npm (`@ledgerful/mcp-server`) | Live | Independent wrapper version line; engine pin `ledgerfulEngineTag` (downloads release binary on install) |
| crates.io `cargo install ledgerful` | **Not pursued** for distribution | Heavy native graph; prebuilt path preferred |

## Release artifacts (canonical)

Published by `.github/workflows/release.yml` on tags `v*`:

- `ledgerful-x86_64-pc-windows-msvc.zip` — portable zip; binary at archive root
- `ledgerful-x86_64-unknown-linux-gnu.tar.gz` — nested `ledgerful-{target}/ledgerful`
- `ledgerful-x86_64-apple-darwin.tar.gz` — nested binary
- `ledgerful-aarch64-apple-darwin.tar.gz` — nested binary
- Matching `*.sha256` sidecars (authoritative hashes for manifests)
- Matching `*.bundle` Sigstore signatures for direct archive verification

Homebrew stages the archive’s top-level `ledgerful-{target}/` directory as
`buildpath`, so the formula install looks for a direct child `ledgerful` first
(nested path is archive-layout truth / fallback if staging leaves an extra level).

URL scheme:

```text
https://github.com/Ryan-AI-Studios/Ledgerful/releases/download/v{VERSION}/{name}-{target}.{tar.gz|zip}
```

## In-engine packaging layout

```text
packaging/
  homebrew/ledgerful.rb   # formula template (version + per-arch sha256)
  scoop/ledgerful.json    # scoop manifest (64bit zip + autoupdate)
scripts/
  bump-manifests.ps1      # Primary local path on Windows (pwsh)
  bump-manifests.sh       # release CI + macOS (Bash 3.2+ compatible)
tests/fixtures/package-manifests/v0.1.8/
  *.sha256                # real published v0.1.8 hashes (fixture)
```

**Script runtimes:** On Windows, use `pwsh -File scripts/bump-manifests.ps1` as the primary local path. `scripts/bump-manifests.sh` is **Bash 3.2+** compatible (macOS `/bin/bash`) and is the path used by Ubuntu release CI.

## Release gates (0098 + 0101)

Two gates keep half-executed releases from going unnoticed:

| Gate | Script / workflow | When it fails |
|---|---|---|
| **A** (preflight) | `scripts/check-release-tag.sh` as first job in `release.yml` | Tag disagrees with `Cargo.toml` version, dated CHANGELOG **heading**, dated section **body empty**, or `mcp-server` `ledgerfulEngineTag` — **before any build**. The first step also refuses a run whose ref is not a tag. |
| **B** (drift) | `scripts/check-release-state.sh` via `release-state.yml` (weekday schedule + `workflow_dispatch`) | (1) `Cargo.toml` version has a dated CHANGELOG section but no matching remote tag; (2) published `@ledgerful/mcp-server` `ledgerfulEngineTag` ≠ newest remote `vX.Y.Z` tag |

Gate B is scheduled, not a PR gate — a short red window between a merged release commit and the tag push is expected. **Where to look for a red run:** Actions → *Release state*. A scheduled red has no pager; someone must watch that workflow.

**Pre-bump (not Gate A):** before retitling `[Unreleased]` into a dated section, run `bash scripts/changelog-unreleased.sh`. Exit 1 when Unreleased is effectively empty (whitespace / comments / `###` headings only). That is the "no completed work ⇒ no cut" check. **Do not** require non-empty Unreleased at tag time — after a cut, empty Unreleased is healthy (0101 §2.6a). The 0104 scheduler will call the same script.

**Schedule operational facts** (normal, not bugs):

- Delivery can **lag under load** (GitHub high-load includes the start of every hour — the cron is non-top-of-hour for that reason).
- A **missed Gate B weekday** or **missed Thursday cut** is harmless: the next run sees the same half-executed state if still untagged, or (for the cutter) a larger `[Unreleased]`.
- On a **public** repo, scheduled workflows **auto-disable after ~60 days of repository inactivity**. Re-enable with a `workflow_dispatch` run or any push.
- Parser unit matrix: `bash scripts/test-release-changelog.sh` (also run as the first step of `release-state.yml`).
- Gate A tag-placement matrix: `bash scripts/test-check-release-tag.sh` (cut tag passes; post-cut merge is rejected; merge-commit cut passes).

The frontend commit embedded in a release is `.github/frontend-pin.sha`, read by the reusable `.github/workflows/embedded-dashboard.yml` that `ci.yml` and `release.yml` both call. Gate B **reports only** (warnings do not fail the job) when that pin lags `ledgerful-frontend` `main`; bump it only by the pairing procedure below. `smoke.yml` does not check out the frontend.

### Embedded dashboard pairing (pin, manifest, guard)

A release binary embeds the dashboard export of one `ledgerful-frontend` commit, and its default Content-Security-Policy allows exactly the inline scripts listed in `src/commands/web/server/csp_script_hashes.json`. The two are a **pair**: the manifest must be a byte copy of that commit's `.csp/csp-script-hashes.json`, or the embedded pages' inline scripts are blocked.

- **The pin.** `.github/frontend-pin.sha` holds the frontend commit: 40 lowercase hex characters and one LF. `scripts/read-frontend-pin.mjs` rejects anything else (a branch, tag, short SHA, uppercase or CRLF), so no workflow can embed a floating frontend ref.
- **One workflow builds and tests the pair.** `.github/workflows/embedded-dashboard.yml` is reusable and read-only. Its `web-export` job reads the pin, builds the frontend on `windows-latest` with Node 24, runs `scripts/check-frontend-csp-pairing.mjs` (fails when the frontend's committed manifest differs from the engine's), and uploads the export as `ledgerful-web-spa`. Its `embed-spa-test` job downloads that exact artifact by id and runs the release-mode embedded dashboard tests on Ubuntu. PR CI (`ci.yml` `web-build`) and the tag run (`release.yml` `web-build`, after Gate A) both call it, and the release `build` and `publish` jobs wait for it; the release matrix downloads the export by the same artifact id.
- **What it proves.** The guard compares every route of the two manifests. The release-mode test checks the inline scripts of `/` and `/changes/` of the real export against the embedded CSP and the cache headers of the embedded bundle. Neither runs a browser.

**Bump procedure** (one PR; the pin and the manifest move together): edit the pin file, rebuild per the recipe, copy the manifest, run the guard.

1. Fresh clone at the pin (never a working checkout with an old `out/`; `-c core.autocrlf=false` after `clone` is stored in the clone, so the checkout writes LF):

   ```powershell
   git clone -c core.autocrlf=false --no-hardlinks <ledgerful-frontend clone or URL> <dir>\ledgerful-frontend
   git -C <dir>\ledgerful-frontend checkout --detach <pin>
   ```

2. Verifying build on Linux Node 24:

   ```powershell
   docker run --rm -v "<dir>\ledgerful-frontend:/app" -w /app -e CI=true -e NEXT_TELEMETRY_DISABLED=1 node:24-bookworm bash -c "node -v && npm ci && npm run build"
   git -C <dir>\ledgerful-frontend status --porcelain
   ```

   Required: exit 0, the log line `CSP manifest matches committed file`, and empty `git status --porcelain` (the build did not rewrite `.csp/`). Do **not** use `scripts/linux-csp-refresh.sh` in the frontend: it sets `UPDATE_CSP_MANIFEST=1` and rewrites the committed manifest on drift instead of failing.

3. Byte copy (no re-serialisation; the file stays LF):

   ```powershell
   Copy-Item <dir>\ledgerful-frontend\.csp\csp-script-hashes.json src\commands\web\server\csp_script_hashes.json
   ```

4. Guard, then the test list, then the release-mode test against the same export, with the engine checkout at `<dir>\ledgerful` so that `../ledgerful-frontend/out` is the export just built:

   ```powershell
   node scripts/check-frontend-csp-pairing.mjs <dir>\ledgerful-frontend
   cargo nextest list --release --features embed-spa --lib --locked --message-format oneline -E 'test(/commands::web::server::handlers::tests::embedded_/)'
   cargo nextest run --release --features embed-spa --lib --locked --no-tests=fail -E 'test(/commands::web::server::handlers::tests::embedded_/)'
   ```

   The guard prints `ok: frontend CSP manifest matches the engine manifest (<routes> routes, <hashes> union hashes)`; the list must include `embedded_spa_handler_real_bundle_cache_and_next_miss` (without it, `embed-spa` was lost and only the fallback test matches); the run must pass every listed test.

**Pre-cut check.** `release.yml` runs on the tag, and the release-cut workflow tags the cut PR's merge commit automatically, so the last safe checkpoint is before that PR is merged. Before merging a release-cut PR, require a green `ci.yml` run on the exact release-candidate `main` SHA (a fresh run on that SHA; a rerun of an older run keeps its old SHA) in which both `web-build / Windows frontend export` and `web-build / Release-mode embedded dashboard tests` passed, and record the engine SHA, the frontend SHA, the run id and attempt, and the artifact id and digest from the run summary. Re-read the `main` tip and the cut PR head immediately before the merge; if either moved, check again.

**Rollback is paired.** Never revert the manifest alone or the pin alone: the old manifest with the new pin (or the reverse) fails the guard in `web-export`, which stops that job before the upload, so the release-mode embedded tests and the release build never run, and the release is blocked. Roll back by one PR that sets the pin to a previously gated frontend commit and copies that commit's manifest by the recipe above, and that passes the same checks before any cut.

**Limits.** The tag run re-tests its own export before the release matrix builds, but it runs after the tag exists: a red there blocks the release assets, not the tag. `web-build` is not a required PR check.

### Ops recovery — re-run a release without retagging

```bash
gh workflow run release.yml --ref vX.Y.Z
```

`GITHUB_REF_NAME` becomes the tag for Gate A and every `${GITHUB_REF_NAME#v}` step. There is **no** separate `tag` input (removed 0098 — a second source of truth would fight the preflight). A re-run embeds the frontend commit in `.github/frontend-pin.sha` at the tag; there is no input to embed another one (any other commit would not match the vendored CSP manifest). The embedded frontend SHA is recorded in the release body.

Gate A refuses a run whose ref is a branch: pass the tag name to `--ref`, and use a tag name that no branch shares.

### Ops recovery — orphaned remote tag (Gate A red)

Gate A runs on `push: tags`. Any Gate A failure leaves a tag on the remote with **no** GitHub Release. Recovery:

```bash
git push --delete origin vX.Y.Z
# fix the tree, then re-tag and push AT THE CUT COMMIT (never main's tip)
git tag vX.Y.Z <release-cut-sha>
git push origin vX.Y.Z
```

Gate A also requires that the tag **ship the release-cut tree** (step (e) in `scripts/check-release-tag.sh`): between the commit that set `Cargo.toml` to the release version and the tagged commit, nothing may have been merged. A tag planted at `main`'s tip after the cut satisfies every version assertion while shipping work the dated changelog section never described — that is how v0.2.19 came to carry four post-cut merges, including #707. When (e) fires it prints the cut commit, the tagged commit, the commits in between and the differing files: delete the tag and re-tag the cut commit, or re-cut so the notes cover what the tag ships.

The cut tag job (`release-cut.yml`) already tags `pull_request.merge_commit_sha` for this reason. Hand-tagging must use the same commit, not `main`.

### Post-publish smoke

- `verify-assets` (`needs: publish`): expected archives / checksums / SBOMs / signatures exist; downloads the Linux tarball and asserts `./ledgerful --version` matches the tag.
- `verify-manifests` (`needs: bump-manifests`): live `gh api` read of `homebrew-tap/ledgerful.rb` and `scoop-bucket/ledgerful.json` (not the job's own `bumped/` output).
- `npm-publish` (`needs: publish` only; **nothing** depends on it): publishes `@ledgerful/mcp-server` via trusted publishing after release assets exist.

### Post-cut pin closeout (0201 / 0434)

After a cut, `ledgerful release pins --json` (bare `ledgerful release` defaults
to pins) diffs GitHub Latest tag + archive `assets[].digest` against in-tree
`packaging/` templates, live Homebrew tap / Scoop bucket remotes, and npm
`@ledgerful/mcp-server` `ledgerfulEngineTag`. Overall `match` / `drift` /
`unverified` (exit 0 / 1 / 2). This does **not** replace Gate A/B or
`bump-manifests`.

`release.yml` job `sync-engine-packaging` (`needs: bump-manifests`) copies the
already-bumped tap/bucket files onto a **PR against `main`**
(`chore/packaging-vX.Y.Z`, `RELEASE_CUT_TOKEN`; never `.github/`) and runs
`scripts/refresh-distribution-floors.sh --write` so the five claim sites in
`docs/installation.md` and `docs/package-distribution.md` track remotes
(winget-pkgs directory listing + Latest tag — not `winget search`). Merge of
that PR is a human decision.

Workflow `release-pins.yml` is the visible floor on `push` to `main` for
`packaging/**` and those two docs: fail on pins **drift (exit 1)**; warn on
exit 2. It also runs `--check`. It is **not** a required protection check.

## Bump automation

### Scheduled release cut (0104) — proposes, does not merge

Workflow: `release-cut.yml` (`Release cut`). This is **0098 Part B**: automation **proposes** a
Tier-2 cut when there is work; a human still merges after the required CI checks are green
and Codex is clean of findings above low.

| | Value |
|---|---|
| **Schedule** | Thursdays `17 10 * * 4` with `timezone: America/New_York` (10:17 ET mid-morning, non-top-of-hour). Unreleased batch is **unbounded** (no track-count cap); five-**file** prepare invariant stays |
| **Manual** | `workflow_dispatch` with optional `version` (`X.Y.Z` / `vX.Y.Z`) and `dry_run` (boolean) |
| **Branch** | `release/vX.Y.Z` — **the version's only durable carrier** (tag job parses it) |
| **Title** | `chore(release): cut vX.Y.Z` (cosmetic; editable — do not trust for version) |
| **Label** | `release-cut` — identity of "a cut is proposed"; **do not remove** (tag job keys on it) |
| **Files** | Exactly five: `CHANGELOG.md`, `Cargo.toml`, `Cargo.lock`, `docs/api/openapi.json` (`info.version`), `mcp-server/package.json` (engine pin **and** npm wrapper patch). Never under `.github/` |
| **Script** | `scripts/prepare-release-cut.sh <version>` (calls `changelog-unreleased.sh` first; offline OpenAPI `info.version` rewrite — not a full cargo/utoipa regen) |
| **Secret** | `RELEASE_CUT_TOKEN` (fine-grained PAT: contents + PR write on `Ledgerful` only) |

**What the schedule does**

1. If any open PR already has label `release-cut` → `::notice::` and exit 0 (no stacked cuts).
2. If `[Unreleased]` is empty → `::notice::` and exit 0 (no work to cut; **not** a red workflow).
3. Else compute next **patch** from `Cargo.toml` (or validate `version` override: semver + strictly greater).
4. On `dry_run: true` print version + file list and stop (no label create, push, or PR).
5. Ensure the `release-cut` label exists (after dry_run only).
6. Create `release/vX.Y.Z` (refuse if remote branch exists — **no force-push**; delete manually after inspect).
7. Run prepare → commit five files → push with PAT (`gh auth setup-git`, never token-in-URL) → open PR.

**On merge** of a PR with label `release-cut`: tag job tags **`merge_commit_sha`** (not `github.sha`, not the PR head), asserts it is an ancestor of `origin/main`, pushes `vX.Y.Z` with the PAT so `release.yml` fires.

**Still required before merge:** the live required status checks (see
`docs/AI-CODE-REVIEW-PROTOCOL.md` Enforcement). **`gh pr merge --auto` is forbidden**
until Codex is clean of findings above low. `RELEASE_CUT_TOKEN` has **no
commit-statuses write** (load-bearing credential fact).

**Schedule operational facts** (same class as Gate B): delivery can lag under load (15 min–2 h reported under high load); a missed week is harmless (next Thursday sees a larger `[Unreleased]`); public-repo schedules auto-disable after ~60 days of inactivity.

**Credential inventory:** `RELEASE_CUT_TOKEN` is a fine-grained PAT with **no expiration** (a fact, not a missing date). Nothing forces a periodic review of whether it is still needed or correctly scoped — that is prose, not a mechanism. Revocation path: github.com/settings/personal-access-tokens → Delete. Do not grant it `workflows: write` or `commit statuses: write` (those absences enforce "never commit `.github/`" and keep the token from posting commit statuses).

**Ops recovery — release cut**

| Symptom | What to do |
|---|---|
| **Merged release-cut PR but no tag** | Tag job failed or label was removed. Re-run the *Tag merged release-cut PR* job, or tag by hand with the PAT: `git tag vX.Y.Z <merge_sha> && git push origin vX.Y.Z`. Gate B going red for a few **seconds** between merge and tag is expected; **hours** means a stuck tag job. |
| **Tag pushed but no release** | Gate A rejected the tag. Orphaned-tag recovery: `git push --delete origin vX.Y.Z` (then fix tree and re-tag). |
| **Abandoned `release/vX.Y.Z` branch** | Inspect, then `git push origin --delete release/vX.Y.Z` — never force-push over it. |
| **Quiet Thursday shows green with notice** | Expected: empty Unreleased or open release-cut PR both exit 0 with distinct `::notice::` text. |

**Local prepare (human cut or dry exercise):**

```bash
bash scripts/changelog-unreleased.sh          # must exit 0
bash scripts/prepare-release-cut.sh 0.2.4     # or v0.2.4
# inspect: git diff --name-only -G.  → exactly the five content paths
# (CHANGELOG.md, Cargo.toml, Cargo.lock, docs/api/openapi.json, mcp-server/package.json)
# (mode-only chmod noise on scripts is ignored by the invariant)
bash scripts/test-prepare-release-cut.sh
bash scripts/test-release-cut-schedule.sh   # Thursday cron + Gate B weekday
```

**Out-of-band / manual cut:** always run `prepare-release-cut.sh` (or otherwise bump
`docs/api/openapi.json` `info.version` to match Cargo). Skipping the OpenAPI rewrite
leaves `openapi_contract::openapi_drift_check` red on the cut PR. Gate A
(`check-release-tag.sh`) and Gate B (`check-release-state.sh`) both require
`info.version ==` Cargo/tag version (fail closed if the file is missing).

### Manifest bump after publish (Homebrew / Scoop)

On each release, job `bump-manifests` (after `publish`):

1. `gh release download` of `*.sha256` for the tag
2. `scripts/bump-manifests.sh --version … --checksums-dir …` (always — validates script)
3. `scripts/require-secret.sh MANIFEST_PUSH_TOKEN` — **hard-fails** if the secret is empty (0098; was silent `exit 0`)
4. On success, commit + push:
   - `Ryan-AI-Studios/homebrew-tap` → `ledgerful.rb`
   - `Ryan-AI-Studios/scoop-bucket` → `ledgerful.json`
5. Step summary names both repos

**Failure after publish is loud and recoverable by design** — a published release with unbumped manifests can be fixed by re-running the push (or a hand `bump-manifests` + push). Do not change the hard-fail back to `exit 0`.

**Invariant:** the bump script reads hashes **only** from published `.sha256` files. It never recomputes hashes from archives.

`WINGET_TOKEN` **is set**; `winget-releaser` opens version PRs on subsequent tags. If the secret is unset, the job notices (`::notice::` + step summary) and skips — that is a failure mode, not the current ops story. Package `Ledgerful.Ledgerful` is <!-- lf-floor:P-191 -->live on winget at **0.2.25** (`microsoft/winget-pkgs` `manifests/l/Ledgerful/Ledgerful`, checked 2026-12-25). GitHub Release **v0.2.26** is published; do not claim winget 0.2.26 until that directory exists. Open version PR #516757.<!-- /lf-floor:P-191 -->

### Local / CI fixture test

```powershell
pwsh -File scripts/bump-manifests.ps1 `
  -Version 0.1.8 `
  -ChecksumsDir tests/fixtures/package-manifests/v0.1.8 `
  -PackagingDir packaging `
  -OutDir $env:TEMP\bump-out

cargo nextest run --test integration -E 'test(bump_manifests)'

pwsh -File scripts/refresh-distribution-floors.ps1 -Check
```

```bash
scripts/bump-manifests.sh \
  --version 0.1.8 \
  --checksums-dir tests/fixtures/package-manifests/v0.1.8 \
  --packaging-dir packaging \
  --out-dir /tmp/bump-out

bash scripts/test-refresh-distribution-floors.sh
```

## winget

- Identifier: `Ledgerful.Ledgerful` (accepted 2026-07-30; <!-- lf-floor:P-215 -->live on winget at **0.2.25**, checked 2026-12-25<!-- /lf-floor:P-215 -->)
- Install: `winget install Ledgerful.Ledgerful`
- The 0.2.17, 0.2.18 and 0.2.19 manifests declared `Microsoft.VCRedist.2015+.x64` as a dependency. The [0.2.21 WinGet manifest](https://github.com/microsoft/winget-pkgs/pull/503659) lists zero package dependencies.
- Note: <!-- lf-floor:P-217 -->community index **0.2.25**. GitHub Release **v0.2.26** is published (checked 2026-12-25); do not claim 0.2.26 live until that directory exists. Open version PR #516757.<!-- /lf-floor:P-217 --> History: 0.2.12 was [#430322](https://github.com/microsoft/winget-pkgs/pull/430322) **merged** 2026-09-06; 0.2.11 was [#423248](https://github.com/microsoft/winget-pkgs/pull/423248) merged 2026-08-26; leftover [#415913](https://github.com/microsoft/winget-pkgs/pull/415913) (0.2.8) **merged**; [#416853](https://github.com/microsoft/winget-pkgs/pull/416853) (0.2.9) **closed-superseded**. The community index can lag a merge by minutes–hours; do not invent a `winget search` result.
- Action: `vedantmgoyal9/winget-releaser@b7370d4d152efdce803a26cc6ca9eee58cb2ad54` (tag v2, SHA-pinned)
- Installer regex: portable `ledgerful-x86_64-pc-windows-msvc.zip`
- Secret: `WINGET_TOKEN` (PAT that can open PRs against `microsoft/winget-pkgs` via fork) — **is set**. Upstream README at the pinned SHA says a classic PAT needs `public_repo` and `workflow` for fork sync of workflow files. Without `workflow`, sync can fail with `UpdateRef`, and the fork is synced by hand. This sentence does not claim the live secret's scopes.
- **Version bumps:** subsequent tags use this job; `WINGET_TOKEN` is set. If unset, the job notices and skips (failure mode).

## Secrets checklist

| Secret | Used by | Purpose |
|---|---|---|
| `RELEASE_CUT_TOKEN` | `release-cut.yml` (prepare + tag) | Fine-grained PAT: open release PR + push tag that starts `release.yml`. No expiry; revoke at github.com/settings/personal-access-tokens if retired |
| `MANIFEST_PUSH_TOKEN` | `bump-manifests` | Push formula/manifest to homebrew-tap + scoop-bucket |
| `WINGET_TOKEN` | `winget-release` | Submit winget-pkgs update PR. Classic PAT: `public_repo` and `workflow` for fork sync, or sync the fork by hand on `UpdateRef` |
| `GITHUB_TOKEN` | release download of checksums | Default; contents read on public releases |

## cargo-binstall metadata

See `Cargo.toml` `[package.metadata.binstall]` (+ Windows zip override). Template variables: `{ repo }`, `{ version }`, `{ name }`, `{ target }`, `{ bin }`, `{ binary-ext }`. `disabled-strategies = ["quick-install"]` keeps compile as fallback without third-party quickinstall mirrors.

### DoD-4b verification

Live smoke (prebuilt path, compile disabled) on Windows x86_64 against published `v0.1.8`:

```powershell
cargo binstall --manifest-path Cargo.toml --version 0.1.8 `
  --install-path $env:TEMP\ledgerful-binstall-smoke --force --no-confirm `
  --disable-strategies compile,quick-install ledgerful
& "$env:TEMP\ledgerful-binstall-smoke\ledgerful.exe" --version
# → ledgerful 0.1.8  (downloaded from github.com, not compiled)
```

After this metadata lands on the default branch, the one-liner is:

```bash
cargo binstall --git https://github.com/Ryan-AI-Studios/Ledgerful
```

CI regression: `tests/integration/binstall_metadata.rs` locks the template shape to the release archive layout.

## npm channel (`@ledgerful/mcp-server`)

MCP stdio wrapper for AI coding agents. Package lives in `mcp-server/`. Install path:
`npm i @ledgerful/mcp-server` / `npx @ledgerful/mcp-server`.

### Wrapper version rule

The npm package version is **independent** of the engine version (`Cargo.toml`). Bump
`mcp-server/package.json` `version` whenever the **wrapper code** or its **engine pin**
(`ledgerfulEngineTag`) changes. The pin is the load-bearing field (Gate A checks it against
the tag); forgetting the package version bump after a pin change is caught by the publish
job (DoD-8), not by Gate A.

### Trusted publishing (OIDC)

Automated publish uses **npm trusted publishing** — no stored `NPM_TOKEN`. Configure once on
npmjs.com for `@ledgerful/mcp-server` (four fields; all must match exactly):

| Field | Value |
|---|---|
| Organization / user | `Ryan-AI-Studios` (case-sensitive) |
| Repository | `Ledgerful` (this repo) |
| Workflow filename | `release.yml` (filename only, with extension) |
| Allowed actions | `npm publish` (required for configs created after 2026-05-20) |
| Environment | **empty** — must match the job's lack of an `environment:` key |

**Node 24 floor:** the `npm-publish` job uses `node-version: 24` because trusted publishing
requires **npm ≥ 11.5.1**. Node 22 LTS still bundles npm 10.x and fails with an auth error that
looks like a misconfigured trusted publisher. Pack-and-test (`mcp-package`) stays on Node 22 so
the publish change does not alter what gets packed.

Job placement: **`needs: [publish]`** (GitHub Release assets first). Publishing from
`mcp-package` would put a tarball on the registry whose `postinstall` fetches
`releases/download/<tag>/…` while that tag has no assets. Nothing may declare
`needs: npm-publish`.

Three-state publish decision (`scripts/npm-publish-decision.sh`, unit-tested by
`scripts/test-npm-publish-decision.sh`; the workflow only runs real `npm publish` on exit 0):

1. Version **not** on registry → decision `publish` → `npm publish --access public`
2. Version on registry, pin **matches** local → decision `skip`, exit 0 (re-dispatch safe)
3. Version on registry, pin **differs** → **fail** (forgot to bump wrapper version after pin change)

### Registry Gate B (published pin)

Scheduled Gate B runs:

```bash
npm view @ledgerful/mcp-server ledgerfulEngineTag   # latest dist-tag — intentional
```

and requires it equal the newest remote `vX.Y.Z` tag (`git ls-remote --tags` + `sort -V`).

| Situation | Behaviour |
|---|---|
| Published pin ≠ newest tag | `exit 1` (hard fail — channel is stale) |
| Registry unreachable / query fails | `::warning::` + continue exit 0 (**unverified** third state) |
| Pin matches | ok |

Warn-not-fail on outage is deliberate (0098/0103): a check that goes red on someone else's
outage gets disabled; an annotated warning is distinguishable from a silent pass. Optional
test override: `LEDGERFUL_GATE_B_NPM_EXPECTED=v0.0.0`.

### Install behaviour

`postinstall` download failures are **`console.warn` only by design**, with first-run retry
when the MCP server starts. Do not turn them into hard install failures without a dedicated
track (proxied installs rely on the deferred path). CI short-circuits download via
`LEDGERFUL_MCP_SKIP_DOWNLOAD` / `LEDGERFUL_MCP_BIN_OVERRIDE`.

### Two distinct provenance claims

| Claim | About | Where |
|---|---|---|
| GitHub artifact attestation | Release archives / MCP `.tgz` uploaded as **GitHub Release assets** | `gh attestation verify` on those files |
| npm registry provenance | The **npm package version** published to registry.npmjs.org | npm version page / `npm view` attestations |

They are **two distinct claims about two distinct artifacts**. Do not treat GitHub attestation
of the release `.tgz` as evidence of npm registry provenance, or the reverse.

## Explicit non-goals

- homebrew-core submission (later optional)
- Linux distro packages (apt/dnf/AUR/nix)
- crates.io publish for install UX
- Changing release signing (cosign) or ledger crypto
- Hard-failing `postinstall` on download failure (rejected 0101 §4.3)
