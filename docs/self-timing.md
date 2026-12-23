# Self-timing facility (local-only)

Ledgerful records **how long the tool itself took**, on disk, in the current
repository. Use it to answer “which of *my* commands is slow, and why?” without
leaving the CLI and without attaching a profiler for the *find* step.

This is **not telemetry**. Nothing is uploaded. Capture and query stay local.

## CLI vs capture feature flag

The `ledgerful timings` **query/export/opt-out surface is always available** in
the binary (migration `m52` is unconditional). **Automatic capture** (the
`TimedCommand` RAII guard and `TimingLayer`) is gated on the Cargo feature
`self-timing`, which is **on by default**. Builds with
`--no-default-features` (or without `self-timing`) still serve historical rows
and opt-out config, but do not record new invocations.

## What is recorded

Per CLI invocation (outer row) and, when existing `tracing` spans close long
enough, per inner span:

| Field | Meaning |
|---|---|
| `command` | Stable subcommand path (e.g. `verify`, `scan`) — no user values |
| `duration_ms` | Wall time for the command or span |
| `exit_code` | Process-level success/failure of the host command |
| `ts_utc` | UTC timestamp |
| `run_id` | Links outer + inner rows for one invocation |
| `argv_hash` | Hash of *canonicalized* command shape (subcommand + sorted flag **names**; values stripped) |
| `notes` | Outer: JSON `{"shape":"<argv_shape>"}` on **new** rows (flag names only). Inner (0364+): JSON `{"span_id":"{run_id}:{hex}"}` so `--flame` / coverage can walk `parent_span_id` without a schema migration. Historical inner `notes` stay NULL and cannot be a parent. |
| `repo_size_bytes` | Usually `NULL`. Filled only when **`index`** reports size opportunistically as `SUM(file_size)` from already-indexed `project_files` rows — **never** a dedicated walk, and **`scan` does not set it** (no free byte total during scan). File counts alone are not written here. |
| `ledger_tx_id` | Optional association to a ledger transaction **only** when the host command calls `set_current_ledger_tx_id` (explicit API). Schema contract: `NULL` unless the command intentionally produced or bound a tx. There is **no** automatic `pending_hook_tx` sidecar attribution. Best-effort; never fails the host command. |
| `span_name` / `parent_span_id` | Engine-internal span names from `ledgerful*` tracing targets (`TimingLayer` ignores tokio/rayon/subscriber internals). Inner `parent_span_id` is **run-scoped** (`{run_id}:{tracing_span_id}`) so concurrent runs never collide; outer rows keep `parent_span_id = NULL`. The capture filter does **not** retro-clean already-stored rows (historical `wrap_child` / `resume_threads` / `wait` stay until they age out; do not prune the operator DB for this). |

## What is never recorded

- File paths, file contents, branch names, commit messages
- Authors, remotes, environment variables, IPs
- Raw argv or any flag **values** (paths, tx-ids, queries, free text)
- Anything over the network
- The `timings` command itself (self-exclusion — querying/exporting history must not pollute the series with self-observation noise)
- The `bench` command (live workload runner; samples live in `workloadBench` JSON, not `command_timings`)

## Where it lives

Per-repo SQLite: `.ledgerful/state/ledger.db`, table `command_timings`.

## How data leaves the machine

**Only** if you explicitly run `ledgerful timings --export <path>` (or copy the
DB yourself). There is no flush, sync, or share path.

## Enable / disable

Default: **on** (absent config key = enabled).

```powershell
ledgerful timings --opt-out   # writes self_timing = false to ~/.ledgerful/config.toml
ledgerful timings --opt-in    # re-enable
```

## Retention

Suggested defaults (CLI):

```powershell
ledgerful timings --prune --older-than 90d          # outer rows
ledgerful timings --prune --inner --older-than 30d  # inner spans
```

`doctor` warns if total rows exceed 10 000 or if distinct `span_name` values in
30 days exceed 1 000 (cardinality guard). The size finding is `timings-0`.
An absent table is quiet. If Doctor cannot check for the table or count its
rows, it emits `timings-inspection-incomplete` and reports the size as unknown.
An existence-check failure skips both counts. A total-count failure still
allows the cardinality check to run. The prune command in the size warning
prunes old outer rows only. Rows
younger than 90 days remain and can dominate the count, so the 90-day prune
may leave timings-0 in place; old inner spans require `--inner`. The
`--older-than` option accepts any day count: `1d` shortens retention, and `0d`
removes the outer tail older than now. A recent-dominated table can be reduced
only by deleting recent history, an owner retention decision. While the size
arm is quiet, timings-0 belongs to the cardinality warning instead.

## Relationship to `ledgerful bench`

`ledgerful bench` is a **live** CLI child-process harness, not history. The parent stays on the engine checkout and sha-gates `LEDGERFUL_GIT_SHA` against `git rev-parse --short=12 HEAD` via `get_layout_or_cwd_if_not_git()`. `--fixture PATH` is required and is only the child's `-C`. Default JSON lands under gitignored `/output/bench/`. `self_timing` excludes `bench` so harness wall times do not mix into `command_timings` (0330).

Warm workloads (`status-warm`, `search-warm`, `context-warm`, `doctor-warm`, `hotspots-warm`, `impact-warm`, `review-warm`) run one untimed setup `index` and one untimed warmup child before the timed samples, and never wipe the fixture's `.ledgerful`. Every child runs with `LEDGERFUL_NO_NETWORK=1`, an isolated `LEDGERFUL_CONFIG_HOME` of `<engine>/output/bench/child-home/.ledgerful` whose `config.toml` holds `self_timing = false`, and the seven `LEDGERFUL_*_BUDGET_SECS` overrides removed — so a receipt describes offline default-config behavior and the fixture database gains no `command_timings` rows. `bench --check <receipt…>` compares receipts against the compiled budget table in `src/commands/perf_budget.rs`; neither the harness nor the checker reads or writes `command_timings`.

```powershell
ledgerful bench --fixture <temp-copy> --json
ledgerful bench --compare output/bench/<shaA>-index-cold.json output/bench/<shaB>-index-cold.json
ledgerful bench --check output/bench/*-local-check.json --json
```

Do not pass the engine checkout as `--fixture`.

## Relationship to `usage-metrics`

| | Self-timing (this feature) | Usage metrics |
|---|---|---|
| Default | On | Off (opt-in) |
| Network | Forbidden | Allowed only when opted in |
| Content | Local durations / span names | Anonymous command counters |
| Storage | Per-repo `command_timings` | Global usage config + per-repo counters |

They share a database file but **never** a code path. Do not unify them.

## Self-exclusion (`timings` command)

`ledgerful timings …` (query, export, prune, opt-in/out) is **not** recorded as
a timed invocation. Capture deliberately no-ops when the command name is
`timings`, so inspecting history cannot create self-observation noise.

## Span names

Span names are **engine-internal** labels. `search` records a closed set of
eight distinct names: `auto_index`, `fts_rebuild`, `semantic_query`,
`lexical_query` (`lexical_query` is the Tantivy retrieve path — bm25, hybrid,
and regex fallthrough), plus `config_load`, `storage_open`, `index_open`, and
`semantic_ready` (embedding of the question, constructor and readiness; the
store lookup stays `semantic_query`).
Names must not embed user data (paths, queries). High-cardinality names are a
bug; `doctor` will warn.

`--inner` groups by `(command, span_name)` and prints coverage
`inner / outer (uninstrumented)` using wall-clock sums. Nested children
are not added again into `inner`. `--flame` folds identical Brendan Gregg
collapsed stacks; the trailing integer is **exclusive milliseconds**
(parent minus children, floor 1), **summed over the `--days` window**.
Human nonempty `--flame` prints that legend on **stderr**; `--export` is
pure stacks for speedscope. `--flame --json` adds omit-empty `weight_unit`
(`exclusive_ms`) and `window_days`.

Inner span ids and `parent_span_id` values are **run-scoped**
(`{run_id}:{tracing_span_id}`) so concurrent CLI processes never collide when
joining flame/query graphs. Outer (command) rows always have `parent_span_id = NULL`.

## Profiler ceiling

This is **span-level observability** — the tier between “command total” and a
full flamegraph. It is a first stop for “why is verify slow?”. It is **not** a
replacement for `cargo flamegraph` or a sampling profiler.

## Commands

```powershell
ledgerful timings --top 10
ledgerful timings --days 7 --json
ledgerful timings --inner --command verify
ledgerful timings --flame --command verify
ledgerful timings --explain verify
ledgerful timings --export out.json
ledgerful timings --opt-out
```

## Comparability (0330)

Summaries group by **command** still (one JSON row per command) but qualify
the success cohort (`exit_code == 0`):

- `comparable` always serializes (`true` only when one **real** `argv_hash`
  — not `"<unhashed>"` — n≥5, and `p95_ms < 10 * p50_ms.max(1)`). A sole
  missing/empty hash bucket is `incomparable_reason: unhashedArgv`.
- Mixed hashes → `incomparable_reason: mixedWorkloads`. Same hash with a
  huge p95/p50 (history-walk vs fast list) → `mixedDurations`. That mix is
  **not** a second hash. One-sided unhashed (hashed recent vs unhashed
  prior, or the reverse) is `unhashedArgv`, not `workloadMismatch`.
- `--explain` uses **p50**, not the mean. Calendar windows stay 7d vs prior
  7d; query `LIMIT` is not the window (local explain uses `limit: None`).
  A percent is emitted only when both windows are comparable, share one
  hash, and `prior_p50_ms > 0`. No success prior baseline (empty prior
  **or** all failed) never invents `vs prior week (0 ms)` and omits
  `prior_p50_ms`.
- Human table cells use `Nms` / `N.Ns` / `Nm Ns` / `Nh Nm` (JSON stays
  `*_ms`). Post-table notes mark incomparable commands.

`--global` pooled `data[]` uses the same helper. A pooled
`duration_spread=mixed` may be per-workload **or** per-repo; use `repos[]`
to disambiguate.

## Global timings rollup

`ledgerful timings --global` unions `command_timings` across discovered repos
on disk (same roots/discovery as `ledger status --global`). It is **read-only**
on every per-repo DB: `--prune` is refused; `--opt-in` / `--opt-out` still write
only user config. Flame stacks prefix the repo basename for disambiguation.

See [cross-repo.md — Global timings](./cross-repo.md#global-timings) for flags,
JSON schema, and empty-state messages.

## Privacy CI

CI greps the capture and query modules for `ureq|reqwest|tokio_tungstenite` and
fails if any match. The capture module itself is marked:

> local-only; do not add network calls.
