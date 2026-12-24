# Semantic Search

> Code-chunk embeddings over a local vector store (`snippet_embedding` in
> CozoDB). Requires a **configured embedding backend** — Ledgerful does not
> ship or download a model. See also `src/semantic/` module docs.

## What this is

`ledgerful search --semantic` and the semantic path of `ledgerful ask` rank
AST-chunked code snippets by cosine distance to a query embedding. Embed text
starts with a grain header (`fn name` / `Type.method`); declaration-only Rust
`mod x;` is not a chunk. Results are only as meaningful as the embedding model
behind `local_model.base_url` (or `local_model.embedding_url`).

This is a **capability that can be off**:

- Unconfigured is a **valid, supported install state**.
- Absence of semantic matches must never be read as “the search ran and found
  nothing” when the backend was not configured or was unreachable.

## Requirements

| Item | Config key / command |
|------|----------------------|
| Embedding server URL | `local_model.base_url` or `local_model.embedding_url` (a server on another machine must be named by the host; see [installation](installation.md)) |
| Model name | `local_model.embedding_model` |
| Dimensions (optional; probed when 0) | `local_model.dimensions` |
| Inspect without writing | `ledgerful index --semantic-dry-run` |
| Populate / refresh the index | `ledgerful index --semantic` (**only after** the backend is configured) |
| Force full rebuild | `ledgerful index --semantic --full` |

`ledgerful config models --embeddings off|local` sets this for every project on
the machine, above the project keys; see
[installation](installation.md#models-on-this-machine).

There is **no** `--print-semantic-config` flag. Use `--semantic-dry-run`.
`--semantic-dry-run` is its own clap flag (not `index --semantic --dry-run`).
It opens Cozo read-only and does not embed, drop, or recreate the store.

**Grain:** `current_vector_count` is `snippet_embedding` **rows** (function-grain
chunks). `stored_vector_file_count` is distinct vector `file_path` values.
`current_file_count` is `semantic_file_hash` rows. Those three numbers can
differ without corruption. `embedding_dimensions` is preferred width
(configured > probed); `stored_dimensions` is the column width when known.
`embedding_model` is set in configuration. Stored vectors do not carry the model
identity. After changing models, run `ledgerful index --semantic --full` even
if the models have the same width. A store previously populated by a backend
that returned out-of-order embedding indices also needs this full rebuild.
Orphaned stored
paths vs the current semantic walk are named on `index --check`; the search/Ask readiness overlay only stats stored paths (stale means a stored file no longer exists, 0537); missing hashes (walk files
not yet hashed) are named and are not stale.

## Indexing mode & progress

Warm detection uses the **vector store row count** (`vector_count > 0` after
setup and foreign purge), **not** hash-table presence alone. Dimension-mismatch
recovery and some migrations can leave `semantic_file_hash` rows while
`snippet_embedding` is empty — those stores are treated as **cold** and full-
bootstrap so the index never silently stays empty.

| Flags | Store state | Effective mode | reason |
|-------|-------------|----------------|--------|
| `--full` (`-f`) | any | full | `--full` |
| `--incremental` (`-i`) without `--full` | any | incremental | `explicit-incremental` |
| neither | warm (`vector_count > 0`) | **incremental** | `auto-incremental` |
| neither | cold (`vector_count == 0`) | full | `cold-store` |

- **Width change:** `index --semantic` recreates `snippet_embedding` at
  preferred width (configured > probed) when stored differs, wiping stored
  vectors and `semantic_file_hash`. Query/Ask never do this. After the wipe,
  the run is `cold-store` / full.
- **First populate / cold / post-dim-wipe empty vectors:** bare
  `index --semantic` full-bootstraps automatically (`cold-store`).
- **Warm delta:** bare `index --semantic` re-embeds only changed files.
  File hashes include embed-text grain id `fn-name-v1`, so a formula
  change invalidates every hash and refreshes on the **next**
  `index --semantic` (query/Ask keep ranking pre-header vectors until
  that run). Hash-current files with zero snippet rows still re-process
  unless the chunker produces zero chunks (declaration-only `mod x;`).
  A file that reads but fails to chunk is reported by cleanup outcome: rows cleared
  because the stored hash was absent or different (0545) lose their snippets and hash,
  so `index --check` stops reporting them drifted and the next run re-processes them;
  a file whose stored hash still matches the failing content keeps its index and is
  normally **skipped** by later incremental runs (`index --semantic --full` or a
  content change retries it), except that a hash-current file with zero stored
  snippets is re-processed on every run unless the chunker produces zero chunks
  (declaration-only `mod x;`); a cleanup failure keeps the file drifted and is
  re-processed next run; if the stored-hash lookup fails during chunk-failure cleanup,
  rows are kept and counted as unchecked, one aggregate WARN is printed, and
  `index --check` keeps reporting drift until a later successful run. Preserved rows
  are not fresh: search/Ask can return snippets for content that changed until a later
  successful lookup and chunk. A read failure (file unreadable) never clears rows
  (0545). The progress line reports the per-outcome classes described under Progress
  below.
- **Lookup failures on the warm path (0553):** a lookup error during warm
  candidate discovery reprocesses that file with debug-only detail and no
  `lookup_unknown` count or WARN; it never aborts discovery. Persistent lookup
  failures can therefore repeat parse/embed work for every candidate on each warm
  run (the fail-open snippet-presence check included). The aggregate stderr WARN
  counts chunk-failure cleanup unknowns only, and a warm-path lookup error adds
  no JSON field.
- **Force rebuild:** `index --semantic --full` always wins over `-i`.
- **After the repository is moved or renamed:** run `index --semantic`. It removes
  the keys of the old folder and indexes what is then missing. When every hit of a
  search is such a key, `search --semantic` says so and names this command.
- **Interrupted runs:** files are embedded in portions of at least 512
  snippets, whole files only, and what is ready is saved in one transaction after 10
  seconds or 4,096 snippets, when the next portion is ready. After an error of the
  model server, Ctrl+C or a kill, the saved files stay, the other files stay as
  they were, and the same command goes on with what is missing. On an error the
  command exits non-zero and says how many files of this run are saved.
- **Interrupted `--full`:** `--full` first forgets all file hashes, so that no file
  counts as done before this run has saved it, also after a change of the model.
  Old vectors stay searchable until their file is replaced. The next `--full` with
  the same `embedding_model` and width continues the unfinished one; any run that
  completes ends it. A plain `index --semantic` also finishes the missing files.
  If the model behind an unchanged name was swapped during an unfinished run, run
  `index --semantic`, then `--full`.
- **Progress:** interactive TTY keeps indicatif parse/embed bars + HNSW spinner.
  Non-TTY / agent runs (`CI`, `LEDGERFUL_NON_INTERACTIVE`, non-TTY stdin) emit
  product phase lines and throttled counters on stdout (mode early, parse,
  embed, HNSW, complete, plus one line when files failed to chunk) — not tracing
  INFO (which default human QUIET hides). That chunk-failure line reports the
  per-outcome breakdown on **stdout** — cleared / cleanup failed / kept /
  unchecked — for the files that failed to chunk; 0553's aggregate lookup WARN
  stays on stderr.
- **Machine mode:** `index --semantic --json` suppresses all human progress;
  success prints **one** final JSON object (`schemaVersion`, `mode`, `reason`,
  counts, `upToDate`, optional `purgedForeign` / `hnswRebuilt` / `chunkFailedFiles` /
  `chunkFailureOutcomes`). `chunkFailedFiles` remains the total in-root chunk-failure
  count; the additive `chunkFailureOutcomes` object (`cleared`, `keptCurrent`,
  `cleanupFailed`, `lookupUnknown`) accompanies it, and the four integers sum to it.
- **HNSW rebuild:** a run with at least `semantic.hnsw_rebuild_threshold` new
  snippets (default 500) drops the HNSW index before its first write and builds it
  once, over the **whole** relation, at the end. Until then queries compare with
  every vector. After a kill the next command that writes the store builds a
  missing index. The
  announce line uses total store size (existing + new), not batch-only undercount.
  The rebuild itself takes seconds, also for tens of thousands of snippets;
  most of the time of a first run goes to the embedding model.
- **One rebuild after an update:** the first `index --semantic` on a store of an
  older release builds its vector index again, also when no file has changed.
  `search` and `ask` never do that and work before it as well.
- **Exact results:** up to about 50,000 snippets a query compares with every
  vector. Larger stores use the approximate graph search.

## States (backend × index)

Backend health and index emptiness are **orthogonal**:

| Backend | Index | What you see |
|---------|-------|--------------|
| **Not configured** | any | Configure `local_model.base_url` / `embedding_url`. Inspect with `--semantic-dry-run`. **Never** “run `index --semantic`” alone — that cannot populate a meaningful index. |
| **Unreachable** | any | Check the model server at the configured URL. |
| **Ready** | empty | Run `ledgerful index --semantic` to populate (auto full when cold). |
| **Ready** | populated | Semantic ranking runs; “no matches” means the query found nothing, not that semantic search was skipped. |
| dimension mismatch | — | Query does not recreate the index. Set `local_model.dimensions` to match the stored embeddings, or re-index after confirming the embedding model. |

### Ban the absence claim

Surfaces must distinguish:

1. **Semantic search did not run** (not configured / unreachable) — fallback copy says so.
2. **Semantic index empty** (backend ready, no vectors) — remediate with `index --semantic`.
3. **No semantic matches** (backend ready, index populated, query returned nothing).
4. **Semantic search failed** (backend ready, but embed/query errored) — say **failed** with a short error and fall back to BM25/`ask` non-semantic context. Never claim “no matches.”

Never collapse (1), (2), or (4) into “no semantic matches.”

A ranked `--semantic` hit with no inspectable preview names why
(`fileUnreadable` / `symbolNotInFile` / `previewWindowEmpty`) — never a
bare `(source unavailable)` placeholder.

## What happens without a backend

- `ledgerful index --semantic` **refuses** with a message naming the config key
  to set. It does **not** write zero vectors.
- `ledgerful search --semantic` warns with the not-configured message and falls
  back to BM25. It does **not** recommend `index --semantic` until a backend is
  ready.
- `ledgerful doctor` reports `Embedding Model: Not configured` (including the
  partial case where only the model *name* is set). That counts as a doctor
  failure for the advertised capability.

## Legacy zero-vector rows

Older versions could store all-zero embeddings when `index --semantic` ran
without a backend. Those rows are **detected and reported** (count + remediation);
they are **not** auto-deleted. Query time excludes zero-magnitude stored vectors
so ranking remains useful once a real backend is configured. To replace junk
rows: configure the backend, then re-run `ledgerful index --semantic --full`
(or bare `--semantic` when the store is empty / cold).

## Work-root isolation

Semantic keys are **work-root-relative** (slash-normalized, e.g. `src/foo.rs`).
Linked worktrees that share a tree intentionally share the same relative keys
and may share `state_dir` (see worktree layout / 0108).

| Guarantee | Behavior |
|-----------|----------|
| **Write** | New `snippet_embedding` / `semantic_file_hash` keys are relative to the active work root. |
| **Read** | `search --semantic`, `ask` semantic context, and semantic hotspots drop foreign absolute / out-of-root keys even if the store still holds legacy poison. |
| **Prune** | Full and incremental `index --semantic` purge foreign keys from both relations. |
| **Honesty** | Envelope `search --json` may include `semantic.filteredForeignCount` when foreign hits were filtered (omit when zero). Residual count is **envelope-only** — not present on `--json-lines`. |

**After upgrade or moving the repo to a new absolute path:** old absolute keys look empty / filtered until you run `ledgerful index --semantic` to purge leftovers and write relative keys. Do not interpret residual empty results as “no matches” without checking that the index was rebuilt under the new root.

**Do not share `LEDGERFUL_STATE_DIR` across unrelated repos.** Relative keys can collide (`src/main.rs` from repo A vs B). Linked worktrees of the **same** tree are fine; multi-root semantic federation is not productized on the default path.

## Related

- Signature honesty precedent: `docs/Signature-Diff.md` (coverage table; ban on
  overstated absence claims).
- Doctor availability helper: factored for extension by optional toolchains
  (track 0095) — optional absence must not land in `DoctorReport.tools`.
