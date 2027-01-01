# Ledgerful Features

Ledgerful is a local-first engineering intelligence engine. It combines structural code analysis, historical provenance, and probabilistic modeling to provide deep insight into repository changes.

## 1. Transactional Change Intelligence (The Ledger)

Ledgerful treats architectural changes as atomic transactions, maintaining a permanent record of design decisions and intent.

*   **Transaction Lifecycle**: Start, commit, rollback, or execute atomic changes with metadata (`category`, `summary`, `reason`). Rollbacks are auditable and require an explicit intent note.
*   **Enforce lifecycle integrity (0074)**: Under `gate.mode = enforce`, post-commit promote failures retain PENDING + `pending_hook_tx` (`promote_failed`) instead of destroying the trail; next commit-msg / `ledger status --exit-code` / `doctor` surface `PROMOTE_ORPHAN` / `HEAD_UNCOVERED` until recovery. Adaptive trivial bypass and TUI Skip write durable `[SKIPPED]` coverage rows (Unverified, never Verified). Recovery: `ledger recover-orphan --promote` or `--abandon --reason "..."`. Promote always sets Unverified (or None for TRIVIAL) — never phantom Verified. **Client-hook ceiling:** local hooks are outrun by `git commit --no-verify` and `core.hooksPath`; green hooks ≠ unbypassable shared control (CI/remote still required). See `docs/lifecycle-integrity.md`.
*   **Hook / ledger provenance SoT (0122, cardinality 0557)**: commit-msg starts no second transaction when a bare-UUID `Ledger:` or `Ledger-Tx:` line resolves to a live COMMITTED transaction, to the committed-entry fallback (ledger entries and no transaction row), or to a PENDING id, and also when there is no such line and exactly one PENDING is open. One PENDING links only in that no-reference case, or when the reference resolves to that PENDING. The linked row keeps its stored `transactions.source`. COMMITTED here is the transaction status or the committed-entry fallback, not `verification_status = verified`. An unknown, missing, or `ROLLED_BACK` reference falls back to a new `HOOK` row when files are staged, even when one PENDING is open. A `ledger commit` followed by a git commit with no such line, while nothing is PENDING, keeps the CLI row and adds a `transactions.source = HOOK` row. That pair is one edit recorded twice. The rows stay. The hook row is Unverified unless its risk is TRIVIAL, in which case the status stays null. The CLI row keeps the null status the normal `ledger commit` path writes. Same summary is not two verified changes and is not a merge key. Binary-only PATH upgrade. Several open PENDING rows and no message id still fall back to hook intent capture. See `docs/lifecycle-integrity.md`.
*   **Garbage Collection**: Identify and prune TTL PENDING transactions via `ledger gc --stale` / `--orphans` (same selector). Promote-failed and HEAD-matching hook sidecars are GC-ineligible; use `recover-orphan` instead of silent delete.
*   **Drift Detection**: Automatic detection of "unaudited drift" (changes made outside of a transaction).
*   **Reconciliation & Adoption**: Transition drift into formal ledger entries or adopt it as part of an active transaction.
*   **Token-Level Provenance**: Attribution of specific symbol modifications (functions, classes) to ledger transactions.
*   **ADR Generation**: Export architectural decisions directly from the ledger into MADR-format Markdown documents. Decisions of projects linked with `federate` are left out.
*   **Ledger Search**: Full-text search (FTS5) across all historical transactions and design notes. Human search tables are width-aware (short committed timestamp, column bounds).
*   **Security boundaries operator envelope (0359)**: `security boundaries` leads with `@id` → route, source file, and `enforcement: none` (not a live PDP). `--json` adds `schemaVersion` 1 / `kind: securityBoundaries` / compact `links[]`. Graph URNs stay under `boundaries`; REST `{meta, boundaries}` is unchanged. When a unique product mount is known, CLI `links[].path` is that mounted path.
*   **Windows-safe human tables (0181)**: Premium human tables (`hotspots`, `timings`, `ledger search`, impact summaries, …) auto-select **ASCII** borders and plain icons when Windows console OutputCP ≠ 65001 (or stdout is non-TTY); UTF-8 rounded borders otherwise. Residual human chrome (doctor marks/bullets/rules/trailers, schema lock cell, security caption arrows/dashes, setup banners, staleness arrow) follows the **same** style. Overrides: `LEDGERFUL_TABLE_STYLE=ascii|utf8|auto`, `LEDGERFUL_TABLE_ASCII=1`, `LEDGERFUL_TABLE_UTF8=1` (`STYLE` wins over simple flags; if both simple flags set, ASCII wins). Icons of a "Nerd Font" are printed only with `LEDGERFUL_NERD_FONT=1` and UTF-8 style (0888). `NO_COLOR` is color-only and does not force table ASCII. JSON/machine paths stay UTF-8 (data is not ASCII-substituted).
*   **Ledger Federation**: Securely export and sync ledger entries across sibling repositories for cross-repo provenance. **Not** the same as Team Sync (`ledgerful sync`). When two Live cache rows share a path, presented `lastScanned` is the later *parsed* RFC3339 instant (lexicographic max is not enough when fractional width or offset spelling differs).
*   **Service topology inspectability (0356 / 0397 / 0428)**: persist inventory still follows `coverage.enabled` (not a working-tree diff). On a gated persist-empty tree, default `services list` fills from a non-writing preview (`preview: true`; human title `Service topology preview (not persisted)`). `--preview` remains and never writes `service_name` or coverage. Kind-token names (`BUILDER` / `METHOD_CALL` / `TEST` / `DECORATOR` / `APP_METHOD`) are omitted unless declared. Zero-`api_routes` inferred directory names are omitted unless `--include modules`. `--full` lists up to 200 files per service. Surfaces stay persist-`service_name` readiness. Gated truly-empty names declared `[services]` and does not print a header-only table.
*   **Federation export preview (0355)**: `federate export --dry-run` prints a bounded human summary (no mixed JSON banners). `--json` emits `schemaVersion` 1 `kind: federateExportPreview` with HEAD and omit-empty line; `--limit` (default 200) pages the preview only. `federate export` / `--out` still writes the full `schema.json` 1.1 file. Empty preview next is `ledgerful scan --impact`.
*   **Team Sync [Beta — opt-in shared-folder v1]**: Opt-in encrypted ledger entry bundles between developer devices (`ledgerful sync`). Default feature surface; runtime `[sync].enabled = false` forever until you opt in. Pairing (0111), secure transport/apply (0112), and setup checklist / status next-action / gated enable (0113) are real. `sync cursor` explains Hybrid Logical Clocks without inventing wall-clock lag; uninitialized human cursor names `notInitialized` and `Next: ledgerful sync init`. `sync::run` appends JSON-line events to `sync.log`; `sync verify --json` emits a closed verdict; human verify failures prefix that verdict on stderr. Not default-on, not cloud SaaS, not CRDT. See `docs/team-sync.md`.
*   **Cryptographic provenance (v2)**: New commits sign a domain-separated 14-line payload (`sig_version:2`) that binds entity, author, risk, origin, change_type, entry_type, is_breaking, and related_tickets in addition to the legacy five fields. Historical `sig_version=1` rows dual-verify. `intent.trusted_public_keys` pins keys; empty pin list yields `VALID (unknown key)`. `require_signing` / `--strict-signatures` fail closed on unsigned LOCAL rows.
*   **Signing hygiene (0125)**: `doctor` warns on empty pin / `min_sig_version=1` with structured `remediation` (exact next commands). Follow those lines: pin = identity allowlist (not free-text truth). `ledger re-sign --all` upgrades LOCAL legacy `sig_version` rows (and repairs invalids); `ledger re-sign --all-invalid` is key-repair only. Preview with `--dry-run`, mutate with `--yes` (WAL backup + maintenance audit).
*   **Execution assurance (0555)**: Executed `verify --json`, `verify --json --dry-run`, and MCP `verify_plan` add nested `executionAssurance` (`schemaVersion` 1). It says whether command results were recorded, whether a recognized test command was attempted, and that case counts, affected-test completeness, and exclusions stay unknown. `testCasesRun` is JSON `null`. `results recorded` is not pass wording. `runner reported no tests` names a nextest exit 4 and does not detect an excluded profile. This packet is not `verifySignatures.assurance`. Root `schemaVersion` stays 1. Package stays `0.2.17`.
*   **Selection evidence (0600)**: Executed `verify --json` and `verify --json --dry-run` add an optional nested `selectionEvidence` packet (`schemaVersion` 1). It states how the run was assembled (`basis`, for example `scoped-selection`, `fallback-full`, `explicit-steps`), whether prediction ran, how fresh the cached impact report was, and per planned step whether it was only planned, passed, failed, not run, or unknown. `passed` means exit 0, not that a test case ran, and the packet never claims selection soundness (`selection-soundness-not-established`). It is not `executionAssurance` and not a field of `GET /api/verify/health`. Root `schemaVersion` stays 1.
*   **Signature / chain verify exit codes** (`verify --signatures` / `--chain`): **0** all valid · **1** INVALID signature, version reject, entity_normalized mismatch, or chain break · **2** reserved (trusted-key policy) · **3** UNSIGNED under require/strict. Entries that came from a paired device by team sync (`PEER`) are checked too: a changed one is invalid (exit **1**) and is named with its device. `ledger status --verify-signatures`, which the Git hooks run, names it and does not fail on it. The local rules (`require_signing`, `min_sig_version`, pinned keys) are not applied to them. Entries that cannot be checked (copies from linked projects, synced entries without a signature or without their author) count as `federated-skip`, are not failures, and a run that finds no damage ends with how many there are and why. `--json` emits `kind: verifySignatures` with separate **signatures** (validity + trust), **chain** (breaks / extra-genesis / omit-empty stored `head` `{signatureValid, hashMatch, lengthMatch}`), and **checkpoint** (only with `--against-export`) dimensions — extra-genesis is a chain fact, not invalid crypto. `--json --signatures --chain` with only unsigned-required failures stays exit **3** (`ok: false`) when the chain is structurally intact (`breakCount` 0, stored `head` all-true if present, checkpoint pass-or-absent). Stdout JSON is the machine contract; stderr may still show the first unsigned `exit 3` line if a later structural break wins. Checkpoint `match` and `extends` stay exit **0** (`ok: true`); `diverges` / `exactMismatch` / `exportSigInvalid` stay exit **1**. This reports; it does not repair historical chain breaks. `verifySignatures.assurance` is always present. `ok: true` with `unpinned` is not a trusted pin. `assurance.chain: notRequested` is not a failure.
*   **Chain Integrity**: Each committed ledger entry carries a `prev_hash` linking it to the prior chain head, and a signed `chain_head` row binds the latest entry hash, genesis boundary, and chain length. `ledgerful verify --signatures --chain` validates the chain end-to-end and reports the exact break location. The chain verifies the integrity and continuity of the presented chain; detection of rollback to an earlier valid state requires an independently retained chain head. **Operator path:** `ledgerful export head` writes a thin `chain_head.json` checkpoint (or `--stdout` / `-o -` for pure pretty JSON); `ledgerful verify --signatures --against-export <path>` compares against a SOC2 zip **or** bare JSON with **checkpoint (extends-or-equals)** semantics by default (`--exact` restores full snapshot equality). See `docs/chain-checkpoint.md`. This is not local immutability.
*   **Demo Command**: `ledgerful demo [--keep] [--output <dir>]` creates a synthetic invoice-service repo and drives it through the real hook flow (init, 5 commit cycles, verify, export) producing real Ed25519-signed entries from an ephemeral keypair, ending with a self-identifying DEMO SOC2 evidence export. Fully offline, ~15-30s warm path, cleans up by default (`--keep` to inspect). **Honesty:** demo runs in observe mode; promoted DEMO entries are **Unverified** until a bound `verify --tx-id` run — `CRYPTO VALID` proves signatures/chain integrity, not ledger verification_status Verified.
*   **CLI Evidence Export**: `ledgerful export evidence --profile soc2 [--out <path>] [--force]` produces the identical SOC2 evidence zip as the dashboard button, callable without the `web` feature. Path-safety applies (refuse `src/`, `.ledgerful/state/`, `Cargo.toml`; refuse overwrite without `--force`; symlink re-check). The evidence holds this project's own ledger entries only. Copies from linked projects (`federate`) are not in `ledger.csv`, the decision files, the control lens or any count. When some were left out, `index.md` says how many.
*   **Chain head checkpoint export**: `ledgerful export head [--out <path>] [--force] [--stdout]` writes the live chain head as bare JSON for periodic off-machine retention (default `./ledgerful-chain-head.json`). Use `--stdout` or `-o -` for pure pretty JSON on stdout (no SUCCESS banner; does not create a file named `-`). File-mode SUCCESS is a checkpoint write, not a verification (`verify --signatures --against-export`). Refuses unsigned heads when `intent.require_signing` is true; when `require_signing` is false may write an unsigned head with a warning. File mode keeps the same path-safety as evidence export. See `docs/chain-checkpoint.md`.
*   **Control-Scoped Evidence Export**: `ledgerful export evidence --profile soc2 --control CC8.1 --control "CC7.*"` appends an additive control lens (`control-lens/cover.md` + `index.json`) to the signed bundle without changing existing evidence payloads. Exact IDs and family wildcards are supported; unknown selectors are rejected. The manifest and signature are regenerated so they cover the additive lens files. See `docs/mappings/soc2.md`.

## 2. Impact Analysis & Risk Assessment

Understand the "blast radius" of any change before it is committed.

*   **Modular Enrichment**: 20+ specialized providers analyze changes across different dimensions:
    *   **Structural**: Symbol, import, and call-graph impact.
    *   **Temporal**: Coupling patterns derived from Git history (file-to-file co-change, not authors).
    *   **Complexity**: Cognitive and cyclomatic complexity hotspots.
    *   **Hotspot budget inspectability (0310/0353):** `hotspots budget`
        compares persisted `hotspot_history.score` (0–1) to an explicit
        threshold. Empty history is `NO_DATA`, not a vacuous pass.
        `--json` always names `dataset: hotspot_history`; on an empty
        snapshot it adds omit-empty `emptyReason: noSnapshot` and
        print-only `next: ledgerful hotspots --snapshot` (do not auto-run).
        `--fail` still requires `--threshold` or `[hotspots] budget_threshold`.
    *   **Contracts**: OpenAPI/Swagger contract risk matching.
    *   **Infrastructure**: Docker, Kubernetes, Terraform, and Helm manifest awareness.
        `deploy impact` classifies dirty default-glob manifests without flipping
        coverage. Disabled-by-config empty is only an explicit
        `coverage.deploy.enabled=false` under global on, and does not lead with
        “No deployment impact detected.”
        `index --incremental` writes `deploy_manifests` so a deploy-only
        repo (Dockerfile, no HTTP) can show gated `coverage.global`;
        `surfaces` empty `next` (`ledgerful index --incremental`) is honest.
        Catalog `data-models` ready matches default `data-models list`
        product scope; fixture-only is empty with
        `ledgerful data-models list --include-fixtures`.
    *   **Deploy impact inspectability (0358 / 0399):** `deploy impact` is a
        working-tree git-diff classify (Dockerfile, compose, Terraform,
        k8s globs) on product-default coverage (no `config set`). Explicit
        `coverage.deploy.enabled=false` under global on stays gated. It
        does not run the impact orchestrator. JSON always names
        `defaultPatterns` and `classifiers`. `--timeout` on `impact` is
        the overall emit budget (default 25s). Helm and CiWorkflow
        classify only when a user glob matches. Surfaces catalog deploy
        readiness still follows coverage flags plus indexed
        `deploy_manifests`.
    *   **Data-model extract inspectability (0357 / 0398):** `data-models list` /
        `impact` always name supported extractors (Rust persistence
        derives and rusqlite `Row` mappers, Go json-tagged structs,
        TypeScript entity/model-dir, Python model-path) and `notWired`
        limits (SQL migrations, C++ walker, JavaScript). Default list on
        a rusqlite product tree is a non-empty inventory. Product-empty
        copy does not claim SQL/migrations are extracted. `--changed` is
        dirty-path ∩ indexed models; field-level impact stays
        `unsupported`.
    *   **Observability**: Trace config drift and SDK dependency detection.
        Default `observability coverage` / `diff` fill from repo-root
        `observability/` OpenSLO (`kind: Service` + matching SLO) when
        persist is empty (`preview: true`; no graph write). `--preview`
        is the no-Cozo path. `[services]` overlay and surfaces catalog
        still need `index --analyze-graph`. Do not commit product OpenSLO
        on this engine tree; do not enable coverage to “see” data.
        `observability diff --json` is `schemaVersion` 1
        `kind: observabilityDiff` with relative `sourceFile`.
    *   **Affected HTTP flows (0118)**: Change-set `affectedFlows` over indexed route
        registrations (handler symbol / impl file / registration file / optional blast
        edges). A TypeScript or JavaScript handler written in place is listed as
        `inline_handler` when its text calls an edited function or a caller of one
        (0857). Surfaces: impact, change-context, `scan --pr`, and
        `endpoints --changed` (shared match library; report samples cap at 20,
        filter keys uncapped). Services with the same route each keep theirs: a
        route is method, path with its mount prefix, framework and registration file, and a compiled
        script counts with its TypeScript source (0858). Frameworks: Axum/Actix/Rocket, Gin/`net/http`,
        Express/Fastify, FastAPI/Flask — **route map, not** CRG call-chain traces.
*   **Knowledge Graph (KG)**: CozoDB-backed graph of structural and semantic links with Datalog reachability queries.
*   **Dependency Visualization**: `viz` command exports interactive HTML dependency maps with risk heatmaps.
*   **Graph interchange**: `graph export` writes the Cozo knowledge graph as GraphML or Cypher. This is not `ledger graph`.
*   **Graph path**: `graph path --from ID --to ID` prints the directed fewest-hop chain on stored edges. This is not `ledger graph`.
*   **Symbol ids**: a symbol's node id is `urn:ledgerful:symbol:<file>::<qualified name>`. `graph path`, `graph export --entity` and `viz --entity` also take a plain name when exactly one symbol has it, and otherwise list the candidates.

### Which Flask and FastAPI routes are read (0882)

The routes are read from the syntax of each Python file, one file at a time. A route is a decorator `@object.call(..)` on a function or method. These forms are read:

- **The object** is a plain name that the file makes with `Flask(..)`, `Blueprint(..)`, `FastAPI(..)` or `APIRouter(..)` (also `flask.Flask(..)`, `fastapi.APIRouter(..)`), or a parameter with one of these types. The names `app`, `router`, `api_router`, `bp` and `blueprint` also count when the file does not say what they are: the framework is then the one of the two that the file imports, and with neither or both, `.route` is Flask and the rest FastAPI.
- **The call** is `route`, `get`, `post`, `put`, `delete` or `patch` for Flask, and `get`, `post`, `put`, `delete`, `patch`, `head`, `options`, `trace` or `api_route` for FastAPI. There is one row for each method and each decorator. `methods=` of `route` and `api_route` is a list, tuple or set of strings; without it the method is GET.
- **The path** is the first argument, `rule=` (Flask) or `path=` (FastAPI), written as one string, also a raw string, but not an f-string and not one with a `\` escape.
- **The mount prefix** is `url_prefix=` of the `Blueprint`, replaced by that of `register_blueprint(.., url_prefix=..)`, or `prefix=` of the `APIRouter` with that of `include_router(.., prefix=..)` in front, also through a second router. A name that is registered or made with two different prefixes, or with a prefix that is not a string, gets none. So does a blueprint that is registered on a blueprint, a name that the file also binds to something else, such as a parameter, and every blueprint (or router) of a file that registers one through such a name, for example a loop variable.

- **A mount in another file** is followed (0889) when a file imports a router with `from a import x` or `import a.b as c` and gives it to `include_router` or `register_blueprint` (`x`, `x.router`), and the import leads to one file of the project. The router is a module variable that is bound once, and it is not registered in its own file (or it is on a router that is). Mounts through several files add up. A `url_prefix` of `register_blueprint` replaces the prefix of the blueprint; a blueprint registered on a blueprint that another file registers with a `url_prefix` gets no prefix from other files. A route gets no prefix from other files when two mounts give different prefixes, when a prefix is no string, when a mount is made in a loop over a list, or when the mounts form a circle. It then keeps the prefix of its own file. A mount in a test file counts only for routers in test files.

Other forms are not read, and their routes are missing or have no prefix. Examples: `add_url_rule`, `add_api_route`, `websocket`, class based views, an object that is an attribute (`self.app.get`), a path that is built (`PREFIX + "/x"`), `app.mount` of an application, a router that another file takes from a module that only imports it again (`__init__.py`), and a loop over a list that is a variable. A route with a prefix has `mountProvenance` `nest`, one without has `unknown`.

### Which Axum routes are read (0881)

The routes are read from the syntax of each Rust file, one file at a time. These forms are read:

- `.route("/path", ..)` with the path written as a string, also a raw string, but not one with a `\` escape.
- A method router that starts with `get`, `post`, `put`, `delete`, `patch`, `options`, `head`, `trace` or `any`, written as `get(..)`, `routing::get(..)` or `axum::routing::get(..)`, and every such method that follows it (`get(list).post(create)`). Each is one route with its own handler. `any` is listed as `ANY`. `layer`, `route_layer`, `with_state` and `fallback` add no route.
- The handler is a name or a path, also with type arguments (`list::<S>`). A closure or another expression is listed as `unknown`.
- `get_service(..)` and the like: a route of that method, handler `unknown`.
- `on(MethodFilter::GET, handler)` with one constant of the methods above.
- Actix `.route("/path", web::get().to(handler))`, listed as `Actix`.

Within one file the mount prefix is set as follows: a router in a `let` variable or written inside the `nest` call, or one that a free function of the file returns, also in `Ok(..)`, when every use of that function (test code aside) is a plain call such as `users()` and leads to the same place. A function that is called through a path (`admin::routes()` of an inline module, `self::routes()`) or given away as a value gives no prefix. Nested prefixes add up. The route `/` of a nested router is shown at the prefix itself (`/users`, not `/users/`), as Axum serves it. A router with two different places, or a place that the file does not say, has no prefix.

A mount of a router of another file is followed (0896), as in `.nest("/x", api::router())`:

- **The router** is what a free function at the top of its file returns, when no plain call in that file names the function and it is no test. Without these, its routes show only the prefix of their own file.
- **The call** is a path from `crate`, `self` or `super`, a path that starts with a `mod` of the file (not one with `#[path]`), or a name that a `use` of such a path brings in, also with `as`. The arguments of the call do not matter. The value reaches `nest` or `merge`, or a function returns it whose return type names `Router`.
- **The module** of the path must be one indexed file, by the layout that Cargo uses. Mounts through several files add up.
- A route gets no prefix from other files when two mounts give different prefixes (`merge` gives an empty one), when a place before the router is no string or goes through a call that may change the router (`wrap(api::router())`), when it is mounted with `nest_service`, when the mount stands in a method, or in a function of an inline module that the file does not show being served, or when the mounts form a circle. It then keeps the prefix of its own file. A mount in test code counts for nothing: in a test file, in a test function, below a `#[cfg(test)]`, and in a module file that is declared only as `#[cfg(test)] mod harness;`.
- A mount in a function at the top of a file counts also when nothing calls that function or a feature leaves it out. So a router that only such a function mounts shows a prefix that the program does not serve.

A mount is not seen through the name of a crate (`my_app::api::router()` from `main.rs`), a glob import, a re-export, a path inside an inline module, or a router that a method or a macro gives. When a router is mounted in one of these ways and also in a way that is read, the route shows the one that is read.

Other forms are not read, and their routes are missing or have no prefix. Examples: `merge` of method routers, a method router in a variable, a path in a constant or `format!`, a renamed import (`get as g`), `MethodFilter` expressions, `CONNECT`, a router from `let (a, b) = ..`, and macros that register routes.

### Which Express and Fastify routes are read (0884)

The routes are read from the syntax of each JavaScript and TypeScript file, one file at a time, in CommonJS and in modules. These forms are read:

- **The object** is a name that the file makes with `express()`, `express.Router(..)`, `Router(..)` or `new Router(..)` of the package `express`, or with the function of the package `fastify` (`Fastify(..)`, `require("fastify")(..)`, also with `await`, also after `.withTypeProvider<..>()`). The function can come by `import` or `require`, destructured or renamed. Also: a parameter or variable with the type `FastifyInstance`, or `Express`, `Application`, `Router` or `IRouter` of `express`; the first parameter of a function with a type `FastifyPlugin..` of `fastify`; and the first parameter of a function that `register` of a Fastify object of the file gets. The names `app`, `router` and `fastify` also count when the file does not say what they are (`app` and `router` are Fastify when the file imports `fastify` and not `express`, else Express), and `server` in such a Fastify file. A name that the file gets from another package, such as an app of `hono` or an `axios` client, is no app.
- **The call** is `get`, `post`, `put`, `delete`, `patch`, `head`, `options` or `all` (listed as `ANY`) with a path and at least one handler, also one after the other (`app.get(..).post(..)`). For Express also `object.route(path)` followed by a chain of these. For Fastify also `route({ method, url, handler })`, with `method` as one string or an array and `url` or `path`, and a `handler` in the options of `get(path, { handler })`.
- **The path** is a string, or a template without `${..}`, without a `\` escape, that starts with `/` or is `*`; under a Fastify prefix it can also be empty. It can be an array of strings, with one row each.
- **The handler** is the last argument, or the last element when that is an array. A name is itself, unless the file gives it an object or array (`anonymous`), `a.b` and `a.b.bind(a)` are `b`. A function written in place, and anything else such as `wrap(list)`, is `anonymous`.
- **The mount prefix** within one file: `x.use("/p", .., router)` for a router that the file makes, and `register(plugin, { prefix: "/p" })` for a plugin that is a function of the file or written in place, also through several. There is none when two places give different prefixes, or when a place is no string, such as `use(base, router)`.
- **A mount in another file** is followed (0889) when a file imports a router or plugin of the project (`import`, `require`, `import * as x` with `x.router`, `import("./x")` in `register`) and gives it to `use` or `register`, and the import leads to one file. The other file exports it once: `export default`, `module.exports =`, a named export, or a Fastify plugin function that is exported so. An exported Express app counts as a router. Mounts through several files add up. A route gets no prefix from other files when two mounts give different prefixes, when a place before the router is no string, when the mount is on a router that the file neither exports nor mounts, or when the mounts form a circle. It then keeps the prefix of its own file. A mount in a test file counts only for routers in test files. An alias such as `@/` counts only when one folder can stand for it.

Other forms are not read, and their routes are missing or have no prefix. Examples: an object that is an attribute (`this.app.get`), the prefix of a router that a function returns (`app.use("/p", make())`), a path that is a name or is built, a router that is exported under two names or through an index file that exports it again, a plugin wrapped in `fastify-plugin`, `autoload`, `express-promise-router` and the like, and other frameworks such as NestJS, Next, Koa and Hono. A route with a prefix has `mountProvenance` `nest`, one without has `unknown`.

### Which Gin and `net/http` routes are read (0883)

The routes are read from the syntax of each Go file, one file at a time. These forms are read:

- **A Gin object** is a name that the file makes with `gin.Default()` or `gin.New()`, or with `x.Group("/p", ..)` of a Gin object; or a parameter, a package variable or a field of a struct of the same file with the type `*gin.Engine`, `*gin.RouterGroup`, `gin.IRouter` or `gin.IRoutes`. A field is read one step deep (`s.router`). A function of the file with one result, or with `(T, error)`, gives an object of its result type, and `new(T)` one of `T`. The package can be imported under another name. The names `r`, `router`, `engine` and `g` also count in a file that imports Gin and none of the other routers below, when the file does not say what they are.
- **A Gin call** is `GET`, `POST`, `PUT`, `DELETE`, `PATCH`, `HEAD`, `OPTIONS`, `Any` (ANY), `Handle("GET", path, ..)` with the method written as a string, or `Match([]string{..}, path, ..)` with strings, one row for each method. Also in a chain (`r.GET(..).POST(..)`) and on a `Group` or `Use` call (`r.Group("/v1").Use(auth).GET(..)`). The handler is the last argument, the ones before it are middleware. A call with only a path gives no row.
- **A `net/http` call** is `HandleFunc` or `Handle` with a pattern and a handler, on `http`, on `http.DefaultServeMux`, on a name made with `http.NewServeMux()`, or on a parameter, package variable or field of type `*http.ServeMux` or `http.ServeMux`. On another name or `x.name` only when the file imports `net/http` and none of `github.com/gorilla/mux`, `github.com/go-chi/chi`, `github.com/labstack/echo`, `github.com/julienschmidt/httprouter` and `github.com/gofiber/fiber`, the file does not say that it is something else, the pattern has a `/`, and nothing is called on the result.
- **The handler** is a name or `x.Name`, or a function written in place (`<func_literal>`). `http.HandlerFunc(f)` is `f`, and `gin.WrapF(f)` is `f`. Of another call around a `net/http` handler, it is the one argument, also through several calls, that is `http.HandlerFunc(f)` or a function of the file with the parameters `(http.ResponseWriter, *http.Request)`. Otherwise it is `<unknown>`, as is `handlers...`.
- **The path or pattern** is one string, `"..."` without a `\` escape or a raw string. The method of a `net/http` pattern is what stands before the first space, any name (`PROPFIND /dav/`). A Gin path on the engine itself is listed with its leading `/`.
- **The mount prefix** of a Gin route comes from the `Group` calls in the same function, joined as Gin joins them. A function of the file that takes a `*gin.RouterGroup`, `gin.IRouter` or `gin.IRoutes` gets a prefix when every call of it in the file gives the same one. A name with two different values, a `Group` whose path is not a string, a chain of more than 32 groups and a function that is also passed as a value give no prefix. So do methods, function literals and fields of these three types, since no call gives them one. `BasePath` is not read.

Other forms are not read, and their routes are missing or have no prefix. Examples: `Static*`, `http.StripPrefix` as a prefix, a path that is built, a group given to a function of another file or to a method, and the routers named above. The prefix is what this file says: another file can add to it. A route with a prefix has `mountProvenance` `nest`, one without has `unknown`.

### What the risk levels mean (0819)

`riskLevel` of `scan --impact` and `change-context` is the level of its strongest reason. Many reasons of one level never add up to a higher one. `riskReasons` lists the strongest first.

*   **low**: read the diff and run the tests of the edited files.
*   **medium**: also check the callers, settings or data named in the reasons, and run the tests that cover them.
*   **high**: something that the change breaks or touches is known to be used outside it, or a protected path was hit. Settle each named reason before the change goes in.

A change is high only for a named cause:

*   a protected path with a path weight of 0.75 or more;
*   a file that still imports a file that the change deleted or moved;
*   a file that still imports a name that a changed file no longer has;
*   a function or method whose signature changed shape while code outside the change that is no test still uses it, or one visible outside its file (`pub`, `pub(crate)`, exported) that was removed while a function outside the change that is no test still calls it;
*   consumers of a changed contract in another service, or a critical observability signal;
*   ten or more weighted production files together with a medium reason about code. Tests, docs and lock files do not count here.

A removed type, data model or route is medium: the index does not hold who uses it. So is a removed function that other files use only outside their functions. A reason about an edited symbol, signature, route, data model or dependency of a file with a path weight below 0.5, such as `.md`, is at most low. A file that could not be read makes the change at least medium. A missing call graph never reads as "no callers". `policy check` and `scan --pr-diff` have their own rules.

**Entry points and handlers (0875).** A changed, removed or added `main` or route handler is named `Entry point ...` or `Handler ...` in `riskReasons`, in place of the line about its access. So a private one, which had no reason of its own, is now medium when changed. Which functions count is listed in `docs/agent-output-contract.md`. `scan --impact` and `impact` as text list the reasons below the risk level, the strongest first: eight, then the number of the rest (`--full` of `scan --impact` lists all).

**Test code (0824).** What a change edits in a test is low: read the diff and run the tests of the edited files. This holds for a test file, and for the test code of a Rust file where that can be told. It covers the reasons about symbols, entry points, handlers, code outside known symbols, private code, routes, data models, environment variables and configuration keys. A function that was removed, or whose signature changed shape, is high when a function outside the change that is no test still uses it, and medium when only tests outside the change still use it; the first line of `change-context` names such a user when this is its strongest reason. A removal or a new signature in test code is low only when nothing else can need it. That is so for a test that its runner calls by name: `test*` and `Test*` in Python, and `Test*`, `Benchmark*`, `Fuzz*` and `Example*` in a `_test.go`. It is also so for a function, not a method, when a complete call graph (`ledgerful index`) shows no user: a removed one in Rust and Python, and one with a new signature in Rust, Python, JavaScript and TypeScript. All else stays medium, because a user can be missed there: other functions, methods, types and constants, a function removed from a `conftest.py` (pytest uses a fixture by name), and every case where the graph is not complete or a limit may have cut the list of callers. Signatures of C, C++ and Java are not compared, so a function there with a new signature counts as edited. A call inside a macro of your own project is not seen. `Imports a file that is gone` and `Imports a name that is gone` keep their levels, also between tests. So do protected paths, dependencies, volume, temporal coupling and unread files. An environment variable that a production file also reads anew is judged by the production file. A test file lies in a `tests`, `test` or `__tests__` folder, or is one that a `spec` folder makes a test (0846), or is named like `test_a.py`, `a_test.py`, `tests.py`, `conftest.py`, `a.test.ts`, `a.spec.mjs`, `a_test.go`, `a_test.rs`, `tests.rs`, `a_test.cc` or `a_unittest.cpp`.

**A `spec` folder (0846).** A folder `spec` alone does not make a test, as it also holds product code. A file below it is a test when its name without the extension is `spec` or `test`, or ends with one of them after `.`, `_` or `-`, or ends with `Spec` or `Test` (`user_spec.rb`, `userSpec.js`; `latest.js` and `contest.js` are none); when it is `spec_helper.*` or `rails_helper.*`; or when a folder between `spec` and the file is `support`, `helpers`, `fixtures`, `factories`, `mocks` or `__mocks__`. For Rust, Go, Python, C and C++ files the folder says nothing. The `tests`, `test` and `__tests__` folders and the names outside `spec` are as before. `hotspots` still leaves every file below a `spec` folder out of its ranking, as it does by folder names of its own.

**Imports of gone files (0820).** A deleted or moved file is checked for files that still import it by path. JavaScript and TypeScript are read for `import`, `export .. from`, `require` and `import()` of a relative path, or of a module that `compilerOptions.paths` of the project matches (0825). Python is read for `import` and `from .. import`. Rust is read for `mod name;`. The reason is `Imports a file that is gone: b.js imports ./a`. An import that may fail on purpose is medium: inside a `try`, `with suppress(..)` or before `.catch(..)`. Nothing is said when the import can lead to another file, for a file that Git ignores now, for packages, for an alias that is not sure (see below), for a Python module that a package from outside can replace (a manifest names one like it, or changed too), and for `use` lines of Rust. Importers are read from the work tree, or from the head commit with `--base-ref`. `--paths` plans no edit, so it says nothing. At most five reasons are listed; when there are more, each says how many (`(one of 7)`).

**Imports of gone names (0821).** A file can stay while a name in it goes: a function, constant, class or type is removed, renamed or no longer exported. Each file that still takes that name gives `Imports a name that is gone: b.js imports LIMIT from ./a`, with level high (medium for an import that may fail on purpose). This is checked for relative imports and aliases of `paths` (0825) with `import { x }`, `import { x as y }`, `import x` (the name is `default`), `export { x } from`, `const { x } = require(..)`, `import type`, and Python `from a import x`. A file that only passes the name on is named, and the chain is not followed further. The list has the same limit and count as above.

A name counts as gone only when the version before surely had it and the version now cannot have it. Nothing is said when either version has a syntax error, or when the version now has `export *`, `export =`, a `module.exports` or `exports` that is not read in full (a spread, `require`, `Object.assign`, a computed key, the object kept under another name), `this` outside a function, or `eval`. For Python nothing is said when the version now has `import *`, `__getattr__`, `globals`, `locals`, `vars`, `setattr`, `delattr`, `exec`, `eval`, `__dict__` or `sys.modules`. A name that is still bound under a condition counts as there. A name that was bound only under a condition before is not looked for. `x: int` without a value binds nothing. `__all__` does not matter.

**Imports through aliases (0825).** Both checks above also read a module that `compilerOptions.paths` matches, such as `@/lib/a`, and name it as written: `Imports a name that is gone: src/b.ts imports LIMIT from @/lib/a`. The configuration is the `tsconfig.json`, else the `jsconfig.json`, of the nearest folder at or above the importer that has one, read from the same side as the importer. Comments, trailing commas and a byte order mark are allowed. `extends` with a relative path, also a list, is followed; own `paths` replace inherited ones. Targets count from `baseUrl`, else from the file that holds `paths`; a `baseUrl` that only a package in `extends` sets is not seen. An exact pattern wins, else the longest text before the `*`. For a gone file, the first target that had a file must be the gone one and no target may have a file now. For a gone name, all targets together must have exactly one file. Nothing is said when it is not sure: no configuration, one that cannot be read or parsed, `paths` that may come from a package named by `extends`, a target outside the repository or in `node_modules`, a target that a file still answers to, a change that touches a configuration in question, a module whose package name a `package.json` above the importer depends on, or a module of one word that only the pattern `*` matches. Not covered: `baseUrl` without `paths`, `references`, `include`, `files` and `exclude` of a configuration, aliases of Vite, webpack or Babel, `imports` of `package.json`, and workspace packages.

Some ordinary TypeScript and JSX is a syntax error for the grammar that reads it: a bare `&` in JSX text or in an attribute, `export type * from`, a list or type arguments behind `import("./x").Row` in a type, `typeof import(..)` as a type argument of a call, and `in` or `out` on a type parameter. Such a file is read a second time with the form replaced by neutral text of the same length, so line numbers and names stay as written. The second reading counts only when it has no error at all. Other forms that the grammar cannot read still count as a syntax error.

Not covered: uses through a namespace (`a.x`, `import * as ns`, `import a`), `import()`, `import a = require(..)`, members of a class or an object, Rust `use`, imports through a package name or an alias that `paths` does not hold, changed `.d.ts` and `.pyi` files, and names of a module with a `.pyi` beside it, or with a `.d.ts`, `.d.mts` or `.d.cts` when TypeScript imports it (two files answer, so nothing is said). A Python name that a submodule of the package can give is not reported. A name that is a type and a value counts as there while either is. In a `--base-ref` run, a changed file that differs on disk from the head is not compared.

The first line of `change-context` names the strongest reason and counts the others, for example `high: signature of parse_config changed, load_project still calls it (+12 more)`.

**Tests without a name (0833, 0835).** A test file counts as a test of a function and of its file also when the index cannot name the test (`FILE_USE`). A JavaScript or TypeScript test file does so when it uses the function outside any named function, such as in the callback of `test(..)`. A test file in Python, Go, Java, JavaScript, TypeScript, C or C++ also counts as a test of what a function or method in it calls or uses, when the index resolved that call, such as in a method of a `unittest` class or in a Go test of its own package. A Rust test file gives no such link, and a call that the index did not resolve gives none.

## 3. High-Performance Code Search & Navigation

Compiler-grade search and conceptual discovery.

*   **Trigram Regex Search**: Sub-millisecond regex discovery using Tantivy and custom Trigram pre-filters.
*   **Hidden `search-trigrams` (0352):** low-level content-trigram AND path list (hidden from root `--help`). Each argument is one 3-character content trigram — not `search` BM25 and not snippets. Human stdout stays one path per line; count/truncation/empty diagnostics go to stderr (or `--json` `kind: searchTrigrams`). Ordinary source search is `ledgerful search`.
*   **Unquoted multi-word `search` (0187):** `ledgerful search foo bar` joins tokens
    (`"foo bar"`) the same as quoted argv. Flags (`--json`, `--limit`, …) may appear
    before or after query words. Hyphen-leading tokens need `--`
    (`search -- --json`); shell quotes do not hide a leading hyphen from clap.
    Unknown flags stay clap errors. Not a query-language rewrite; `ask` still
    swallows post-query flags.
*   **Index freshness policy (three tiers)**: light continuous (`watch` + mega-batch safety), light
    on-demand (`--auto-index` on `search` / `ask` / `hotspots` / `dead-code` with time-stale
    **and** content-hash drift-stale, full bootstrap when never indexed), heavy scheduled/explicit
    (`schedule setup-nightly` → `index --analyze-graph`, or user `index --full` / `--auto-scip`).
    `verify --auto-index` is a **separate** `--scope fast` `test_mapping` refresh (not the shared
    drift/bootstrap path). `scan --impact` has **no** `--auto-index`. `ledgerful daemon` is an
    LSP **reader**, not an indexer. No idle SCIP / silent always-on reindex. See
    **`docs/index-freshness-policy.md`**.
*   **Dependency evidence (offline)**: `index --check --dependency-evidence [--json]` reports
    bounded native input freshness, recognized languages and stored relationship provenance without
    changing project state. Add `--dependency-scip-file FILE` to compare one canonical local artifact
    against its exact registered digest. Toolchain candidates report root markers and setup hints
    without running executables. Stored SCIP references have no individual artifact attribution.
    See the [packet contract](agent-output-contract.md#index---check---dependency-evidence---json-schema).
*   **Go calls (0863)**: `package.Function()` is linked to the function of that package, found
    through `go.mod` and the `package` line; a plain call stays in its folder. See
    `docs/Call-Resolution.md`, "Go calls".
*   **SCIP augment (optional)**: `index --auto-scip` / `index --scip <path>` run **after** the native
    call graph and add precise cross-file **reference edges** onto native `project_symbols` ids
    (`structural_edges` with `evidence=scip:ref`). SCIP does **not** write symbols, does not replace
    the native index, and is off by default. Requires a capable per-language indexer (capability
    probe, not PATH alone). Empty probe → `scip.status = unavailable` (not failed). See
    `docs/Call-Resolution.md`.
*   **Native language matrix**: tree-sitter structural indexing for **Rust**, **TypeScript/JavaScript**
    (`.ts`/`.tsx`/`.mts`/`.cts`/`.js`/`.jsx`/`.mjs`/`.cjs`), **Python**, **Go**, **C/C++** (single `Language::Cpp` via `tree-sitter-cpp` for `.c`/`.h`/
    `.cpp`/`.cc`/`.cxx`/`.hpp`/`.hh`/`.hxx`/`.h++`), and **Java** (`.java` only via
    `tree-sitter-java`). C/C++ floor: symbols (declarator-aware names), `#include` with stripped
    delimiters, same-file call edges (callee unwrap for templates / members; unique same-file name
    → resolved, overloads stay unresolved), complexity/hotspots. **Not** stack-graph / clangd
    fidelity; scip-clang is manual `--scip` only (not auto-generate). Java floor: types / methods /
    constructors named `<init>` / fields / enum constants, imports (including `static` and `.*`),
    same-file calls, and complexity. Java does **not** extract routes, models, or observability
    patterns, does not SCIP (`scip-java` is not wired), and does not resolve cross-file or
    cross-language calls. **Auto-on (no separate CLI flag):** registering those extensions on
    `Language::from_extension` also admits C/C++ and Java into daemon complexity diagnostics
    (`daemon/handlers.rs`) and the federated scanner language gate (`federated/scanner.rs`) — the
    same extension map, not an opt-in toggle.
*   **Semantic Discovery**: AST-based chunking and local vector embeddings for conceptual/natural-language code search.

## 4. Predictable Verification

Move beyond blind test runs with intelligent, data-driven verification.

*   **Predictive CI Gate Analysis**: Predict Continuous Integration failures locally before pushing, leveraging semantic similarity to historical failures.
*   **Probabilistic Reordering**: A Bayesian engine reorders local verification steps descending by failure probability when sufficient history exists, minimizing the time to first failure (fmt stays before clippy; scoped nextest shares history via a stable step key).
*   **Config provenance (0323 / 0342 / 0362):** `config verify` attributes file/env/default via `origin`/`location` (no secret values). Human unscoped names the four-section health catalog (Backend, Semantic, Ask, Gate) and clap next (`--verbose`, `config view --section`). Config-backed semantic concurrency rows emit origin; Auto/derived rows omit it; Inherited keeps `source: inherited` with file origin. Empty/whitespace TOML `base_url` origin agrees with `resolve_string` (no trim): whitespace is file, empty after an env miss is default and is omitted without `--verbose` (0614: the repository `.env` never supplies a URL). `config schema` names the source file and distinguishes declared-optional from unknown requiredness. Empty `.env.example` `KEY=` stays not required (0216). Human `config diff` prints reference paths. `config view` stays a redacted Config dump; unscoped human Next names `--section`/`--key` and `config verify --verbose`.
*   **Scoped Test Selection**: `verify --scope fast` uses the `test_mapping` index to run only the tests covering changed files via nextest filtersets. Quoted `-E '…'` and `-E "…"` filtersets (`test()` / `+`) prepare as Direct argv; unquoted `\` skips the next character (POSIX); unescaped unquoted metas still refuse. Changed non-code files (documents, templates, fixtures) that Rust tests embed via `include_str!` / `include_bytes!` / `include!` or read by literal path run the embedding tests too (bounded lexical lookup, 0549). A changed document, template, or fixture that Python, Go, or JS/TS names is refused. A literal helper path is one hop. A path built at runtime stays an accepted limit. On a Python project it runs `python -m pytest` on the present changed test files and the test files next to or mirrored for the changed `.py` files, found by name (a `tests/test_<name>.py` also counts for a module in a sub-folder when no other module has that name), and refuses with the files and a remedy when it cannot; it still does not run formatters, linters or type checks, and does not run the tests of other files that import a changed module. `--scope full` on a Python-only project runs `python -m pytest` over the whole project when it holds `test_*.py` or `*_test.py` files (letter case ignored), and a Python-only project with no such file gets no pytest step (the full plan is only the two whitespace checks, and the result line says that none of them is known to run tests). On a Go project it runs `go test` on the package directories of the changed `.go` files, found by name, and refuses with a remedy and, where applicable, the files or directories (the 6000-byte argument cap reports package and byte counts) when it cannot; it plans no formatter, linter, separate `go vet` command or separate type-check command (`go test` itself compiles each package it tests and runs a built-in subset of the vet checks), and does not compile or test the packages that import a changed package. `--scope full` on a Go-only project that holds a counted `.go` file also runs `go test ./...` over the root module; a Go-only project with no such file gets the two whitespace checks only, and nested modules are not covered. On a Node project whose `test` script is exactly `node --test` it runs `node --test` on the changed test files and the test files of the changed `.js`, `.cjs` and `.mjs` files, found by name beside them, in `__tests__` beside them and in the matching folder under `test/` or `tests/`, and refuses with the files and a remedy when it cannot; a source or test change on any other Node project (a build step, TypeScript under `node --test`, a `mocha` or `jest` script with anything added, or a `vitest` script with anything but `run` added) is refused with a Node-specific reason, while a change of only cheap documents (for example `README.md` or a file under `docs/`) still passes with no steps and a shared-infrastructure change starts the full plan; it runs no formatter, linter, type check or other test runner, and does not run the tests of files that import a changed file. On Windows and Linux, a Node project with exactly `mocha` as its test script, no pretest or posttest script, no Mocha settings and Mocha 11.0.0 through 12.0.3 installed in the repository root can run changed and name-matched test files. The check stops if it cannot establish that a test ran. On Linux, a Node project with exactly `jest` as its test script, no pretest or posttest script and Jest 28.0.0 through 30.5.2 installed in the repository root runs `jest --findRelatedTests` for each changed code file (at most 4) and passes only if Jest's own report shows that tests ran and none failed; Windows and macOS are refused. On a Windows host a Node project whose `test` script is exactly `vitest run` or `vitest`, with Vitest 5.1.2 or 4.1.12 installed in the repository root, runs `vitest related` for each changed code file (at most 4), declines before running anything when a Vitest or Vite settings file that Vitest looks up by name mentions `mergeReports` or cannot be read as text, has Vitest write a small run receipt that says whether it replayed saved results, stops a run that exited 0 with `Could not verify:` when no test actually ran, when the report or receipt is missing, unreadable or contradicts the exit code or itself, or when the receipt says Vitest replayed saved results (including through a setting hidden in another file) or that type checking or the file-module cache is turned on, and otherwise passes and says how many tests ran and that a quick check can miss some (see `docs/verify-performance.md`). `--scope full` on a Node project runs the two whitespace checks and the `lint`, `test:ci` and `build` scripts that exist, and without `test:ci` the `test` script when it is exactly `node --test`, `vitest run`, `jest` or `mocha` without Mocha settings (none of them when `package.json` cannot be parsed or the package manager is ambiguous). On a Deno project it runs `deno fmt --check` and `deno lint` on the changed script files and `deno test --cached-only` on the test files next to them, and refuses when it cannot find the tests. When mapping cannot scope, it **refuses** (exit ≠ 0) rather than silently running the full suite; shared infrastructure still falls back to full; operators can opt in with `--allow-full-fallback`. On a repository with no Rust project other than a Deno, Python, Go or Node project, fast scope refuses and points at `--scope full` and `[[verify.steps]]` (with `verify.mode = "explicit"`) instead of planning Cargo commands. The pre-push hook uses `--scope fast` (~33s vs ~6m20s for full).
*   **Transaction Provenance Binding**: Bind a verification run to a ledger transaction via `verify --tx-id <id>`, or let auto-binding attach it when running inside a `commit-msg` hook (detected via `COMMIT_EDITMSG` + `.git/index.lock`). Once bound, `/api/ledger/:txId` surfaces real `tests_run` and `flakes` counts for that transaction — not zeros.
*   **Failure Explanation Engine**: Generates concise, technical rationales for predicted failures using a local LLM backend.
*   **Dynamic Verification Plans**: Deterministic plans generated from a blend of explicit configuration (`mode = "explicit"`), stack-aware automatic policy (`mode = "auto"`), structural impact, and historical outcomes.
*   **Stack-Aware Auto-Policy**: When in `auto` mode, Ledgerful scans the workspace for supported stacks (Rust, Node, Deno, Python, Go) and seamlessly builds a robust verification plan. It infers test runners (npm, pnpm, yarn, bun, deno, cargo, pytest on a Python-only project that has test files, and `go test ./...` on a Go-only project that holds a counted `.go` file) and scripts without manual configuration.
*   **CLI step timeout**: `verify --timeout` is optional. Omitting it leaves each step's planned budget, including `[verify] suite_timeout_secs` on auto-plan `cargo test` / `cargo nextest` steps (built-in `DEFAULT_TEST_SUITE_TIMEOUT_SECS`, 400, when that key is absent). An explicit `suite_timeout_secs` replaces that built-in in either direction. An explicit flag is `min(planned, flag)`. Auto `--timeout 0` stays the 400-second ceiling. Fast empty-changes stays fmt 60 / clippy 400; the normal auto plan still stamps fmt at 400. A step that hits the cap is a JSON fail row (`exitCode` 124, `Step timed out after`) and later steps are not started. Manual command and `[[verify.steps]]` keep their own timeouts (omitted manual is 600 seconds; manual `0` is an immediate timeout row, not a disabled clock). Signature verify (`--signatures` / `--chain` / `--against-export`) ignores the flag. Full scope is not a 40-second guarantee.

## 5. Engineering Coverage & Self-Awareness

Deep visibility into the engineering context of the repository.

*   **Service-Map Derivation**: Infers service boundaries and cross-service dependencies from route/data-model topology.
*   **Data-Flow Coupling**: Flags call chains where route handlers and their data models co-change.
*   **CI Pipeline Awareness**: Detects and surfaces risk when CI configuration itself changes or co-changes with source code. `ci list` `triggers[]` records GitHub event names for children at the standard two-space `on:` indent even when the mapping value is inline (`push: {branches: [main]}`, `push: null`, `workflow_dispatch: {}`). Nested filter keys are not events. GHA `triggers: []` can mean no `on:` **or** an unrecognized shape (whole-line `on: {…}`, four-space children).
*   **ADR Staleness**: Flags retrieved architectural decisions that exceed age thresholds or lack recent updates.
*   **Command timings inner/flame (0364 / 0396)**: `timings --inner` groups spans by command and names uninstrumented time; capture ignores non-`ledgerful` tracing targets. `timings --flame` folds identical stacks and walks parent spans; the last field is exclusive milliseconds summed over `--days` (stderr legend; JSON `weight_unit` / `window_days`). Search records eight stage names. Historical tokio-class rows are not rewritten.

## 6. AI & LLM Integration

Ledgerful is "Gemini-ready," providing high-signal, sanitized context to Large Language Models.

*   **Local-First Backend**: OpenAI-compatible completions client for running models locally (e.g., via llama-server).
*   **Semantic Context Assembly**: Budget-aware assembly of structural, semantic, and historical context for prompts. Vector snippets are function-grain with `fn name` / `Type.method` in the embed text (declaration-only `mod x;` is skipped). `search --semantic` and `ask --semantic` resolve embedding dimensions from config, probe, or the stored index (never a 384 guess); Ask falls back to Tantivy when vectors cannot run. `index --semantic` recreates the stored width at the preferred dimension (destructive wipe + hash purge); query paths do not. Default **global** `ask` skips oversized gather for LLM-instruction / ping tokens; `--semantic` and one-word subsystem queries (`config`, `MCP`) still gather. KG neighborhood is not attached on mere clean-tree `is_global`. On a question that uses `--semantic` or asks about a definition or a concept, the neighborhood lists the direct callers and callees, with file paths, of the definitions that semantic search retrieved, read from the index in `ledger.db`: only links resolved to one definition, at most 50 shared between the hits, and the text says when the list is cut. When a global question retrieves nothing else, `ask` lists graph nodes whose label holds words of the question, those with more of the words first, at most `--limit` of them (`--no-kg-fallback` turns this off). A graph query that cannot run shows as `kgNote=failed`. The next `index --analyze-graph` removes the unused node text index of older stores. An unconfigured Ask backend on the skip path is a configure error (not `Note: no retrieved snippets`). Ask RRF counts a path once per list (first rank); `search_term_exact` locates full CamelCase / PascalCase identifiers after dual-emit. FTS stamp `code_tokenizer_v3` forces a one-time rebuild of existing v2 postings (`search` / `index`, not Ask).
*   **Modes of Assistance**:
    *   `analyze`: Detailed blast-radius and risk reasoning.
    *   `suggest`: Targeted verification and fix recommendations.
    *   `review-patch`: Deep reasoning code review with live diff context.
    *   `narrative`: Senior-architect risk narrative from structured analysis.
*   **Secret Redaction**: Automated sanitization of diffs and code snippets before they are sent to an LLM.

## 7. Platform & Tooling

Built for the modern developer's environment.

*   **Local-First & Offline**: All core features (including embeddings and search) work without external services.
*   **LSP Daemon**: Optional background server providing diagnostics, Hover, and CodeLens directly in your IDE. Default source install (`cargo install --path .`) omits `daemon` and `embed-spa`. Release `--all-features` embeds the SPA and includes LSP. The daemon **reads** the existing index and does **not** run as a background indexer (see `docs/index-freshness-policy.md`).
*   **Windows & WSL Resilience**: First-class support for Windows PowerShell and WSL environments.
*   **Health Diagnostics**: `doctor` command verifies toolchain health and environment readiness, including the active ask backend (Gemini Cloud vs Local). Doctor green ≠ index fresh.
* **Dead Code Pruning**: `dead-code --prune` interactively removes high-confidence dead-code *candidates* (heuristic evidence, not proof) with `inquire` prompts, wrapped in a pending ledger transaction for verifiable safety. It refuses to run unless the call graph is complete. A Rust method or trait-impl method is not scored as unreachable, and not offered, when a method call or `Self::` call without a known target has its name; neither is what such a method calls, directly or not. The same holds for implementations of a called method of a project trait, for `Drop::drop`, for possible foreign functions of C or C++, for free Rust functions that an unlinked plain Rust call names, and for what these call. Methods of scripts and of Python with the name of a call `x.name()` without a known target count the same way, and in Python also the special methods that Python runs by itself, functions with a decorator that can keep them, and overrides of a used or unknown method (`docs/Call-Resolution.md`, "Unused code in Python"). Default `dead-code` omits `tests.rs` files and `#[cfg(test)]` helpers. A stacked exact `#[cfg(test)]` still encloses. `--include-tests` restores them without a `noTestCoverage` factor.
* **Nightly Scheduler**: `schedule setup-nightly` installs a cross-platform nightly task (Windows schtasks / Unix crontab) that runs `git fetch` + `index --analyze-graph` (no `--auto-scip` by default) to keep the search/observability cache warm without workday file-lock contention. Opt-in only — not installed by bare `init`. `init --operator-pack` installs the task if it is missing.
* **Operator pack (0403)**: opt-in `init --operator-pack` fills product-default coverage/bridge keys and installs nightly only if missing. Bare `init` stays default-off (0186-A). Does not write Ask providers or run SCIP.
* **PR Scan Surface**: `scan --pr <range> --format json` emits a stable, versioned, deterministic PR diff report for CI integration. See `docs/pr-scan-schema.md` for the schema contract.

## 8. Capability matrix

| Surface | Shipped fact |
|---|---|
| Daily 5 | `doctor --json` / `change-context --json` / `ledger status --compact` / `search … --auto-index` / `verify --scope fast`. |
| `status` | Alias of `ledger status`. Not git status and not doctor. |
| Prospective / range | `impact --paths` and `change-context --paths`. `--base-ref` on `scan --impact` and `change-context` only. `review` is range-compose, not `--base-ref`. |
| Score | JSON `score` 0–1. Human tables may show `displayScore`. |
| Trust / chain | `readyForPublish` is zero block findings. `CRYPTO VALID` is signatures and chain. `verification_status: Verified` is a bound `verify --tx-id`. |
| Index freshness | Lexical files/symbols: content-hash. embeddings: walk vs stored paths plus stored semantic file hashes compared with current content (`contentHash`); the search/Ask overlay only stats stored paths (stale means a stored file is gone; no tree walk, 0537). |
| Languages | Symbol floor: Rust, TS, JS, Go, Python, Java, C/C++. Enum: Java, Rust, C++, TS. Routes: Rust Axum/Actix/Rocket, Go Gin/`net/http`, TS/JS Express/Fastify, Python FastAPI/Flask. Models: `supportedExtractors` + `notWired` `cppWalker` / `javascript` / `sqlMigrations`. Java has no model or observability extract. JS (`.js`, `.jsx`, `.mjs`, `.cjs`) has symbols, calls, routes, logging, error handling and telemetry, no models; a script that a tool shortened (`.min.js`) has no calls, routes or patterns. |
| Optional | SCIP `--auto-scip` (rust-analyzer). Coverage / bridge / `init --operator-pack`. Bare `init` is not the operator pack. Team sync default-off. |
| Hidden | `bridge`, `search-trigrams`, `internal` off default `--help`. `services` / `deploy` / `observability` callable and gated. `surfaces` is the catalog. |
| Features | Default source install: no `embed-spa`, no `daemon`, no `usage-metrics`. Release `--all-features` embeds the SPA and includes LSP. |


Fast verification of embedded Rust material (0549) detects nested Rust
repositories without a root `Cargo.toml`, but refuses referenced material there.
Add a root workspace manifest or use a checkout rooted at the crate to enable
automatic verification. `-C` alone changes the execution directory but retains
the Git work root. Repository profiles remain root-based.
The pinned scan includes hidden/ignored project sources and excludes vendored
sources and build/state directories. Generated `OUT_DIR` includes are separate
from unresolved repository reads. Oversized token-free sources are annotated and
skipped after a bounded streaming inspection (8 MiB maximum). Scan bounds refuse
non-cheap material; cheap docs keep their previous behavior with an explicit
"embedded lookup bounded: not verified" annotation. Unreadable/unlexable sources
refuse. File-consuming macros with literal paths affect matching candidates;
literal-less consumers remain repo-wide uncertainty. Unreferenced legacy-material
paths refuse even alongside mapped code. Lookup-derived stems are function names. Production includers without inline
tests use fresh per-includer test_mapping rows (D3(d)); those mapping-derived
stems retain the file-level-stem limitation (0549-P3-2, owner 0550); the shipped `__slow` phrase is `runner reported no tests` (0555). Detection stays 0550. Dependency annotations appear in verbose plan step descriptions;
dry-run JSON retains its existing fields. A literal path passed to a production helper is attributed through one hop in the same crate, and two helpers with the same final ident in that crate share those literals. A path built at runtime stays an accepted limit and does not refuse every unreferenced file. The annotation "no direct include/read found by the lexical lookup" remains when no literal consumer, include, or helper call names the candidate. An askama `#[template(path = ...)]` also resolves under `<crate>/templates/`. An empty embed key is that crate root and matches every path under it. A custom `askama.toml` directory list is not read. Unreferenced non-cheap material in
the engine checkout refuses.

Rust detection for fast verification is memoized and runs when a dirty path
differs between strict and legacy materiality, or when the repository has no
root Cargo.toml and a cheap-set path (docs, README, LICENSE, packaging) is dirty
(the only class that can otherwise return a zero-step green). In a repository
with a root manifest, docs-only edits do not trigger a discovery walk, and a
non-Rust repo is not walked for ordinary source changes. A non-source change is looked up when a file with a scanned extension exists. Two same-named Python or JS helpers share literals; Go helpers stay in one directory. `ioutil.ReadFile`, `readFile`, a JS class method, `@/assets/logo.png`, and `~/assets/logo.png` are accepted misses. A zero-step plan still has nowhere to hang an annotation. Full scope and explicit
commands do no discovery.
An inconclusive result keeps strict materiality and refuses paths that need
it; cheap-only and empty plans retain their existing behavior. A malformed or
unreadable root manifest refuses a non-empty fast plan, including cheap docs.
A root package.json with a valid nested Cargo.toml takes strict materiality
when that trigger applies. Directory pruning keeps `.git`, `.ledgerful`, `node_modules`, `.venv`, and `venv` excluded at every depth. `vendor`, `deps_src`, and `third_party` are excluded only as direct children of the walk root. `target` is excluded only when its parent contains `Cargo.toml`. Skip names stay case-insensitive on Windows.

A literal path passed to a production helper is attributed through one hop in the same crate. Two helpers with the same final ident in one crate share those literals. A path built at runtime stays an accepted limit and that read does not refuse every unreferenced file. The annotation "no direct include/read found by the lexical lookup" remains when no literal consumer, include, or helper call names the candidate. An askama `#[template(path = ...)]` also resolves under `<crate>/templates/`. An empty embed key is that crate root and matches every path under it. A custom `askama.toml` directory list is not read. A zero-step plan has no step description to annotate, and dry-run
JSON adds no annotation field. Generated OUT_DIR runtime reads, like includes,
do not create unresolved repository reads.
