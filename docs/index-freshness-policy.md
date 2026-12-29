# Index freshness policy (three tiers)

Ledgerful keeps search, graph, and impact signals useful without silent always-on
heavy work. This document is the product contract for **when** the index refreshes
and **what** each path is allowed to do.

Related: `docs/Features.md`, `docs/Call-Resolution.md` (SCIP / analyze-graph),
`docs/doctor-severity.md`.

## Three tiers

| Tier | How it runs | What it may do | What it must never do |
|---|---|---|---|
| **Light continuous** | User starts `ledgerful watch` (foreground) | Debounced FS events → incremental native index/graph sync (`IncrementalSyncEngine`); **mega-batch safety** below | SCIP generate; silent OS service; unbounded branch-switch chew |
| **Light on-demand** | Shared path: `--auto-index` on **`search`, `ask`, `hotspots`, `dead-code`** via `try_auto_index`. **`verify --auto-index`** is a **separate** scoped path (see below). | Shared path: refresh when **time-stale**, **never-indexed / missing**, or **drift-stale** (content-hash vs worktree); **full bootstrap** when no usable floor exists | SCIP; surprise `--analyze-graph`; “incremental only” that fails on empty DB |
| **Heavy scheduled / explicit** | `schedule setup-nightly` / `run-nightly` **or** user `index --full` / `--auto-scip` / `--analyze-graph` | Full graph analysis / optional SCIP | Default-idle trigger; run without install/opt-in |

**Not an indexing tier:** `ledgerful daemon` (feature-gated LSP / risk-alert IPC;
ships in release builds via `--all-features`) is a **stateless reader** over whatever
index already exists. It does **not** index, does not run SCIP, and is **not** the
forbidden idle background indexer.

**Note (not a product tier):** the post-commit hook may call `incremental_index`
when installed, and then rebuilds a call graph and links to tests that build
quickly. That is not user-facing `--auto-index`.

## Forbidden

- Idle SCIP scavenger / silent always-on full reindex
- Hidden second indexer after `init`
- Installing `watch` or `schedule` as a default OS service from `init`
- SCIP on the light continuous or light on-demand path
- Treating doctor green as “index is fresh”

## Doctor Graph Index Health (age + content)

Doctor’s **Graph state** Index Health line is **age first**, then **content** when
the age path is non-stale (not never-indexed / not time-stale):

| Age path (`check_index_staleness`) | Content path (age-fresh only) | Graph Index Health |
|---|---|---|
| Some (never-indexed / age-stale) | **not run** (STOP) | `graph-empty` \| `graph-stale` findings only |
| None (age-fresh) | dirty (`changed_or_unindexed > 0`) | `graph-content-stale` warn + content-stale health line (**never** success `Current`) |
| None | clean, repair marker set (0613) | `graph-refresh-required` warn until the graph is rebuilt from the repaired index by `ledgerful index --incremental --analyze-graph` (**never** `Current`). `--analyze-graph` adds and updates graph records but does not remove records for deleted files or symbols (pre-existing behaviour, not specific to repair). |
| None | clean | `Graph state: Current` (or empty-Cozo analyze-graph hint) |
| None | Err | `graph-drift-check-failed` warn (**never** `Current`) |

**Doctor content-path budget (0232):** age-fresh doctor uses a **metadata-first**
walk (`HashBudget::MetadataFirst`). It skips blake3 when stored `content_hash`
is present **and** live size+mtime match stored `file_size`/`mtime_ns` (exact
i64 equality via shared `extract_mtime_ns`), **and** when the file is
unindexed (no stored hash). Blake3 still runs when metadata mismatches or
`mtime_ns`/`file_size` is NULL (legacy rows). `doctor --full` does **not**
force a full hash walk — it only uncollapses hygiene findings (0226).

**Byte source of truth** remains `ledgerful index --check` (and
`try_auto_index`), which always blake3 (`HashBudget::Full`). Residual:
identical size+mtime with different bytes (`cp -p` / `rsync -a`) will **not**
fire `graph-content-stale` on the doctor path; `--check` still will.

**Still not the readiness JSON SoT.** `ledgerful index --check --json` remains the
authoritative content-aware readiness assessment (`ContentStalePopulated`,
`staleFiles`, etc.). Doctor Graph honesty closes the false-`Current` gap; it does
**not** replace check JSON. Forbidden above still applies: doctor green ≠ index
fresh.

See also `docs/doctor-severity.md` (Graph probe exclusivity — SQLite family vs
Cozo native).

## Bootstrap carve-out (light on-demand)

| State | Behaviour under `--auto-index` |
|---|---|
| No DB / `NeverIndexed` / empty unusable floor | **`full_index()`** first build |
| Populated + time-stale or drift-stale | **`incremental_index()`** only |
| Age-fresh + content-hash clean | No-op |

Never SCIP. Never `--analyze-graph` on this path.

The shared refresh builds no call graph. `dead-code --auto-index` then builds
the native call graph unless it is complete, also when no file changed (see
**Call graph state (0715)** in `docs/agent-output-contract.md`).

## Drift-stale vs time-stale

- **Time-stale:** `last_indexed_at` older than `index.stale_threshold_days` (default **3**).
  Covers quiet multi-day lag even when the tree looks unchanged.
- **Drift-stale:** worktree supported-source content hashes differ from
  `project_files.content_hash` (includes never-stored / new files **and** indexed
  files removed from the worktree). Covers **same-day** agent edits and deletes
  that time-only checks would miss. Incremental refresh marks missing rows
  `DELETED` and prunes dependents.

Both signals matter. Shared-path `--auto-index` runs when either fires.

## Readiness honesty (`index --check`)

Age-only `assess_index_freshness` stays cheap for non-readiness callers
(`stale_files = 0` — content drift is not computed). **`index --check`** runs
**one** `count_content_hash_drift` walk and overrides the assessment before
serialize:

| Field | Meaning on `--check` |
|---|---|
| `assessment.state` | Age + content: `FreshPopulated` only when age-fresh **and** content-clean. Enum **values** are PascalCase |
| `ContentStalePopulated` | Age-fresh metadata + content-hash drift (never “fresh” with dirty tree) |
| `assessment.staleFiles` | Same content-drift count as top-level `staleFiles` |
| `assessment.indexedFiles` | Active non-deleted row count (not drift) |
| Top-level `staleFiles` | `changed_or_unindexed` from content-hash drift |

**Ban:** `FreshPopulated` with top-level `staleFiles > 0`. Human and JSON agree.

Additive `surfaces[]` (0313) reports derived-table provenance. `mapping` /
`routes` compare against `index_metadata.head_hash`. `mapping` is also `stale`,
whatever the head and the row count, while links to tests may be missing (0719):
after a commit, `--auto-index` or `watch` indexed code again, until the next quick check or
`ledgerful index --incremental`. `index --check --strict` then exits 1. After a
commit the hook builds the links again itself when that fits in its time (0836).
**embeddings** does
**not** use that HEAD: it classifies stored `semantic_file_hash` and
`snippet_embedding` paths against the current semantic walk, and compares each
stored `semantic_file_hash` with the current file content (`contentHash`, 0536).
A file edited after indexing is `stale`, unless the file fails to chunk on the next `index --semantic`, where the cleanup outcome decides: rows cleared because the stored hash was absent or different (0545) stop being drifted and are re-processed on the next run; a file whose stored hash still matches the failing content is kept and normally skipped by later incremental runs (`index --semantic --full` or a content change retries it), except a hash-current file with zero stored snippets, which is re-processed on every run unless the chunker produces zero chunks (declaration-only `mod x;`); a cleanup failure stays drifted and is re-processed; and a stored-hash lookup failure during cleanup keeps the rows, so the file stays drifted until a later successful run (0553). Preserved rows are not fresh: search/Ask can return snippets for content that changed until a later successful lookup and chunk. A read failure (file unreadable) never clears rows. The progress line reports the per-outcome classes under Progress in `docs/Semantic-Search.md`, so its cleanup counts are no longer an under-report (0569). The search/Ask `isStale` overlay does not walk the tree or hash content (0537): it stats the stored paths, so it is stale only when a stored file is gone. A stored file that still exists but fell out of the walk set (newly gitignored) is visible only here and in change-context.
It does **not** run the lexical content-hash walk. `surfaces.files` reuses
the Full `--check` byte walk. Mapping/route/embeddings lag cannot flip
`FreshPopulated`. `--strict` exits 1 when any surface is `stale`.
`unavailable` does not fail `--strict`. Embeddings `stale` refreshes with
`ledgerful index --semantic`.
`symbols.reason` agrees with copied files status (match vs drifted). Empty
mapping/route rows stay `available` (`mapping` unless links are missing, see above) and claim “up to date with index head”
only when both heads are present and equal. Empty embeddings stay
`available` with reason `0 snippet_embedding rows`.

## Search `--auto-index` and Tantivy (full-text)

There is **no** incremental Tantivy API. After shared-path `--auto-index`:

| Auto-index action | SQLite / graph | Tantivy (BM25) |
|---|---|---|
| `None` (age-fresh + content-clean) | no-op | **no** full FTS rebuild (unless `document_count == 0`) |
| `FullBootstrap` / `Incremental` | full or incremental index | **full** clear + `StreamIndexer` rebuild |
| Explicit `search --index` | — | full FTS rebuild |

So: no full FTS reindex on **every** search when auto-index no-ops; full FTS
**after** legitimate SQLite work is required for BM25 truth. If the FTS rebuild
fails after auto-index, search emits a greppable WARN (human) or machine
`searchIndexStatus` under `--json` / BridgeRecord `search_index_status` under
`--json-lines`, with remediation `ledgerful index --incremental`.

### MCP `search` and `--auto-index` (0134)

MCP tool `search` **passes** `--auto-index` on the spawned CLI (before `--`;
never `--index`). Behaviour is the same as CLI `search --auto-index` (shared
`try_auto_index` path). Empty-index rebuild via `document_count==0` still runs
inside CLI search and is complementary.

**Timeout:** MCP tool spawns are capped by `MCP_TOOL_TIMEOUT_SECS` (**120s**).
On large or cold repos, prefer an explicit `ledgerful index --incremental` /
`--full` **before** MCP search so a multi-minute bootstrap does not hit the
spawn ceiling.

### `verify --auto-index` (not `try_auto_index`)

`verify --auto-index` only helps **`--scope fast`** when `test_mapping` is
**empty** (or PacketHeadMissing). **Head lag** (populated mapping, lagging
`head_hash`) is auto-repaired once under bare `--scope fast` without this flag
(0145). Empty bootstrap still needs `--auto-index` or `index --incremental`.
Repair runs a **changed-files incremental** refresh and retries scoped test
selection — it does **not** perform the general time/drift/bootstrap
`try_auto_index` refresh used by search/ask/hotspots/dead-code. For a full
symbol/search floor, use those commands or `ledgerful index --incremental` /
`--full`. See `docs/verify-performance.md`.

## Watch mega-batch safety

Default threshold: **1000** unique paths in a single debounced batch
(`watch.mega_batch_threshold` in config; additive default).

When exceeded:

1. Do **not** run unbounded `process_batch` on that batch.
2. Mark index **STALE** (`last_indexed_at` → epoch so age checks fire).
3. Print/log: run `ledgerful index --full`.
4. Keep watching subsequent smaller batches.

This is refuse-and-honest, not a silent full reindex inside watch.

## Surfaces that do **not** take `--auto-index`

- **`scan` / `scan --impact`** — agents must refresh first when freshness matters
  (`doctor`, `index --check`, `index --incremental` / `--full`, or a prior
  `--auto-index` command).
- Other commands unless explicitly documented.

## Heavy path honesty

- Default nightly argv is `index --analyze-graph` (**no** `--auto-scip`).
- Opt-in install: `schedule setup-nightly` (`--dry-run`, `--uninstall`).
- **`analyze-graph` skips the second SQLite extract** when main already
  extracted. Native `structural_edges` rebuild in `CallGraphBuilder::build`
  is idempotent (one native copy; SCIP evidence is left in place). Intra-pass
  duplicate groups are unchanged (not UNIQUE).
- Optional SCIP remains CLI-driven: `index --auto-scip` / `index --scip <path>`.

## Notify / platform limits (watch)

Watch inherits OS filesystem watcher limits (`notify` **8.2** +
`notify-debouncer-full` **0.7** coupled pair — do not half-bump):

- NFS / network filesystems may emit **no** events
- Linux `inotify` `max_user_watches` on large trees
- Editor truncate-vs-replace / atomic save patterns
- macOS FSEvents edge cases

Missing events are not always a Ledgerful logic bug.

## Agent decision tree

```text
Need readiness?
  → ledgerful doctor [--json]          # env / block findings; ≠ index fresh
  → ledgerful index --check [--json]   # age / floor signals

Need fresher symbols/search same session?
  → prefer --auto-index on: search | ask | hotspots | dead-code
    (time-stale + content-hash drift + full bootstrap)
  → MCP search already includes --auto-index (≡ CLI search --auto-index; 0134)
    (120s MCP spawn ceiling — large/cold repos: explicit index first)
  → verify --auto-index only repairs test_mapping for --scope fast (not general index)
  → else: ledgerful index --incremental   # or --full if never indexed / mega-batch

Continuous local session?
  → ledgerful watch   # foreground; mega-batch safe

Overnight / heavy graph warm?
  → schedule setup-nightly   # opt-in; analyze-graph; no auto-scip

Precision reference edges?
  → explicit index --auto-scip / --scip <path>   # never idle

About to scan --impact?
  → refresh first (doctor/check/index); scan has no --auto-index
```

## Defaults after `init`

Bare `init` starts **no** watcher and installs **no** nightly schedule.
`init --operator-pack` may install nightly if it is missing. There is
still no watcher from init. Background work is always user opt-in.
