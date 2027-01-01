# Changelog

All notable changes to Ledgerful are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres
to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

In TypeScript, the written type of a field now says the class of what it holds: `ctx.location.child()`, also after `({ location }: Ctx)` or `const l = ctx.location`, is linked to the method of that class. A changed method can name more callers. The next `ledgerful index --incremental` reads the script and Python files again. Details in `docs/Call-Resolution.md`, "A method called on what a field holds in TypeScript" (0912).

A method called on an object that another module makes once, as `logger = Logger()` in `log.py` and `from log import logger` with `logger.info(..)`, is now linked to the method of its class in Python, TypeScript and JavaScript, also through re-exports, `__init__.py`, `export default` and CommonJS. A changed method can name more callers. The next `ledgerful index --incremental` reads the script and Python files again. Details in `docs/Call-Resolution.md`, "A method called on an imported object" (0911).

**Breaking:** in TypeScript, a method called on what a function returns, as `const s = make()` then `s.run()` or `this.min(1).max(2)`, is now linked by the written return type, and a variable with a written type is that type also when it is assigned again, as `let s: Subscriber | null = null`. A variable that holds a construction, `const pet: Animal = new Dog()`, stays a `Dog` while the file does not assign the name. In TypeScript and JavaScript a method called on a call, a construction or a literal is no longer linked to the only method of the project with the name, so links that only the name gave are gone, also true ones, as where no return type is written. A method can have fewer callers, or more. The next `ledgerful index --incremental` reads the script and Python files again. Details in `docs/breaking.md` (0907).

`dead-code` lists fewer functions and methods of Python. It named many that run although no link says so, and now takes them, and what they call, as unknown: a method whose name a call `x.name()` without a known target, or any such call outside functions, has; a special method such as `__init__` or `__enter__`; a function with a decorator that can keep it, which includes `property` and decorators of packages; and an override of a method that is used or unknown. A function or method that nothing names is still listed. The next `ledgerful index --incremental` reads the script and Python files again. Details in `docs/Call-Resolution.md`, "Unused code in Python" (0909).

**Breaking:** in Python, a method called on a call, a construction or a literal, as `Search().rank(1).where(2)` or `"a".where(1)`, now goes to the class that the code leads to, and no longer to the only method of the project with the name. Rows of calls are followed up to five steps. Links that only the name gave are gone, also true ones, as behind the fifth step of a longer row. A value such as `run = None` in an imported base class now hides a method `run` above it, also for `self.run()`. A method can have fewer callers, or more. The next `ledgerful index --incremental` reads the script and Python files again. Details in `docs/breaking.md` (0908).

**Breaking:** in Python, a method of a class with several bases, or with a base written with a dot such as `lib.Base`, is now looked up through all classes above it in the order of Python, so `self.require()` and `kit.require()` can link to a mixin or to a class far above. A changed method can name more callers. The next `ledgerful index --incremental` reads the script and Python files again. Details in `docs/breaking.md` (0906).

**Breaking:** in Python, a method called on a variable that is bound more than once is now linked when each binding leads to the same method, as `kit = None` then `if x: kit = Kit()`, and classes with `@runtime_checkable` or `metaclass=ABCMeta` are read as plain ones. A changed method or constructor can name more callers. The next `ledgerful index --incremental` reads the script and Python files again. Details in `docs/breaking.md` (0905).

**Breaking:** in Python, a class that the code names through its module is now followed, as `obj = schemaobj.SchemaObjects(ctx)` then `obj.table()`, and a written type such as `c: chromadb.Collection` or `-> models.Kit`. A changed method can name more callers. The next `ledgerful index --incremental` reads the Python files again. Details in `docs/breaking.md` (0904).

**Breaking:** in Python, a method called on a variable that holds what a function returns is now linked by the written return type of the function, as `coll = client.create_collection("a")` then `coll.add(..)`. A changed method can name more callers. The next `ledgerful index --incremental` reads the Python files again. Details in `docs/breaking.md` (0903).

**Breaking:** in Python, a call of a class is now linked to its `__new__` when it has no `__init__`, and to a written `__init__` of a `dataclass` or a class with another decorator that keeps its methods. A call of an enum is no longer linked to its constructor. A changed constructor can name more callers, or fewer. The next `ledgerful index --incremental` reads the Python files again. Details in `docs/breaking.md` (0902).

**Breaking:** in Python, TypeScript and JavaScript, when a class is removed or moved, the functions that still make an object of it are now named, also through its module, as in `models.Order()` or `new m.Order()`. A removed class with a constructor is told once, as `make makes Order`, not as `make calls __init__`. `riskReasons` and the blast radius can name more callers. Details in `docs/breaking.md` (0901).

**Breaking:** in TypeScript and JavaScript, calls through `export * as util from` and to the exported functions of a namespace, such as `errors.make()`, are now linked. A name written to the prototype of a class is no longer linked to a method of a class above it. A changed function can name more callers, or fewer. The next `ledgerful index --incremental` reads the scripts again. Details in `docs/breaking.md` (0900).

**Breaking:** in Python, TypeScript and JavaScript, a call that makes an object of a class without a constructor, such as a dataclass or an exception, is now linked to the class. A changed field then names who makes one (`make makes Order`). A call target can be a class. The next `ledgerful index --incremental` reads these files again. Details in `docs/breaking.md` (0899).

**Breaking:** in Python, TypeScript and JavaScript, a method that an imported class gets from a class above it is now linked to its callers, and `Repo[User]` or `Repo<User>` as a written type names the class `Repo`. A changed base method can name more callers. The next `ledgerful index --incremental` reads these files again. Details in `docs/breaking.md` (0898).

**Breaking:** an Axum route now shows the prefix that another file mounts it under, as in `.nest("/api", handlers::router())`. A prefix is shown only when it is sure. `endpoints`, `security`, the route keys and the `Public API` risk reasons can differ from before. Run `ledgerful index --incremental` once. Details in `docs/breaking.md` (0896).

**Breaking:** `change-context`, `impact`, `scan --impact`, `scan --pr` and `review` now say when the call graph was built at another commit whose code differs, and `change-context` has a `freshness[]` row `calls`. Callers in files that do not exist are then left out, so lists can be shorter. Details in `docs/breaking.md` (0893).

**Breaking:** `scan --pr` and `review` now name the routes of the callers of a change, as `change-context --base-ref` does. With an index but without a readable call graph or symbols, `affectedFlows.status` (in `review`: `contracts.status`) is `incomplete`, not `available` with 0; without an index it is `unavailable`. Details in `docs/breaking.md` (0888).

**Breaking:** a failed verify step keeps up to about 4,600 characters of each output stream, with the end and the first failure report, not the first 500. `failureDetail` shows both streams when both have text. Details in `docs/breaking.md` (0888).

**Breaking:** `verify --signatures --chain` and `--against-export` keep the signature count, and the latter says what it compared. `hotspots explain` lists each coupled file once, `session` says which commits and how many files its hotspots line covers, and `architecture check` names the violations. Details in `docs/breaking.md` (0888).

Change evidence works in a repository whose own `.git/config` holds a `[user]` name and email or `commit.gpgsign`. Before, `attest-baseline` answered `scope-unavailable` there (0888).

**Breaking:** on every terminal that prints the UTF-8 table style, Windows too, `ledger search`, `ledger status` and `audit` no longer print the icons of a "Nerd Font", which are empty boxes without that font. `LEDGERFUL_NERD_FONT=1` brings them back (0888).

The `readSet` of `change-context` and `session` keeps room for dependents and says why. Changed files can no longer use up the limit: when everything does not fit, the files that import something gone or call into the change get up to half of the places. Each of them has a new field `why` with the used symbol, the caller and its first line (or the line of a use outside any function) and whether the link is sure, or the import that is gone. Direct callers of changed symbols come first, the sure ones before the others, also in `agentSummary.mustTouchSample`. The warning for a capped list says how many changed files and dependents were left out (0885).

**Breaking:** a route now shows the prefix that another file mounts it under: Express `use`, Fastify `register`, FastAPI `include_router` and Flask `register_blueprint` with an imported router or plugin. A prefix is shown only when it is sure. Rows of `affectedFlows` have it as `mountPrefix`, and the `Public API` risk reasons name the whole address. A migration takes `ledger.db` to schema 66; run `ledgerful index --incremental` once. Details in `docs/breaking.md` (0889).

**Breaking:** the health score of `/api/projects` no longer counts the last impact report when the working tree is clean, and counts it as unknown (40 points) when the tree has changed files other than those that a report for the current HEAD analyzed. Doctor findings count as before. Details in `docs/breaking.md` (0890).

**Breaking:** `riskLevel` of a hotspot in the API is limited by the complexity of the file: below 10 it is at most `MEDIUM`, below 20 at most `HIGH`. The score and the rank are unchanged. Details in `docs/breaking.md` (0890).

`/api/compliance/signatures` now names the key of each entry: `signerFingerprint`, and `signerKnown` for a key in `intent.trusted_public_keys` (0890).

The embedded dashboard shows the signer key of each ledger entry, says "Not recorded" where nothing was measured, draws a trend of a single day, and offers a wider window when the Changes page is empty (0890).

**Breaking:** Gin and `net/http` routes are read from the syntax of the file. The handler of a Gin route is its last argument, not a middleware before it, `Handle`, `Match` and groups with their prefixes are read, and a route that cannot be told is no longer guessed. The next `ledgerful index --incremental` reads the Go files again. Details in `docs/breaking.md` (0883).

**Breaking:** Express and Fastify routes are read from the syntax of each file. New rows: `app.route("/x").get(a).post(b)`, `all`, `head`, `options`, `Router()` objects under any name, Fastify `route({ method, url, handler })`, and the mount prefix of `use` and `register`. Rows are gone where the file says the object is something else, such as a `hono` app, or where the path is a name. The handler of `users.list` is `list`, not `anonymous`. Run `ledgerful index --incremental` to read the scripts again. Details in `docs/breaking.md` (0884).

**Breaking:** Axum routes are now read from the syntax, not the text. `.route("/x", get(list).post(create))` gives GET `list` and POST `create`; before, it could name the wrong handler, miss a method or list one that does not exist. Routers written inside `nest`, or returned by a function that its own file calls by its plain name, now have their mount prefix, and an Actix `web::get().to(h)` route is listed as `Actix`, not `Axum`. The next `ledgerful index --incremental` reads the Rust files again. Details in `docs/breaking.md` (0881).

**Breaking:** Flask and FastAPI routes are read from the syntax of the file. Single quotes, decorators over several lines, several methods, Blueprint and router prefixes and objects of any name are now read, a Flask `app.get` is `flask`, and a route that cannot be told is no longer guessed. The next `ledgerful index --incremental` reads the Python files again. Details in `docs/breaking.md` (0882).

## [0.2.28] - 2026-12-31

**Breaking:** a Go function that is written once for each system, such as `Open` in `open_unix.go` and `open_windows.go`, now has a link from each caller in another file to each version. Before, such a call was `AMBIGUOUS`, so a changed version named no caller. More callers can raise `riskLevel`. The next `ledgerful index` rebuilds the call graph. Details in `docs/breaking.md` (0880).

**Breaking:** a Go alias (`type A = B`) and each name of a `var (..)` block have a symbol. A change or removal of one is named in `riskReasons`, a method call follows its type, and symbol counts of a Go project change. `_` gets no symbol as a type, variable or constant. Details in `docs/breaking.md` (0879).

**Breaking:** the full plan of a Node project now runs the `test` script when there is no `test:ci` and the script is exactly `node --test`, `vitest run`, `jest` or `mocha` (`mocha` only without Mocha settings and without `MOCHA_OPTIONS`). A project that passed with no test run can now fail. Details in `docs/breaking.md` (0878).

**Breaking:** a passing full run of the automatic plan that ran no test now says `Verification passed: <n> checks ran, none of them is known to run tests.` and what to do, not `Verification passed`. A full run that the quick check starts keeps its lines and says it in a line after them. Details in `docs/breaking.md` (0878).

**Breaking:** a Go method call follows the written type of its receiver. `f.Close()` on an `*os.File` no longer links a `Close` of the project, and `r.Fetch()` on a `*store.Repo` links `Repo.Fetch` also when an interface declares `Fetch`. Links can change or go, so `riskLevel` can differ. Details in `docs/breaking.md` (0877).

**Breaking:** `verify --health` names a test runner only in a project with Rust; elsewhere the `Runner:` line is left out and `runner.selected` is `none`. Details in `docs/breaking.md` (0876).

**Breaking:** on a database of a newer Ledgerful with a missing table, `ledger status`, `change-context` and the MCP tools say that it is newer, `ledger status` only where the missing table makes it fail. `change-context` and the MCP tools no longer advise to move `ledger.db` away there. Details in `docs/breaking.md` (0876).

**Breaking:** a new route reads `Public API route added: ...` in `riskReasons`, not `Public API route change: ...`. Details in `docs/breaking.md` (0876).

`ledger graph <transaction>` now shows the decision that the transaction made (0876).

**Breaking:** `riskReasons` now names a changed, removed or added `main` or route handler as `Entry point ...` or `Handler ...`, in place of its `Public symbol` or `Internal symbol` line. Before, these reasons never came. A private one that is edited or removed now has a reason, so `riskLevel` can be higher: medium for an edit, medium or high for a removal. `entrypointKind` of such a symbol is no longer `null`. Details in `docs/breaking.md` (0875).

**Breaking:** `scan --impact` and `impact` as text list the risk reasons under `Risk reasons:`, the first eight and the number of the rest. `change-context` now sets `flowCapped` when its sample of routes is cut, and the text no longer calls `impact --json` the full list of routes where it is cut too (0875).

**Breaking:** in a project without a planner (such as Ruby, PHP, C#, Swift or Elixir, or Python and Node together), `verify --scope fast` now refuses every uncommitted change that is no document, image or `.gitignore`, and exits 1; a rename counts with both names. Shared infrastructure, such as a CI workflow, still runs the full plan, and packaging templates and the bump scripts keep their own step. Before, it said that there was nothing it examines, or that it planned no step, and exited 0. A push with such uncommitted changes is now stopped by the pre-push hook (0874).

**Breaking:** the ledger gate hook (`ledger-gate:v4`) prints the steps for open transactions and drift, and the `--no-verify` bypass, only when open work is the reason. Under `LEDGERFUL_LEDGER_GATE`, which the hook sets, `ledger status --exit-code` ends with 3 for every other reason: an unreadable configuration, a bad signature, a damaged database. An installed older block is replaced by `init`, `doctor --apply-hook-refresh` and `update --repair-hooks` (0874).

**Breaking:** `ledger adr update-status`, `link` and `review` accept only decisions, the entries that `ledger adr list` shows. Before, they also changed any other entry and reported success. The `ID` column of `ledger adr list` is now the start of the transaction ID, which these commands take, not a row number; a number of fewer than 8 digits is refused. `--json` is unchanged: pass `txId`, not `id`. Details in `docs/breaking.md` (0873).

**Breaking:** `reset --include-ledger` now also removes the graph store `ledger.cozo` and the files beside it, which held summaries, reasons and transaction IDs of the removed ledger. The next run no longer says that the database was gone. Without the option the store is listed as preserved. Backups beside the database (`ledger.db.*.bak`) stay. Details in `docs/breaking.md` (0873).

**Breaking:** `scan --impact` and `change-context` now name a new, removed or changed `require` of `go.mod`, such as `Dependency added: github.com/a/b v1.0.0`, also with a `replace` of it. Before, a change of `go.mod` alone read `Minimal changes detected`. It is medium like a dependency of `Cargo.toml`, so `riskLevel` can be higher. Details in `docs/breaking.md` (0872).

**Breaking:** when the open transactions cannot be read, `change-context --json` and `session --json` give `ledger.pendingCount: null`, not `0`. A clean tree is then `not_ready`, not `empty`, and a saved `doctor` result is no longer reported as ready. `doctor` now blocks when a ledger table is missing or cannot be read. The MCP tools `change_context` and `ledger_status` give the advice for a damaged database, and a removed `ledger.db` is reported once when a new one is made. Details in `docs/breaking.md`.

**Breaking:** a Java call now follows the type that the file writes: `cart.total()` on a parameter or field, `Money.of()`, `new Order()` and inherited methods reach the method of that type in another file, so a changed method names its callers. Before, a call into another file was followed only where it named the class in full. Where a type or a method can come from outside the project, there is no link. The next `ledgerful index` reads the Java files of an older index again. Details in `docs/breaking.md` (0870).

**Breaking:** in C and C++ a call now goes to the definition of a function, not to its declaration in a header. Before, such a call was `AMBIGUOUS`, so a changed function could miss its callers. A `static` function of another source file is no longer a target, and a change of a declaration alone names the callers. A C++ call on another object, such as `list.push_back()`, is no longer linked when the standard library has a method of that name or several methods have it, and `std::move()` is never linked: some of these had a wrong target before. More callers can raise `riskLevel`. Run `ledgerful index --analyze-graph` to read the C and C++ files again and rebuild the call graph. Details in `docs/breaking.md` (0868).

**Breaking:** in Go `cart.New()` is now a call of the function `New` of that package, found through `go.mod`, so a changed function names its callers and affected routes in other packages. Before, such calls were almost never linked. Links that Go does not have are gone, such as `len()` to a method `len`. Run `ledgerful index --analyze-graph` to rebuild the call graph. Details in `docs/breaking.md` (0863).

**Breaking:** in Python `Kit.create()` on a class of the project is now a call of the method `create` of `Kit`, also for an imported class and as `kit.Kit.create()` with a module. Before, such a call often had no target or was `AMBIGUOUS`, so a changed method could miss its callers. More callers can raise `riskLevel`. Only a sure class and method count, and a call that was already linked keeps its target. Run `ledgerful index --analyze-graph` to rebuild the call graph. Details in `docs/breaking.md` (0850).

**Breaking:** `self.db.fetch()` in Python, `this.repo.save()` in TypeScript and JavaScript, and `client.get()` on a parameter or variable with a written type (`client: Client`) are now calls of the method of that class. Before, they had no sure target, so a changed method could miss its callers. More callers can raise `riskLevel`. Only a sure class and method count. A class that is imported with `import type` or `{ type Kit }` counts for a written type only. A call that is stored with its object changes only when it was unresolved. `this.#repo.save()`, `this.repo?.save()`, `this.repo!.save()` and `client!.get()` are stored by the method name alone: with a sure class they now go there, also in place of a link by name to another method. Run `ledgerful index --analyze-graph` to read the script and Python files again and rebuild the call graph. Details in `docs/breaking.md` (0847).

**Breaking:** in JavaScript, TypeScript and Python `kit.run()` on a variable that holds `new Kit()` or `Kit()`, and Python's `Kit().run()`, are now calls of the method `run` of `Kit`. Before, `kit.run()` had no target and `Kit().run()` was linked by the name `run` alone, so a changed method could miss its callers. More callers can raise `riskLevel`. Only a sure class and method count. Run `ledgerful index --analyze-graph` to read the script and Python files again and rebuild the call graph. Details in `docs/breaking.md` (0845).

**Breaking:** a folder `spec` alone no longer makes a file a test. Below it a file is a test by its name (`user_spec.rb`, `userSpec.js`), by being `spec_helper.*` or `rails_helper.*`, or by a folder such as `support` or `fixtures`; for Rust, Go, Python, C and C++ files the folder says nothing. A test `spec/foo.js` whose name does not say so is product code now. Run `ledgerful index --incremental` to make the stored rows again. Details in `docs/breaking.md` (0846).

A decision of this project, also one that team sync brought, is in the graph from the next graph build, as `proposed`, not only after `update-status`, and its link to its transaction ends at a node that exists. A decision of a linked project is in the graph once it has a status, link or review here, as before (0873).

### Added

- In JavaScript and TypeScript, after `Card.Header = Header;` the calls `<Card.Header />`, `Card.Header()` and `new Card.Header()` are now calls of `Header`, so a change of `Header` names those users. `docs/Call-Resolution.md` says what is not followed, such as `Object.assign` and an assignment inside a function (0846).

### Changed

- Team sync is labelled Beta in the help, the output of `sync` and the docs, as on the website. It works as before: opt-in, off by default, through a shared folder.
- `ledger status --compact --exit-code`, which the Git hooks run, now says on standard error what blocks: up to three pending transactions, oldest first, with their file and the complete `ledger commit` command, and up to three files with unaudited drift with the `ledger reconcile` command. Observe mode prints the same lines. Standard output, exit codes, `--json` and the installed hooks are unchanged.
- On a Python project `verify --scope fast` now finds `tests/test_cart.py` for `shop/cart.py` (also `test/`, `cart_test.py` and partly mirrored folders such as `tests/db/` for `shop/db/cart.py`) when no other module (`cart.py`, or a package folder `cart`) has the name. Before, it refused. With two such modules it still refuses and names them.
- `config set` also takes the key and the value as two arguments: `config set gate.mode enforce`.
- A refused `verify --scope fast` in text form (also `--dry-run`) no longer prints its reason twice: it stays on standard output, and standard error says that no check ran. `--json`, the pre-push hook and MCP answers are unchanged.
- The message for a program that process policy does not allow no longer tells you to add a second `[verify]` table, which made `config.toml` invalid. It gives a `config set` command that keeps your own `allowed_commands`, or, for a denied program, says to remove it from `denied_commands`.
- A `--paths` entry of `change-context`, `impact` or `scan --impact` that is not on disk, not in the index and not in HEAD is now named in `scopeNote` and in the text output: `not in this project: nope.js (analyzed as a planned new file; check the spelling)`.
- `ledger start` with an entity that looks like a path (it holds `/` or `\`, or ends in a file extension) and names no file or folder of the project now says so in one line on standard error. The transaction is recorded as before, and standard output is unchanged.
- `endpoints` and `affectedFlows` now list the same route, such as `GET /health`, once for each file that registers it, so services of one repository no longer hide each other, and `endpoints --changed` lists only the ones the change touches. A script compiled from a TypeScript file still counts once.
- A TypeScript or JavaScript route with a handler written in place, such as `app.get("/x", (req, res) => greet())`, is now an affected route when the handler calls what was edited (`matchKind` `inline_handler`), and `endpoints --changed` now also lists the routes that `change-context` finds through callers.
- A command that fails now also prints what to do about it, as a line `help: ..` on standard error, where the error has such advice. Before, the advice was never shown. When a newer Ledgerful has upgraded the database, the commit hook now says to update this one, and that pending transactions and drift were not checked (0849).
- When a command fails because `.ledgerful/state/ledger.db` is damaged, standard error now names the file and says what to do, and names a `ledger.db.*.bak` backup if one lies beside it. The file is checked first, and nothing is repaired or moved. The commit hook also says that pending transactions and drift were not checked. An empty `ledger.db` is now reported as such, instead of as a database upgraded from version 0. A damaged graph store `ledger.cozo` beside a sound `ledger.db` is named too, with the steps to build the graph again and what does not come back (0851).
- `verify --scope fast` with the script `node --test` now also runs the tests in the matching folder under `test/`: `lib/a.js` finds `test/a.test.js`, `test/a.spec.js` and `test/a.js`. Before, a project laid out so was refused. The text of the refusal when no test is found names the folder too (0846).
- `verify --scope fast` with the script `node --test` also finds tests in the matching folder under `tests/` and in `__tests__` beside the source, by the names that count beside a source file: `src/cart.js` finds `tests/cart.test.js` and `src/__tests__/cart.test.js` (0856).
- Dashboard: the embedded dashboard is current again, with updated packages (lucide-react 1.96.0). In the graph search, Escape empties the box before it closes the details, and the search says nothing until the graph is loaded. The home page no longer flashes "No data yet" while the projects load, and a neutral status row has no `info` badge. (0844, 0852)
- Advice that works when `verify --scope fast` cannot choose tests. A project that is not Rust, Deno, Python, Go or Node is told so, without talk of Cargo. There, and in Deno, Python, Go and Node projects, `Next:` shows the config lines for your own checks and no longer index commands, which could not help. The time guess "(~5-8 min)" is gone.
- Cleaner output, also in a young project. Log lines have color codes only on a terminal without `NO_COLOR`, and without `--verbose` or `RUST_LOG` they are the level and the message (servers and `watch` keep the time). Fewer than ten commits is no longer logged as a failure: `impact`, `change-context` and `verify` say once that the temporal analysis was not run, with the numbers, and `verify` no longer logs as a warning what it prints itself. `viz` and `graph export` now say when the call graph has not been built and name `ledgerful index --analyze-graph` (0854).
- A command that needs the project database, in a project without one, now says that Ledgerful is not set up there, names the path and advises `ledgerful init`. Before, it said `unable to open database file`, or advised `ledgerful scan`, which makes no database. `change-context` reports this as a missing database, not as a folder that is not writable, and its `nextActions` name `ledgerful init`. Outside a Git repository, `Could not find a git repository` now comes with advice too, and the MCP server no longer advises `ledgerful init` there (0853).

### Fixed

- A passing fast run of a Rust project names the changed files that no check covers: a `Not examined:` line, and `notExaminedCount` and `notExaminedPaths` in the JSON (0874).
- `ledger status` on a database with a missing ledger table gives the advice of `doctor` (0874).
- `security impact` says that a match is declared coverage and no enforcement: under the title when a policy matches, after the count when none does (0874).
- `index --incremental` now builds the call graph again when only a `Cargo.toml`, `package.json`, `tsconfig.json` or `jsconfig.json` changed in a way that moves a link, such as another `[lib] name`. Before, they said `Up to date, not built again` and kept the old links until `ledgerful index`. A new version number builds nothing (0872).
- A `git commit` of a file with an open transaction was refused with "already has a PENDING transaction" when other transactions were open too, also in observe mode. The commit now records the transaction of its own file or folder, and the others stay open (0867).
- `change-context` on a damaged `ledger.db` or graph store gives the same advice as `doctor` in `nextActions`, in place of `init` and `index --incremental`, which fail on it (0867).
- In observe mode, when open transactions are the only reason and `--strict-observe-signal` is not set, the would-block warning now says that it blocks nothing and what closes them, in place of the advice to change the gate mode (0867).
- `ask` no longer warns that semantic context was skipped when no embedding backend is configured. A configured backend that fails still warns (0867).
- A change in Java code now says what callers can be missing: those of a call on a value whose type is not written, through a method reference or reflection, or into a type from outside the project. `change-context` says it in `summary` and `blast.honestyNotes` (0867, 0870).
- The post-commit hook offers `recover-orphan` only when there is a pending entry. Otherwise it says in one line that it was skipped and why, for example for a config file that cannot be read, and does no further work for that commit (0867).
- The help of a refused `ledger start` no longer offers `--force` for an entity that already has an open transaction, and names `ledger rollback` in place of `abort` (0867).

## [0.2.27] - 2026-12-29

**Breaking:** the first command of this release upgrades the project database (`ledger.db`) to schema 65. An older `ledgerful` can still read it but no longer write to it, and Git commits and pushes are blocked while an older one runs in the hooks. Update every copy on the machine, see `docs/breaking.md`.

**Breaking:** `riskLevel` of `scan --impact` and `change-context` is now the level of its strongest reason, not a sum of weights. Many medium reasons stay medium, and far fewer changes read `high`. `riskReasons` lists the strongest first, and the first line of `change-context` names it. The levels are explained in `docs/Features.md`; details in `docs/breaking.md` (0819).

**Breaking:** `--paths` of `change-context`, `impact` and `scan --impact`, also through MCP, now refuses a path outside the repository with an error. Details in `docs/breaking.md` (0829).

### Added

- In Python `self.save()`, `cls.save()` and `super().save()` in a class are now calls of the method `save` of that class, or of the class that it extends, also one in another file. So is a method handed over, as in `Thread(target=self.save)`. Before, such a call had no target, so a changed method named no user in its class, and `super().save()` could be linked to the method that made it. A call on `super()` is now never linked by its name alone. Only a sure method counts; `docs/Call-Resolution.md` says what is not covered. Run `ledgerful index --analyze-graph` to read the Python files again and rebuild the call graph (0823)
- `new Kit()` in JavaScript and TypeScript and `Kit()` in Python are now calls of the constructor of the class (`constructor`, `__init__`), also `super()` and `super().__init__()`. Before, such a call had no target, so a changed constructor read `medium` and named no user. Only a sure class of the project counts. The constructor is its own or, for a class of the calling file, that of the class that it extends. Run `ledgerful index --analyze-graph` to read the script and Python files again and rebuild the call graph (0822)
- The reasons `Imports a file that is gone` and `Imports a name that is gone` now also cover imports through the aliases of `compilerOptions.paths` in `tsconfig.json` or `jsconfig.json`, such as `Imports a name that is gone: src/b.ts imports LIMIT from @/lib/a`. Before, such a change could miss the file that breaks. Nothing is said when it is not sure, for example when the change touches the configuration. Not covered: `baseUrl` without `paths`, `references`, `include`, `files` and `exclude` of a configuration, aliases of Vite, webpack or Babel, `imports` of `package.json`, and workspace packages. (0825)
- `scan --impact` and `change-context` now say when a file still imports a file that the change deleted or moved: `Imports a file that is gone: b.js imports ./a`, with level high (medium inside a `try`). Before, such a change could read `low, Minimal changes detected`. It covers relative imports in JavaScript and TypeScript, `import` and `from` in Python, and `mod name;` in Rust. The importers are listed in `readSet`.
- `scan --impact` and `change-context` now say when a file still imports a name that a changed file no longer has: `Imports a name that is gone: b.js imports LIMIT from ./a`, with level high. A function, constant, class or type that was removed, renamed or is no longer exported counts. It covers `import`, `export .. from` and `const { x } = require(..)` in JavaScript and TypeScript, and `from a import x` in Python. Nothing is said when the new version can still give the name, such as with `export *` or `__getattr__`. Uses through a namespace and Rust `use` are not covered.
- In JavaScript and TypeScript a call of an imported function under another name is now linked: `run()` after `import run from './load'` or `import { load as run } from './load'`, also through files that pass it on, also for a name that a `require` inside a function gives, and with `new`, as a JSX tag or handed over. So is `<ns.Row />` where `ns.Row()` would go. Before, such a call was not linked, or went to a function that only shared the local name. Only a sure target of the project counts. Run `ledgerful index --analyze-graph` to rebuild the call graph
- In JavaScript and TypeScript `this.save()` and `super.save()` in a class are now calls of the method `save` of that class, or of the class that it extends, also one in another file. So is a method handed over, as in `on('x', this.save)` or `this.save.bind(this)`. Before, such a call was not linked, so a change of the method listed no callers and `dead-code` could name it as unused. Private methods such as `#save()` are now in the index. Run `ledgerful index --analyze-graph` to read the script files again and rebuild the call graph
- In JavaScript and TypeScript `Kit.build()` after `import { Kit } from './kit'` is now a call of the method `build` of that class or function, also under another name (`import { Kit as K }`), as a default import, through a file that passes it on, and for `new Kit().run()`. Before, the import kept the call from being linked. Run `ledgerful index --analyze-graph` to read the script files again and rebuild the call graph
- In JavaScript and TypeScript a method written on a prototype is now in the index: `List.prototype.push = function () {}`, the same through `const proto = List.prototype`, the plain keys of `List.prototype = { .. }`, and a static `List.of = function () {}`. Search and `change-context` see it, and the calls in its body are its calls. `X.name()` in a file that has an `X.name` goes to that one, also when another file has the same pair. A name that arrays or promises have too is linked only when the code names the owner, as in `List.push()` in the file of `List` or after an import of it. The own name of a function now links its recursion, as in `exports.go = function go() { go(); }`. Run `ledgerful index --analyze-graph` to read the script files again and rebuild the call graph
- A call through the name of a module now counts as a call of its function: `lib.work()` after `import lib` or `from pkg import lib` in Python, `ns.run()` after `import * as ns` or `const ns = require(..)` in TypeScript and JavaScript, also when the function is handed over (`map(lib.work, rows)`), used as a decorator or called outside any function. Before, such a call was not linked, so `dead-code` could name the function as unused and a change of it listed no one who uses it. Only a sure target of the project counts. Run `ledgerful index --analyze-graph` to rebuild the index
- `ledger export-public --leave-out <FILE>` keeps the entries named in a file, one transaction id per line, out of the public bundle. The README of the bundle and the command say how many were left out. An unknown id stops the export before anything is written
- What a file calls or names outside any function, such as the value of a constant, a `Deno.test(..)` block or the last line of a script, now counts as used by the file (Rust, TypeScript, JavaScript and Python). `dead-code` no longer names such a function, or what it calls, as unused, and a change of it lists the file: `Structurally coupled: <file> uses <function>`. Only a sure target counts
- `GET /api/status` says what answers `ledgerful ask` (`answers`: off, nothing set up, the local server, one cloud service, or several in order, and whether a cloud key is missing) and whether an embedding server is set up (`embedding_state`). With it the dashboard no longer calls a model that was never set up unreachable. The older fields are unchanged.

### Changed

- **Breaking:** `scan --impact` and `change-context` no longer print the same reason line for several symbols of one name, except for overloads in one file, whose lines stay the same. When two or more reasons of one report, also those that a limit leaves out, read the same and are about symbols, each says which it means: ` in {path}` at its end when the files differ, and the qualified name in place of the name (`Kit.save`, `Sub.save`) when they are of one file. Both appear when both apply. A reason whose text is there only once stays as it was. A reader that compares the whole text of a reason must adapt (0827)
- `scan --impact` and `change-context` now read an edit of test code as `low`, not `medium`. A test helper that was removed or got a new signature is `high` while other code still uses it and `medium` while only tests do. It is `low` only when nothing else can need it; where a user can be missed, it stays `medium`. `tests.py`, `conftest.py` and C and C++ test files are now known as test files. Details in `docs/breaking.md` (0824).
- `ledgerful index` keeps the last parsed files in memory for the steps that follow, instead of parsing a file again for most of them, so indexing takes less time. The results are the same
- A Rust file with thousands of types, methods or functions, such as generated bindings, is indexed much faster: 2 instead of 23 seconds for 3,000 small types. The time to read its symbols, models and routes grew with the square of their number and now grows with the size of the file. The results are the same

### Fixed

- **Breaking:** `verify --signatures` now checks the signatures of entries that came from a paired device (`PEER`). Before, it skipped them, so a changed row still ended in `All signature validations passed successfully!`. A changed one now gives exit 1 and names the device; `ledger status --verify-signatures`, which the Git hooks run, names it and does not fail on it. When some entries cannot be checked (copies from linked projects, synced entries without a signature or without their author), a run that finds no damage ends with how many and why, and `--json` has `signatures.otherOrigins` (0841). Details in `docs/breaking.md`.
- `verify --scope fast` no longer refuses in a Go, Python, Node or Deno project because `.gitignore` changed, as it did in a new project right after `ledgerful init`, which writes that file. A `.gitignore` is now a document like `README.md`: beside a changed source it changes nothing, and alone no checks run and the result says so (0840). Details in `docs/breaking.md`.
- **Breaking:** `ledgerful index` no longer drops the options beside `--docs` or `--semantic`. `index --check --strict --docs` exited 0 on a stale index without a check, and `--docs --export-docs` wrote no documents. `--check` now always checks and writes nothing (only `--semantic-dry-run` and `--repair-metadata` come before it), and the other steps run after `--docs` or `--semantic`. With `--json`, stdout holds one JSON document, also for `--docs`, `--export-docs` and `--contracts`. Details in `docs/breaking.md` (0839).
- Ordinary ways to read an environment variable in Python and Rust are now seen: `environ` and `getenv` imported from `os`, `os` imported under another name, `key=`, `in os.environ`, `setdefault` and `pop`, `env!` with a message, `var` imported from `std::env`, `env::remove_var`, and calls broken over lines. `os.environ["X"] = "1"` and `del os.environ["X"]` count as writes, not as reads. `environ.get` of a WSGI request no longer counts. The next `ledgerful index` updates the stored references.
- An environment variable that only a comment or a text names no longer counts as used. After `// Set process.env.IN_COMMENT to try it`, `change-context` listed `New environment variable dependency: IN_COMMENT`, sometimes ahead of the real name. This holds for Rust, JavaScript, TypeScript and Python, with their doc comments and docstrings. Code inside a text, such as `${process.env.X}`, still counts. The next `ledgerful index` drops the old references.
- A commit no longer loses the links to tests of the committed files. The post-commit hook indexed those files again, which deleted their links, so `ledgerful tests` could answer that no test mappings were indexed and `change-context` said `empty_mapping` until `ledgerful index --incremental` ran. The hook now builds the links again when that fits in its 10 seconds, by the rule that it has for the call graph, and only after the call graph is rebuilt. In a project whose graph does not fit, nothing changes. For an existing index this starts after the links are built once, for example by `ledgerful index`.
- **Breaking:** A test file in Python, Go, Java, JavaScript, TypeScript, C or C++ also counts as a test of what a function or method in it calls or uses, when the index resolved that call, such as in a method of a `unittest` class or in a Go test of its own package. Before, apart from JavaScript and TypeScript code outside named functions, only a test that is a function and that imports what it tests was linked, so `change-context` could say `empty_mapping` and count such a function as not covered. The link names the test file and no test, and its kind is `FILE_USE`. A Rust test file gives no such link, and the choice of tests that `verify` runs is unchanged. Details in `docs/breaking.md` (0835).
- A setting that is commented out in `.env.example`, such as `# API_URL=`, now counts as declared. Before, a change that read it was told that the variable is new and not declared, and `config schema` did not list it.
- `testCoverage[].coveringTests` of the impact report no longer gives a test twice when a change edits two functions of one name in a file.
- The install guide names the oldest Linux that the published program runs on (glibc 2.34).
- **Breaking:** A JavaScript or TypeScript test now counts when it uses the code in the callback of `test(..)` or `it(..)`, or elsewhere outside a named function. Before, only a test file with a named helper function was linked, so `change-context` said `empty_mapping` and counted the function as not covered, and `ledgerful tests` said that no test mappings were indexed. Such a link names the test file and no test, and its kind is `FILE_USE`. `testCoverage`, `testGaps`, test hints, `ledgerful tests`, `verify --explain --entity`, the predictions of `verify`, `dead-code` and `index --check` all read it. The choice of Rust tests that `verify` runs is unchanged. Details in `docs/breaking.md` (0833).
- **Breaking:** `change-context`, `impact` and `scan --impact` now name a new environment variable before the index has seen it: in uncommitted work, in a new file and after a commit that was not indexed yet. A name that `.env.example` declares in the same change counts as declared, and the line about its file says so. One fact gives one reason: no bare count line beside lines that name the same variables, and no second line for a swapped name. When several files give the same line, each says its file. Some reason texts differ, see `docs/breaking.md` (0831)
- Some ordinary TypeScript and JSX was read as a syntax error: a bare `&` in JSX (`<h2>Privacy & Telemetry</h2>`), `export type * from`, `import("./x").Row[]`, `<typeof import("./x")>` on a call, and `in`/`out` on type parameters. Such a file lost the checks that need a sure reading, such as removed names, and rows around the error could be missing from the index. It is now read a second time with the form replaced, and the result counts only when it has no error. A signature with a typed `this` no longer hides that a name of its file is gone. The index reads JavaScript and TypeScript files again after the upgrade (0826).
- The blocks that `ledgerful init` writes into Git hooks now run under any POSIX shell. Four of them used `&>/dev/null`, so in a `#!/bin/sh` hook on Debian or Ubuntu a commit failed where Ledgerful was not on the `PATH`. `doctor --apply-hook-refresh` and `update --repair-hooks` replace the old blocks
- `ledgerful init` no longer appends a block to a hook that is not a sh, bash, dash or zsh script, such as a Python or Node hook, which the block broke. It prints a warning with the block instead. A hook that cannot be read as text no longer stops the install of the other hooks
- `--paths` now understands a full path to a file in the repository. Before, `change-context --paths C:/repo/a.ts` did not find the file and could answer `low, Minimal changes detected` where `--paths a.ts` named a real risk. On a file system that ignores letter case, a path in other letter case now finds the file too.
- `init` names Python and Go under `Detected Stack` when their project files stand in the root. Before, such a project read `None (Neutral)` when it had no other stack. What `verify` plans is the same
- `doctor` shows the host of the model address also without a scheme (`box:9`), with `HTTP://` and for IPv6 (`[::1]`). Before, it could show `127.0.0.1` or `[`. An address without a readable host is said to have none
- `doctor` says when the cloud service that would answer may not be asked, and by what: `Gemini (Cloud, not asked here: LEDGERFUL_NO_NETWORK)`
- `doctor` no longer reads `Completion Model: Not configured` when a local server of the project's provider list answers, or, where no local model is configured, a cloud service
- `ledger audit --limit 0` says `Not shown (--limit 0).` for its lists, instead of `None.` and `No history yet.`, and with a file as well
- The text options of the `ledger` commands (`--message`, `--summary`, `--reason`, `--git-message`) take text that begins with `-`
- In JavaScript and TypeScript a call such as `[1, 2].join(', ')` or `rows.map(f).filter(g)` is no longer linked to a class of the project that happens to have the only method `join` or `filter`. So `change-context` and impact no longer list callers that do not exist. A method with the name of a built-in one is linked when the code names its class: `List.from()`, `new List().push(1)`. `dead-code` does not call a script method unused when an unlinked `x.name()` can be a call of it
- In JavaScript and TypeScript the function of `module.exports = function () {}`, `= (a) => a` or `= function load() {}` is now in the index, so search, `change-context` and the calls in its body see it. It goes by its own name or `default`. A call of the module as a value is now linked, whatever the caller calls it: `const x = require('./lib/load'); x()`, `import x from './lib/load'`, `require('./lib/load')()`, `new x()`, `<X />` and a handed-over `x`, also for `module.exports = load;` with a declared function. Before, such a call was not linked, or only when the names matched. Run `ledgerful index --analyze-graph` to read the script files again and rebuild the call graph
- A Rust function that only a serde or clap attribute names, such as `#[serde(default = "default_port")]` or `#[arg(value_parser = parse_level)]`, now counts as used. Before, `dead-code` could name it as unused and a change of it listed no one who uses it. Only a sure target of the project counts. Run `ledgerful index --analyze-graph` to rebuild the call graph
- A Rust call written as a path into or out of an inline module is now linked: `super::load()` in `mod tests`, `super::small::add()`, `crate::imp::small::add()`. And functions of one name in several inline modules of a file, such as `add` in `mod small` and `mod large`, each have an entry in the index. Before, only the last one had, and all calls went to it
- Team sync now sends the author and the signature version of each entry. Before, the other device stored a synced entry with the author `unknown` and signature version 1, so `verifier.html` of a public bundle marked it INVALID, all synced authors became one pseudonym and the audit export named no author. The signature of a synced entry is now checked as that of a `LOCAL` entry. Update Ledgerful on both devices. Rows received before are repaired when the same entry is sent again, see `docs/team-sync.md`. Older versions still read new bundles
- `ledgerful watch` on Windows keeps the letter case of a path. Before, an edit of `App/Button.tsx` left the old functions of that file in the index and added a second file `app/button.tsx`. `ledgerful index --incremental` removes such second files. Ignore patterns and `watcher_patterns` match in any letter case there
- A ledger entry for a file with a capital letter outside ASCII in its path, such as `Übung.rs`, no longer counts as an invalid signature on Windows and macOS
- In TypeScript and JavaScript a generator (`function* walk()`), a function expression (`const load = function () {}`, also as a class field or `export default`) and `exports.name = ..` or `module.exports.name = ..` outside any function are now functions, as an arrow function or `function name()` is. Before, a call of one was never linked and a change of one was told as a change of no function. Arrow functions, generators and function expressions now also have a complexity, and functions of one name in a file, in any language, each have their own instead of all that of one of them. A file with such an assignment can now have a public function of that name. Run `ledgerful index --analyze-graph` to read the script files again and rebuild the call graph
- A name that a function binds itself is no longer linked to a function of the module with the same name: a name captured by a Python `case` or imported inside the function, `for (var name of ..)`, a local `class`, `enum` or `namespace`, and the own name of a function or class expression. A helper inside one function is no longer linked from outside it, so an import of the name counts there, for example in a test file where one test has its own `const d1`. Outside any function, a Python name bound by `with`, `except`, `for` or an assignment no longer counts as a use of the import. `watch` now keeps the calls and uses of a Rust function that gets more visible. Run `ledgerful index --analyze-graph` to rebuild the call graph
- A Rust call to a test helper of a second inline module, such as `help()` after `use super::test_util::*;`, is now linked to that helper. Before, it was linked to the `help` outside the tests or to a function of another file, or was left ambiguous. When two globs both have the name the call is now ambiguous, and in such a file a `use` of one module no longer counts for a call in another. Run `ledgerful index --analyze-graph` to rebuild the call graph
- A plain call is no longer linked to a function of another file that the calling file never imports. For example, `enumerate(rows)` in Python was linked to the only `enumerate` of the project, such as `threading.enumerate`, which gave it wrong callers, a wrong blast radius and wrong tests to run. In Python, TypeScript and JavaScript a plain call also no longer reaches a method, and in Rust a glob import of another crate, such as `use std::fmt::*`, no longer brings in a function of the project. A name taken by `require`, also destructured or as `.name` of the module, is followed to its file; an import of a missing module or of a package from outside, and a name assigned from anything else, such as `f = make()`, give no link by name. Scripts of one page without `import`, `export` or `require` still share their functions
- A function that is handed over by name, such as `.map_err(map_ureq)`, `list.map(toEntry)` or `onClose={closeEvidence}`, now counts as used by the function that hands it over (Rust, TypeScript, JavaScript and Python). Before, `dead-code` could name it as unused and a change of it listed no one who uses it. Only a function that the file declares or imports, or that a Rust path names, is linked
- Two helpers of one name inside two functions of a file, such as `help` in `one` and in `two`, no longer share one entry in the index. Before, the later one replaced the earlier, so both functions were reported to call it, also after an edit of the other. They are now `one::help` and `two::help`, in Rust, TypeScript, JavaScript and Python
- One file with very deep nesting, such as a generated chain of 20,000 terms, no longer ends `index`, `scan`, `change-context` or `watch` with `thread has overflowed its stack`. Code nested more than 10,000 levels deep is now not read: the index marks the file `PARSE_FAILED`, a warning names it and says why, and the other files are read as before. `scan --impact` and `change-context` now say `Could not be read: <path>` for a changed file that could not be read and give it at least medium risk, and `review` says it in `blast.honestyNotes`
- Indexing a file with long chains of method calls or many `else if` branches no longer takes minutes: the time to read calls, routes and symbols grew with the square or the cube of the depth. Functions with thousands of statements no longer take minutes either (Rust, TypeScript, JavaScript and Python)
- `dead-code --limit` (50 unless given) and the MCP tool now give the findings with the highest confidence. Before, the search stopped at the first 50 in the order of the file names, so stronger findings in later files were left out
- Calls in the arguments of common Rust macros are now read: `assert_eq!(load(), 1)` in a test counts as a use of `load`, and so do calls in `format!`, `println!`, `vec!`, `matches!` and others. Before, no call in a macro was in the index, so reports missed callers, above all tests
- Express and Fastify routes, logging, error handling and telemetry are now read from `.js`, `.jsx`, `.mjs` and `.cjs` files too, so `endpoints`, `affectedFlows` and the risk reasons for routes cover projects in plain JavaScript. Scripts shortened by a tool, such as `.min.js`, are left out, and data models of JavaScript files are still not read
- In Express and Fastify projects the handler of a route is now the last argument: for `router.post('/users', requireAuth, createUser)` it is `createUser`, before it was `requireAuth`
- A function that a route of its own file names as handler now has the entry point kind `HANDLER` in the index, in `.js` files too, so `ledgerful dead-code` does not name it as unused
- When several functions of a file have the same name, such as `label` of two types, each now has its own entry point kind. Before, only the first got one and the others counted as internal, so `ledgerful dead-code` could name public functions and tests as unused
- A Rust test or test helper with the name of a function in the same file no longer replaces that function in the index. Before, the later of the two was kept, so `render` could be reported as a test, with the calls of the test. The one in the tests is now listed as `tests::render`. An impact report also keeps the two apart: a function that is added beside a test of its name is told as added, not as modified
- Files in a top-level `__tests__` or `spec` folder now count as tests, as they did in any other place
- In scripts, `page.locator(..).count()` is no longer linked to a function `count` of the project, a function imported from Node such as `relative` of `node:path` no longer to one of the project, and code outside tests no longer to a function of a test file by its name alone
- A plain call in a script now follows an import from an alias such as `@/lib/api/user`, and a default import when the function has the same name, as a JSX tag did already. Of several files with an alias such as `@/` the one in the caller's own project is meant, first in its `src` folder; when that leaves two folders or only other projects, the call stays ambiguous
- The risk reason `Structurally coupled` tells the file of a caller that has the name of what it calls: `load (src/data.ts) calls load`
- Environment variables of scripts are now read with their whole name, so `process.env.SystemRoot` is no longer reported as `S`. All names of `const { A, B = "x" } = process.env` are read, also with templates, objects or functions as defaults and with a type behind the list; before, only a list of one name was. `process.env.A === "1"` no longer counts as a write, and `??` counts as a default like `||`
- `ledgerful index` no longer stops with a panic in a file with a `fetch`, `axios`, `requests` or similar call behind a letter whose small form has another length, such as `İ`
- Indexing documents no longer runs without end when a short paragraph with a letter outside ASCII stands before one that is longer than a chunk. Some short paragraphs in other letters gave dozens of almost equal chunks there
- `ledgerful index` no longer stops with a panic at a long log call, metric, error, route or Makefile command (more than 200 bytes) with a letter outside ASCII, such as `é`, `漢` or an emoji, where the text is shortened
- `.mjs`, `.cjs`, `.mts` and `.cts` files are now indexed like `.js` and `.ts` files: functions, calls, imports, complexity, environment variables and tests. `hotspots` leaves out `*.test.*` and `*.spec.*` files of every script extension
- A test is no longer linked to a function of another language (C and C++ aside) that only shares a name. Before, a script test that imports `join` from `node:path` counted as a test of every Rust function `join`, so `verify --scope fast` could select tests by the name of a script
- A script import such as `./x` or `./x.js` now means one file when several, such as `x.ts` and `x.js`, exist beside each other; before, their calls could stay without a target
- Files with JSX are now read as such everywhere. Before, a React component in a `.tsx`, `.jsx` or `.js` file often had no complexity, and entry points, imports, exports and search passages after a piece of JSX could be missing, in `.tsx` files also routes, data models, logging, error handling and telemetry
- Calls in `.tsx` files with JSX are now read; before, many of these files gave no call at all, not even outside the JSX. Calls in `.js` and `.jsx` files are read too, except in minified files, and no call is linked to a function of a `.min.js` file. A function in a `.js` file with JSX is no longer missed. `<Row />` counts as a call of the function component `Row` that the file declares or imports. So `blastRadius`, `structuralCouplings`, the risk reasons and the suggested tests now see the users of React function components and of JavaScript functions
- A call inside a function that the index does not hold, such as a handler written inside JSX, a function literal in Go or a lambda in C++, now belongs to the indexed function around it. Before, it was dropped
- A call now belongs to the function it stands in. Before, when several functions of a file had the same name, such as `new` of two types, all their calls were given to the last of them, so the wrong function could be named as a caller and the others seemed to call nothing. Run `ledgerful index --incremental` once; until then the call graph reads as incomplete
- The risk reason `Structurally coupled` names at most two callers of edited code. It now names those outside the change first and tests last, and gives the same sentence twice only when no other caller is left. Before, it took the first two by name, often tests, while a caller in another file went unnamed
- Two files that are usually changed together are no longer a risk reason when the change touches both. Before, each such pair added weight, so a change that left nothing out could read `high` for that alone. The pair stays in `temporalCouplings`, but when that list is cut at its limit, pairs with a file that was left out are now kept first
- A temporal coupling now counts only for a change of the file its percentage is about. Before, editing a file that changes in nearly every commit, such as a contract document, reported `often change together (99%)` for many files that it is seldom changed with, raised `riskLevel`, and added those files to `readSet` and to the predictions of `verify`. The reason now reads `High temporal coupling: A is usually changed together with B (99%)`. When no saved coupling applies, `verify` reads the Git history again; if that succeeds and none applies, it no longer says that coupling data is missing. The alerts of `watch` follow the same rule
- An undeclared environment variable that a file referred to before is no longer a risk reason when the change adds or edits no line that refers to it and the previous version is known. Before, each one in a changed file gave a warning and weight for any edit, so an unrelated edit could read as high risk. `riskLevel` can be lower than before. Runs with `--paths` are unchanged.
- A Rust item with `pub(crate)`, `pub(super)`, `pub(self)` or `pub(in ..)` is no longer called public. Its risk reason says `Internal symbol` (for `--paths`, `Internal API present` when the file has no plain `pub` item) and has the level of the same change of a public symbol (0819). Narrowing a `pub` item is still told as a change of a public symbol. In the short list of `change-context`, an internal reason, also of a removal, never takes the place of a kind of public reason.
- Each name of a Rust `pub use` list is now compared by itself. Before, the list counted as one symbol with its last name: one more name was told as a removal and an addition, a name at the front was not named, and a new order was told as a change. A list that changes as a whole now gives a reason for each of its names, so `riskLevel` can be higher or lower than before. The index, `symbols` and search do not change.
- Commits no longer lose their ledger entry or get the name of another commit in these cases. With `commit.verbose` or another `core.commentChar`, a commit made in an editor got no entry, and the next commit was recorded in its place. After a `post-commit` hook that did not run, or a commit that failed late (for example at signing), a later commit could get no entry or one under another commit's name. In observe mode the next commit now records the entry that was left, or rolls it back with a reason. A transaction that you opened yourself with `ledger start` is no longer rolled back by the hooks. The reason of a commit made in an editor no longer contains the help text of Git (`# Please enter the commit message ...`). A kept promote-failed entry now says that the new commit gets no entry until you recover it.
- `ledgerful change-context` says when its list of affected routes is shortened (5 routes, or 10 with `--detail standard`). The shortened list starts with the routes whose handler was edited or removed, then those whose handler calls such a function. Before, the route that changed could be missing. The list of up to 20 routes in `scan --impact` is cut in the same order.
- In a provider list, a cloud entry that is asked without its key now says so and names the service, instead of `Local model server is not configured`. When no listed model is set up, the message names the listed services (not when the cloud is forbidden). A listed cloud entry that brings its own model or address no longer needs the same setting elsewhere. An empty `model` means the default of the service. A service put in with `LEDGERFUL_ASK_PROVIDER_1` (to `_4`) no longer gets the model, address and key name of the service it replaces. A list whose only `local` entry has its own address works without another setting, with `ask --backend local` too, and the question is then sized for the local model instead of for Gemini.
- A project's settings file accepts `openrouter` as the name of the service in `[[ask.providers.priority]]`, like `LEDGERFUL_ASK_PROVIDER_1` does. Only `open_router` worked there, and the documented name made the whole file unreadable. The message about an unreadable settings file now names the line.
- `ledgerful doctor` and `ledgerful config verify` name the service that answers `ledgerful ask`. With OpenRouter or Ollama Cloud, chosen with `config models` or because only their key is set, both said `Local`; with nothing set up they said `Gemini`, and with answers switched off `Local`. They now say `OpenRouter`, `OllamaCloud`, `None` and `Off`, and tell when the key is missing. For those setups only the report was wrong, not where questions go. `config verify` also follows a project's provider list, as `doctor` does. In `config verify --json` the row `type` can have these new values, or the listed services in order (a listed local model without an address as `Local, not set up`), and `api_key_status` can be `API key or settings missing`. The host shown for a local server no longer includes a user name from its address.
- **Breaking:** Each entry of a project's `[ask.providers]` list asks only the service it names. Before, without a local server, `local`, `openrouter` and `ollama_cloud` entries could all be answered by any cloud service whose key was set, so a list of only `local` could send a question to the cloud. A listed `local` without an address is now reported and skipped. The `model` of an `openrouter` entry is used, unless `OPENROUTER_MODEL` is set. Details in `docs/breaking.md` (0773).

### Security

- `ledger export-public`, `export evidence` and `ledger adr export` no longer present the ledger entries of another project as your own. A project linked with `federate` keeps copies of the other project's entries, and these exports included their texts, in the evidence also as decision files. Now only your own entries are exported and counted, also those that `ledgerful sync` brought from another device. `export-public` tells how many it left out, and the evidence says it in `index.md`. If you published a bundle or handed over evidence from a linked project, make it again and replace the old one; decision files of the other project that `ledger adr export` wrote before stay until you delete them. `ledger export-provenance` still lists all entries, with their `origin`

## [0.2.26] - 2026-12-25

### Added

- A changed `Cargo.toml` or `package.json` now gives one risk reason for each dependency that is added, changed or removed, and one for a new or deleted manifest. Before, a new dependency could read `Minimal changes detected`. Normal and build dependencies also add weight, so `riskLevel` can be higher.
- Add `ledgerful config models`, which sets for the whole machine whether answers and embeddings are off, served by a local server, or (answers only) by one cloud provider. The choice is in `machine.toml` in the user config directory and applies to every project. `off` and `local` also forbid cloud answers, except when a cloud `--backend` is named on the command line. An unusable file turns both sides off, and `config verify` and `doctor` report it. Answers can also have a backup of the other kind (`--backup local|cloud|none`, `--backup-url`, `--backup-model`, `--backup-provider`), asked only when the default did not answer; the `ask` trailer then names the model that answered. See `docs/installation.md`.
- Add `[verify] pre_push = "committed"`, which makes the pre-push hook check the commits that are pushed instead of uncommitted changes only. It is off by default. When pushed commits are compared, a refusal of the quick check says that nothing was verified and does not block the push unless `gate.mode` is `enforce`. A failed check blocks as before, and so does a refusal when nothing can be compared and the usual check runs. The verify block of the hook is now template v3; refresh older hooks with `ledgerful doctor --apply-hook-refresh`.
- A saved verification now says what it covered: a quick check (with the `--base-ref` ref and merge base), a full run, configured steps or your own command. `ledgerful review` and `ledger audit` show it in `--json` and in text. Runs saved by an older version read as `scope not recorded`.
- Add `ledgerful verify --scope fast --base-ref <ref>`, which checks a committed branch before a review or a push. It plans for everything that differs between the merge base of the ref and `HEAD` and the files on disk, checks whitespace from that merge base, and reports `baseRef` and `baseCommit` in `--json`. An unknown ref, a shallow clone, a missing merge base or a Git failure stops the run with the reason. Without the option the quick check still sees uncommitted changes only.
- Let `ledgerful verify --scope fast` run an already-installed Jest 28.0.0 through 30.5.2 on Linux for projects whose test script is exactly `jest`, without lifecycle scripts. It runs `jest --findRelatedTests` for each changed code file (at most 4), passes only if Jest's own report shows that tests ran and none failed, and reports how many ran. When the first failure is that Jest finds no test for a changed file, the terminal output (not `--json`) says what to do, unless a long warning hides Jest's message. Coverage thresholds are not checked. macOS is refused as not tried, and Windows because Jest there can run other tests than the related ones without showing it. A quick check can miss affected tests.
- Let `ledgerful verify --scope fast` run an already-installed Mocha 11.0.0 through 12.0.3 on Windows and Linux for projects whose test script is exactly `mocha`, without `pretest` or `posttest` scripts or Mocha settings. It selects changed tests and tests found by name, refuses changes it cannot check, and reports how many tests ran. A quick check can miss affected tests. The automatic full plan still skips the `test` script.
- Let `ledgerful verify --scope fast` check a Vitest project on Windows: for Vitest 5.1.2 and 4.1.12 it runs `vitest related` on each changed code file (at most 4), declines before running anything when a Vitest or Vite settings file that Vitest looks up by name mentions `mergeReports` or cannot be read as text, has a small Ledgerful reporter record whether Vitest replayed saved results, stops a run that exited 0 with `Could not verify:` when no test actually ran, when a setting hidden in another file made Vitest replay saved results, when type checking or the file-module cache is turned on, or when its JSON report or run receipt is missing, unreadable or contradicts the exit code or itself, and otherwise passes and says how many tests ran and that a quick check can miss some. Vitest was observed by hand on one Windows machine; CI never runs it.

### Changed

- **Breaking:** the first command of this release upgrades the project database (`ledger.db`) to schema 64. An older `ledgerful` can still read it but no longer write to it, and Git commits and pushes are blocked while an older one runs in the hooks. Update every copy on the machine, see `docs/breaking.md`.
- When `ledgerful change-context` cannot list every risk reason, it now picks them by kind in turns, what the change did before circumstances such as temporal coupling, with removals and changed signatures first and surroundings such as ADRs last (all ADRs are one kind), and reports the number left out in `riskReasonsOmitted`. Before, it cut the alphabetical list, so coupling lines could hide the edited symbols. Lists that fit are unchanged, and so is `scan --impact`.
- When a change removes a function or deletes a file, the code that still calls it is now listed among the direct callers, in `scan --impact` and `ledgerful change-context`. Before, these calls, which no longer work, were missing. Public functions of a deleted file now also raise the `Public symbol removed` reason, unless another changed file gained one of the same name. With an index built after the edit, a call is listed only when what is written points at the removed function, so some can be missing.
- When a change edits some functions of a file and leaves others alone, callers of the edited ones now come first. Before, the list of callers was sorted by path and cut at 50, so callers of untouched functions could push out the ones that matter. `ledgerful change-context` lists their files first in `mustTouchSample` and `readSet`, and when the list is cut, the note says how many callers of edited symbols are shown. Callers in the changed files themselves come after callers in other files. Callers of untouched functions are still listed when there is room.
- `ledgerful index --analyze-graph` writes each test once into the graph. Before, it wrote the same test again for every function the test covers. What the graph holds does not change, except that the link kind and evidence shown on a test with several links no longer depend on the order of the writes.
- **Breaking:** without a machine model setting, a configured local model that does not answer, fails or is refused is no longer replaced by a cloud provider. The request stops, nothing is sent out, and the error names how to allow the cloud: `ledgerful config models --answers cloud --provider <name>` for the computer, or `ledgerful ask --backend <name>` for one question. A cloud `--backend` now goes to that provider at once, the cloud entries of an `[ask.providers]` list are not used while a local model is configured, and the interactive Gemini question defaults to no. Without a local model, configured cloud providers answer as before, except that a named `--backend` is the only one asked and needs its key. See `docs/breaking.md`.
- **Breaking:** a model variable in the environment (such as `LEDGERFUL_LOCAL_MODEL_URL`) now wins over the same value in the project config; before, the project won. `ledgerful init` no longer writes model server addresses. The addresses that earlier releases wrote still work, and give way to a machine choice and to the variable. See `docs/breaking.md`.
- `ledgerful search --semantic` sends one embedding request instead of three when the server answers, and `ledgerful ask` no longer asks the model server again for the same question, so both answer sooner where the server or a proxy before it is slow. Messages about a missing or unreachable server are unchanged.
- `ledgerful index --incremental` no longer builds the call graph, routes, data models and observability patterns again when no source file, generated directory, table or program build changed since the last complete run. These steps took most of the time of such a run. Documents, CI gates, deployment files, settings, links to tests, services and the search index are brought up to date as before. The output says `Up to date`, and `--json` has `up_to_date_steps`. A run after a source change takes as long as before.
- Semantic search now finds the nearest snippets exactly in stores of up to about 50,000 snippets; before, the approximate index missed some of them. Building that index takes seconds instead of minutes. The first `ledgerful index --semantic` after the update builds it again once. A text index on snippets that no query read is removed. See `docs/breaking.md`.
- The graph store moves to `cozo-redux` 0.9.2 (`4a3cf378`). Semantic search, `viz` and impact analysis take less time in large stores. Each long read of the graph can use up to eight more connections and threads, and so can each long join; they only read. While another process writes to `ledger.cozo`, each write waits up to five seconds before it reports `database is locked`, and the index for semantic search builds faster. Two processes that create the graph at the same moment can no longer mix its rows. The outdated packages `fxhash`, `bincode`, `atomic-polyfill` and `chrono-tz` are gone, and so is an old `memmap2` with a known memory safety flaw (RUSTSEC-2026-0186). Seven exceptions of the security check that are no longer needed are removed. See `docs/breaking.md`.
- Indexing, the commit hooks and search chunking now compile each tree-sitter query once per process instead of once per file. Results are the same.
- `ledgerful index` builds the call graph, routes, data models and observability patterns on up to four processor cores, and reads each Rust file once instead of three times for the observability patterns, so a run after a source change is faster. Results are the same.

### Fixed

- An edit of only the inline tests of a Rust file (`#[cfg(test)]`) is no longer a high risk. It gave `Private code changed` although the production code was the same. `Structurally coupled` now names only functions that were edited, added or removed, or that could not be compared; it also named callers of untouched functions in a changed file and added their weight. `riskLevel` can be lower than before for the same change.
- `ledgerful watch` keeps the callers of a changed file. Saving a file removed the calls into it from every file that had not changed, until the next `ledgerful index`, so callers, blast radius and affected tests showed too little. They now stay when the function is still there with the same name and kind and, for Rust, the same visibility and number of parameters (an index of an older release has these two only after the next `ledgerful index --incremental`). Otherwise, also after a rename, a deletion or a file that cannot be read, the call is kept as unresolved until the next `ledgerful index --incremental`.
- Semantic indexing and search now keep their connections to the embedding server instead of opening two for every request of 8 snippets. A large index, or two runs close together, could use up the ports of the computer and fail with `os error 10048` or `Local embedding model server is unreachable` although the server worked.
- A plain call now follows its import. `use crate::a::load; load()` was `AMBIGUOUS` when another file also had a `load`; it now links to the one the import names, also with `as`, through `pub use`, from integration tests and binaries through the package's own name, and for relative TypeScript and JavaScript imports and Python `from` imports. A name imported from another crate is no longer linked to a function of the project with that name, and neither is a call of a parameter or local variable. Callers, blast radius, tests of a change, dead code and the dashboard change with these links. The call graph reads as incomplete until the next `ledgerful index` builds it again.
- A Rust call is no longer linked to a function that it cannot reach: a private, `pub(super)`, `pub(in ..)` or `pub(crate)` function seen from outside its scope, or a function with another number of parameters than the call has arguments. A call such as `handle.abort()` of another library was linked to the only method of that name in the project. For the same reason a Rust method call named `build`, `close`, `finalize` or `query` is no longer linked by its name alone. Callers, blast radius, affected tests, dead code and the dashboard change with these links. The call graph reads as incomplete until it is built again; the first `ledgerful index --incremental` reads all Rust files once more to do so. See `docs/breaking.md`.
- **Breaking:** each symbol and test of the code graph now has its own node, named by file and qualified name. Before, symbols of one name in different files were one node and shared their callers, so PageRank, the dashboard graph and `watch` could show or remove the wrong one. A call that could not be resolved no longer makes an edge, and a graph build now removes symbols, tests and calls that no longer exist. Run `ledgerful index --incremental --analyze-graph` once after the update; until then the graph commands and the dashboard answer say that the graph must be refreshed. `graph path`, `graph export --entity` and `viz --entity` also take a name that only one symbol has. A decision record that names a symbol without a file is linked only when exactly one symbol has the name. Dead-code answers of the MCP tool and of impact analysis now use the same call data as `ledgerful dead-code`. `index` prints `Max entry points reaching one symbol` instead of `Max reachable`. See `docs/breaking.md`.
- `ledgerful index --semantic` saves whole files in portions while it runs, so an error of the model server, Ctrl+C or a kill keeps the finished files and the same command goes on with the rest, also with `--full`; before, all embeddings were lost. `ledgerful search --semantic` in a moved or renamed repository now names the command that indexes it again, and `ledgerful index` completes a `.ledgerful` folder without `state/` instead of failing with `unable to open database file`. See `docs/Semantic-Search.md`.
- Messages about the model say what is true: the web status no longer calls an unset or switched-off model reachable, the `ask` trailer names the provider that answered, an unreachable local server says which command or environment variable changes its address, `ask` without a model names the command that sets one, `doctor` no longer calls a server without a model name not configured, `doctor` names model lines that an earlier `init` wrote, a project config that cannot be read is named and no longer drops the machine's model address for `doctor` and the web status, and a refused config directory leaves no empty folder behind.
- The dashboard knowledge graph (`GET /api/knowledge-graph`) answers much sooner on a large store. With `focus=changed` it now starts from the changed files themselves; before, an ordinary code change got the unfocused graph without a word. When the limit cuts a focused graph, the changed nodes are kept first, then those one and two hops away. `truncated` is now true whenever the limit left nodes out, also without focus.
- `ledgerful change-context` now suggests the tests of the change first: test files that the change adds or edits, then linked test files by how much of the change they cover. It says that the health report is missing, stale or unreadable instead of `readyForPublish=false`, and lists only functions as untested, because the index links tests to single functions or to whole files; `scan --impact` shows the same shorter list.
- Calls are no longer linked to a target that the language does not allow: a function of another language, a method or a function that is not imported for a plain Rust call, or a test, bench or example program for a call by name from product code. `dead-code` no longer calls the implementations of a called project trait method, `Drop::drop`, or a free Rust function that an unlinked plain call names, dead. A Rust function exported to another language, for example by `wasm_bindgen` or `pyfunction`, is public API. Callers, impact and dead-code results change. An existing call graph reads as incomplete until `ledgerful index --incremental` builds it again. See `docs/breaking.md`.
- `ledgerful search` answers an ordinary question: in a query of several words, sentence punctuation no longer selects regex mode, and text such as `a file's encoding` is searched instead of ending in a syntax error. `ledgerful ask` and MCP search get the same fix.
- The two code graph lookups of `ledgerful ask` work; before, the model got at most an empty heading, which `kg` still counted. The neighborhood (questions with `--semantic`, or about a definition or a concept) lists the direct callers and callees of the definitions that semantic search retrieved, with file paths, only for calls resolved to one definition, at most 50. When a global question retrieves nothing else, graph nodes whose label holds words of the question are listed. A lookup that cannot run is logged and shows as `kgNote=failed` instead of `no-match`. The unused text index on graph labels is no longer created, and the next `ledgerful index --analyze-graph` removes it from an existing store.
- After an update, commands that only read, such as `ledger status`, `symbols` and `session`, no longer fail with `Schema mismatch detected` while the database is upgraded all the same. The first ordinary command upgrades it, says so once and answers; a few commands that do not need it, and the MCP server process itself, leave it as it is. A command that writes to a database that a newer Ledgerful upgraded now names it as such, with both versions and what to do; before, the message was only `migration number that is too high`. Recording command times never upgrades a database.
- `ledgerful index --export-docs` writes only documents with content: `module_map`, `module_summary`, `dependency_graph`, `symbol_index` and `ci_pipeline_map`, built from the SQLite index; before, most files were empty or held one sentence, and an unknown `--doc-type` name or a failed write did not fail the command. See `docs/breaking.md`.
- Rust `Self::name()` calls are now linked to the function of the same type, and calls with type arguments such as `x.get::<T>()` or `Type::<T>::new()` are read as ordinary calls, so callers, impact and dead-code results change. An existing call graph reads as incomplete until `ledgerful index --incremental` builds it again. See `docs/breaking.md`.
- A Rust method call such as `path.join()` or `result.expect()` is no longer linked to an unrelated function or method of the same name, so callers, impact and dead-code results change. An existing call graph reads as incomplete until `ledgerful index --incremental` builds it again. See `docs/breaking.md`.
- The MCP tool `verify_plan` no longer replaces the saved scan and impact reports. It is a preview, but a later full verification or review could read its report in place of the one that you made, for example of a branch.
- `ledgerful index --analyze-graph` removes a Cedar policy from the graph when it is deleted and other policies remain, and the principals, actions and resources that no policy names any more; before, the policy stayed. Nothing is removed while a policy file cannot be read or parsed. The cleanup no longer searches all edges for each of them, which took about 20 of 95 seconds on this repository.
- Rust logging is counted correctly: `tracing` and `log` macros such as `info!` were missed while calls around them counted, telemetry is now spans and `#[instrument]`, and test code is marked. No logging, error handling or telemetry delta is reported on an existing index until `ledgerful index --incremental` has read it again. See `docs/breaking.md`.
- A call through an imported Rust type (`use crate::a::Type; Type::method()`, also through a re-export, `super::`, `self::` or an alias) was stored as unresolved, so its caller was missing from `review`, `change-context` and affected flows. An existing call graph reads as incomplete until `ledgerful index --incremental` builds it again. See `docs/breaking.md`.
- A Rust route attribute (`#[get("/users")]`) is found when other attributes stand between it and the function; such a route was missing from the index. Attributes without a path (`#[trace]`) are no routes any more, and the path no longer includes further arguments. Run `ledgerful index --incremental` once to read them again.
- A route or data model of a changed file is a risk reason only when the change adds, edits or removes it, or edits its handler or declaration. Before, each one that the index held for the file counted, so a small edit in a file with many routes read as high risk. Removed ones are now named as removed. Where the previous version cannot be compared, all still count. See `docs/breaking.md`.
- A path rule that matches only a file *predicted* to be affected no longer replaces the automatic checks where `verify` builds the full plan; its commands are added to them.
- The full check (`ledgerful verify --scope full`) applies the path rules of `rules.toml` to the change in the work tree. Without a saved impact report it left them out, and with a report of an older change it ran the rules of that change, also on a clean tree after a commit. `--health` also looks for the programs of these path rules. When the changed files cannot be listed and there are path rules, `fallbackReason` and the output say that these were not applied.
- The first change-evidence request after `ledgerful web start` could be refused with 503 `scope-unavailable`, because the daemon served requests before it had opened its database. It now opens it first. When the isolated reader on Linux knows why it refused, `causeCode` is now `companion-missing`, `no-live-owner` or `changed-during-read` instead of `guard-unavailable`.
- `verify` predictions no longer take the callers and tests of every symbol that shares a name with a changed one (`new`, `text`). In a full plan, predictions decide which path rules add their commands, so a shared name no longer brings the commands of an unrelated file. Calls that are known only by name count only when the name cannot mean an unchanged symbol.
- `change-context`, `scan --impact`, `review` and affected flows no longer start from a symbol of an unchanged file that has the same qualified name (`DirGuard.new`) as a changed one. Files that must be checked, callers, test gaps and routes of the wrong symbol are gone.
- A merge commit from `git merge` or `git pull` now finishes its ledger entry and is indexed; before, the entry stayed pending and blocked the next push under `enforce`. Such a merge no longer takes over an open transaction. Existing projects run `ledgerful doctor --apply-hook-refresh` to add the `post-merge` hook.
- Indexing a changed file again (commit hook, `--auto-index`, repair of the quick check, `watch`) deleted its environment variable references, data models, API routes and logging, error handling and telemetry patterns, so risk after a commit could read lower than it was. They are now written again. Where rows can still be missing (more than 100 files or 2 MiB of files indexed again in one run, an index of an older release), reports say so and name `ledgerful index --incremental`, `cleanDiff` is not given, and `index --check --strict` fails. See `docs/breaking.md`.
- A variable that a changed file reads several times now gives one reason and one risk weight for that file, not one per read. Some risk levels are lower than before. `envVarDeps` holds one entry for each variable and file.
- `ledgerful review` on a range now compares with the merge base of the range, so `affectedSymbols` names the changed symbols first and not the first names of the alphabet. A file that differs on disk from the head of the range is not compared; its names follow the changed ones, as far as the limit of five allows. A deleted file names no removed symbols.
- The editor no longer notes every public symbol of a changed file, only those that a risk reason names.
- `verify` and its predictions no longer call every undeclared environment variable a `New env var dependency`; they say `Undeclared env var in a changed file`.
- A row of `verify-history.json` with a `coverage` value of another shape no longer makes the whole history unreadable. It reads as `scope not recorded`, and the next run writes old rows back as they were.
- A quick check of a Rust project whose root `Cargo.toml` is missing, cannot be read or does not parse, or of a project without a planner, that ran no step no longer prints `Verification passed`. It prints a `No checks ran:` line and is saved as "no checks ran", as Deno, Python, Go and Node runs are. Exit codes and `ok` are unchanged.
- `change-context`, `impact` and `scan --impact` now name only what really changed. Before, every public symbol of a changed file was called modified, `topSymbols` was the first five names of the alphabet, and every undeclared environment variable of a changed file was called new. Now each symbol is compared with the previous version of its file, together with the decorators, attributes and keywords in front of it; with `--base-ref` that is the merge base, so signature changes that are already committed are reported too. A removed public symbol is reported as removed. Changes that no public symbol names are reported per file, as `Code outside known symbols changed` or `Private code changed`. Comments, blank lines and moved code give no reason. A symbol that did not change adds no risk weight, so some changes now get a lower risk level than before. Others get a higher one, because these now add risk weight: a removed public symbol, or one that stops being public; changed code outside known symbols, also beside an edited public symbol (not in a test file without public symbols); edits in renamed files; the public symbols of a file that can no longer be read; and, with `--base-ref`, signature and runtime usage changes that are already committed. When the previous version cannot be read or parsed, the reason says `in a changed file`. Edited symbols in renamed files are now reported. A deleted file still gets no reason per symbol.
- The quick check of a Rust project (`verify --scope fast`) now names the changed Rust sources for which it knows no test, such as a new or deleted file beside one that has tests (in `--json`, also with `--dry-run`: `changedSourcesWithoutTests`). Before, it passed and did not say so. Whether it passes or refuses, and which tests it runs, do not change.
- `change-context` now says when callers are unknown because the index has no call graph, and lists `ledgerful index --analyze-graph` as a next step. Before, the empty result looked like a change that affects nothing.
- Stop presenting a call graph with missing calls as complete. Indexing a file again (after a commit, by `watch` or by `--auto-index`) drops calls into and out of it; `change-context` now says `Callers may be missing` and lists `ledgerful index --incremental` instead of `No reverse callers found`. After a commit the post-commit hook rebuilds the call graph when the last build took at most a third of what is left of its 10 s budget, so a commit can take about 3 s longer. If a rebuild does not finish, the hook does not try again until another command has built the graph; running `ledgerful index --incremental` just before a commit keeps the graph complete. The build also restores the entry points of files that were indexed again, so a rebuilt graph does not list code that only `main` calls as dead, and it no longer holds the database lock while it reads the source files. Unless the graph is complete, `dead-code` warns, reports `callGraphState` in `--json` and refuses `--prune`, and `dead-code --auto-index` builds it first. The MCP `dead_code` result says so in a second text block; the findings array is unchanged. A database from an earlier release counts as incomplete until the next `ledgerful index`.
- Make the dashboard graph readable. Nodes no longer sit on top of each other, links go around other nodes, long names are shortened with the full name kept for assistive technology, and a legend explains the kinds of node on the page and what the border colour means. Search finds nodes by name or ID and steps through the matches. Focusing or clicking a node brings it into view with its ring and as much of its name as fits; the focused node, or the current match while the search box has the focus, stays in view when the window changes size. The graph can be moved by dragging and zoomed with the mouse wheel or buttons; when the graph area has the focus, the arrow keys move it and the plus and minus keys zoom. The details of a node list its links to other nodes on the page. Nodes show what they are (a file, a symbol, a recorded change), a recorded change shows its summary and reason, and a risk that nobody rated says "Not rated". The page says when a link has no clear path and is not drawn, and when the server sent only part of the graph.
- Commit faster on Windows without a running local model. When the commit hook drafts an intent, which it does for most messages that are not a Conventional Commit with a body, it waited about 2 seconds for a model that was not there. It now gives up within 0.3 seconds, usually with the reason that the model is not reachable.
- Make the embedded dashboard talk to the daemon that served it, so `ledgerful web` works on a port other than the default. The access token form says which address the token is for.
- Keep change evidence working in repositories with symbolic links or submodules: changed links and submodules are counted as omitted file rows without being shown or read, comparisons stay unavailable for those pairs, and recorded verification attempts remain visible when a parent tree cannot be checked strictly.
- Keep no-check verification runs out of pass counts in `ledgerful review` and `ledger audit`: `review --json` reports marked history only in omit-empty `ciEvidence.noChecks` / `historicalNoChecks` with omit-false `noChecksTruncated` / `historicalNoChecksTruncated`, `audit` reports it only in omit-empty `ciTrendNoChecks` with omit-false `ciTrendNoChecksTruncated` and prints `NO CHECKS (reason)` in the human trend instead of `PASS`, a current-head no-check row alone leaves review status `unverified` even with zero changed files, failing rows with a marker stay ordinary failures, unknown or empty reasons render as `unknown` without echoing stored text, and histories without a marker serialize byte-identically.
- Stop three human messages from saying something untrue: `ledgerful scan --base-ref` now prints `Compared with: <ref>` and `Files changed: <n>` with no staged or unstaged column instead of `State: DIRTY` and `Staged`; `ledgerful scan --pr` prints `Range: no changes` or `Range: has changes` instead of `Range: CLEAN` or `Range: DIRTY` while keeping `Files changed`; and when no index date is recorded the stale-index warning says no full index has been recorded and names `ledgerful index`, and the auto-index message says the age of the index is unknown, instead of printing `999 days`. JSON, exit codes and stored values are unchanged.
- Make `ledgerful verify --scope fast` on a Node project say what ran, and stop when it cannot check a change. A run that executed `node --test` now prints `Verification passed: <n> check(s) ran and succeeded (...)`; a clean tree or a documents-only change still exits 0 but prints `No checks ran:` and the reason; and an uncommitted change that is neither a document nor something the Node check can run now stops with exit 1 and a reason that names the file, instead of printing `Verification passed` with no check run. Changes that stop now: a lone `.mts` or `.cts` file, `.gitignore`, `.npmrc`, `.nvmrc`, `bun.lock` or `bun.lockb`, a file under `docs/` that is not a document, a file under `packaging/` or a `scripts/bump-manifests.*` script, a source file renamed to a document path, and any such change in a project with no `node --test` test script. (A change to `package.json`, `package-lock.json`, `yarn.lock` or `pnpm-lock.yaml` already stopped and still does.) A pre-push hook can therefore block a push while such a file is uncommitted or untracked (a stray `.DS_Store`, `.editorconfig` or `.env` counts unless git or the watch-ignore patterns leave it out): commit it, or run `ledgerful verify --scope fast --allow-full-fallback`, or set `[[verify.steps]]` in the project config. A lone `CONTRIBUTING.md` change, which used to stop, now exits 0 as a documents-only change, and other root project documents (`AUTHORS.md`, `CODE_OF_CONDUCT.md`, `NOTICE`) are treated the same way. A Node run that checked nothing is saved as "no checks ran" like Deno, Python and Go runs since 0.2.25. Exit codes of runs that passed by running a check are unchanged. `--scope full` on a Node project is unchanged and can still end in `Verification passed`.
- Make `ledgerful architecture check` and `architecture propose` (CLI and MCP) answer on Windows after a read-only SQLite client, such as an MCP `ledger_search` or `change_context` call, has left a zero-byte `ledger.db-wal` and a `ledger.db-shm` in `.ledgerful/state`. Both used to refuse that state (`ARCHITECTURE_STORAGE_UNAVAILABLE`, `STORAGE_UNAVAILABLE`). They now hold the database, the WAL and the shared memory with write sharing denied, certify that the shared-memory index records no frames, no backfill and no attempted backfill, and read the database as an immutable file with memory-only temporary storage, with no write and no new file. While they hold the files, another process that opens them for writing, such as a commit hook, can fail until the read ends (the check and proposal deadlines of 30 and 3 seconds are cooperative); retry afterwards. A non-empty WAL for a proposal, a rollback journal and a process that has the database open for writing are refused as before; Linux is unchanged.
- Commit faster, above all on Windows. Before each call of Git, Ledgerful checked its list of allowed programs by searching every folder of `PATH` for up to 56 other names. It now compares the names first and searches only when none matches; a denied command in your configuration still needs the search. What is allowed and denied does not change. On the Windows PC where this was found, a commit took 2.2 seconds with its `PATH` of 72 folders and 1.4 seconds with 4 folders, most of it probably these searches. Other commands that call Git gain as well. The hooks also read the author name and the last commit message themselves instead of starting Git three times, and open the ledger once less.
- Do not make every commit wait 2 seconds for a local model that never answers in time. After two timeouts the commit hook leaves the model alone for 24 hours, says so, and uses the commit message as before. Changing the model's URL or name ends the pause.
- The quick check of a Rust project (`verify --scope fast`) runs the tests in the Rust files you changed, also new ones that the index does not know yet, and names the changed test files with tests it is not known to run, because they are ignored, left out by the `default-filter` of nextest or not readable (in JSON: `changedTestsNotRun`). When no changed test can run and nothing else changed, it refuses. Before, a changed test file was left out, and a change of tests only was refused. A module is now linked to its own test file (`plan/tests.rs`, `state_tests.rs`), and such a file selects only its own tests instead of every test in a module called `tests`. Run `ledgerful index --full` once to add the new links. The check also refuses when a changed test file is linked to a test and the changed product code is not; before, that passed. A selection too long for one command line is shortened without losing tests, or refused with that reason.
- Keep the quick check working after a commit. Indexing a file again, which the commit hook does, deleted the links from that file to its tests and nothing built them again. In a small project `verify --scope fast` then refused with "test_mapping is empty"; in a larger one it could leave tests out without a word. The index now records that links are missing, and the quick check builds them again before it uses them. `change-context`, `tests`, `verify --explain` and `dead-code` say so when links may be missing and name `ledgerful index --incremental`; `dead-code --prune` refuses until then, because tested code could look untested. `index --check` reports the links as stale after such a commit, so `--strict` exits 1 until they are built. The commit does not wait for that; the first quick check after it takes longer, since it builds all links (about 2 s in this repository).

## [0.2.25] - 2026-12-18

### Added

- Make `ledgerful verify --scope fast` plan a Deno project: it runs `deno fmt --check` and `deno lint` on the changed script files and `deno test --cached-only` on the changed test files and the test files next to the changed sources, and it stops with the reason when it cannot find a test or meets a change it cannot judge (a config file, a Rust file, a style sheet). No new program is run, and other languages keep the existing refusal.
- Make `ledgerful verify --scope fast` plan a Python project: on a project whose only recognised project is Python it runs `python -m pytest` on the present changed test files found by name and the test files next to or mirrored for the changed `.py` files, and it refuses with the files and a remedy when it cannot. It does not run formatters or linters. A config, lock or docs-build file change that reaches the planner on a Python project (for example `setup.cfg` in a repository with a scanned `.py` file, or `docs/Makefile`) now stops with a message where it used to pass with no checks, and a repository with a Go, Java or similar root marker is not treated as Python. See `docs/verify-performance.md`.
- Make `ledgerful verify --scope full` plan `python -m pytest` on a Python project: on a project whose only recognised project is Python (a root `pyproject.toml`, `setup.py`, `setup.cfg`, `requirements.txt`, `pytest.ini` or `tox.ini`, and no Rust, Node, Deno or Go, Java or similar root marker) the full plan is now the two whitespace checks plus one `python -m pytest` over the whole project when it holds a file named `test_*.py` or `*_test.py` (letter case ignored); a project with no test-named file keeps the two whitespace checks and gets no pytest step or message. The step also runs for `--allow-full-fallback` after a fast refusal and for the full run that `--scope fast` starts when a change touches a shared-infrastructure path (`src/config/**`, `.github/workflows/**` and the rest of the shared-infrastructure list), so the pre-push check runs the whole suite on such a push. `verify --health` now expects `python` on `PATH` (it does not check pytest and runs nothing), `ledgerful init` lists `python -m pytest` among its commands while its Detected Stack still reads None (Neutral), and the MCP `verify_plan` preview lists the step. The step fails when `python` or pytest is missing, a test or its collection fails, pytest collects nothing (exit 5, for example when project settings change the file patterns) or the run passes the 400 second ceiling (step `exitCode` 124); pytest also leaves `__pycache__/` files that a later `--scope fast` can refuse. The Python refusal of `--scope fast` now points at `--scope full` and says it runs pytest only when `test_*.py` or `*_test.py` files exist. `[[verify.steps]]` and rule commands still replace the plan; Rust, Node, Deno and mixed projects are unchanged. No formatter, linter or type check runs and no other language is affected.
- Make `ledgerful verify --scope fast` plan a Go project: on a project whose only recognised project is Go (a root `go.mod`) it runs `go test` on the packages of the changed `.go` files and refuses with a remedy and, where applicable, the files or directories (the 6000-byte argument cap reports package and byte counts) when it cannot (no `*_test.go` file, module or vendor files, `testdata`, nested modules). It plans no formatter, linter or separate `go vet` command (`go test` itself runs a built-in subset of the vet checks) and does not test packages that import a changed package.
- Make `ledgerful verify --scope full` plan `go test ./...` on a Go project: on a project whose only recognised project is Go (a root `go.mod`, and no Rust, Node, Deno, Python or other foreign root marker) the full plan is now the two whitespace checks plus one `go test ./...` over the root module when the project holds a counted `.go` file (a regular file whose name ends in lower-case `.go` and does not start with `.` or `_`, and that is not under `testdata`, `vendor`, a folder starting with `.` or `_`, a nested module or a folder the search prunes); a project with no counted `.go` file keeps the two whitespace checks and gets no `go test` step or message. The step also runs for `--allow-full-fallback` after a fast refusal and for the full run that `--scope fast` starts when a change touches a shared-infrastructure path (`.github/workflows/**`, `src/config/**` and the rest of the shared-infrastructure list), so the pre-push check runs the whole Go suite on such a push. `verify --health` now expects `go` on `PATH` (it only checks that it is found and runs nothing), `ledgerful init` lists `go test ./...` among its commands while its Detected Stack still reads None (Neutral), and the MCP `verify_plan` preview lists the step. The step fails when `go` is missing, a test fails, a package does not build, `go test`'s built-in subset of the vet checks reports a finding (even in a package with no test file), the module needs a dependency or toolchain that is not available, `go` rejects the layout (for example a `go.work` that does not list the root module), or the run passes the 400 second ceiling (step `exitCode` 124); `go` may download modules or a toolchain according to the user's Go settings, and the Engine adds no flag. Nested modules are not covered. The Go refusal of `--scope fast` now points at `--scope full` and says it plans `go test ./...` only if it finds a qualifying `.go` file in the root module. `[[verify.steps]]` and rule commands still replace the plan; Rust, Node, Deno, Python and mixed projects are unchanged. The Engine plans no separate `go vet` command, formatter or linter (`go test` itself runs a built-in subset of the vet checks), and no other language is affected.
- Make `ledgerful verify --scope fast` plan a Node project that uses Node's built-in test runner: on a project whose only recognised project is Node and whose `package.json` `test` script is exactly `node --test`, it runs `node --test` on the changed test files and the test files beside the changed `.js`, `.cjs` and `.mjs` files, and refuses with a Node-specific reason, the files where it can name them and a remedy when it cannot, including for a source or test change on a Node project that uses another test runner. It runs no formatter, linter, type check or other test runner, does not run the tests of files that import a changed file, and `--scope full` on a Node project still runs no `test` script. The wider live dirty check that Deno, Python and Go projects have does not apply to a Node project: a lone `.gitignore` or `.nvmrc` change still passes with no steps.

### Fixed

- Fix `ledgerful verify --scope fast` on a Deno project that falls back to the full plan: changed documents are listed as not checked again when that plan has no format step (`deno fmt --check` or the project's `fmt` task), has a step other than the two whitespace checks, and the changes were listed.
- Docs: tighten ten sentences about `ledgerful verify --scope fast` on Node, Deno, Python and Go projects that were broader or narrower than the code (no behaviour change).
- Find regex matches on long lines and show a bounded preview of the match in regex and hybrid search.
- Report line additions, deletions and binary status for each changed file in prepared change evidence. Evidence prepared earlier keeps null counts until it is prepared again.
- Make `ledgerful verify --scope fast` refuse, instead of planning `cargo fmt`, `cargo clippy` and a scoped `cargo nextest` run, when the repository has no Rust project and the changed files need a Cargo plan. The refusal points at `--scope full` and `[[verify.steps]]`. Clean working trees and docs-only changes on such a repository still pass with no steps.
- Report the project's last scan time on the dashboard after a plain or base-ref `ledgerful scan`, not only after a clean-tree or impact scan. Scans that write no scan report (`--pr`, `--paths`, a read-only state directory) do not update it, and scan reports written by earlier releases have no time until the next scan.
- Show the dashboard home normally, with a "No changes in the last 7 days." note, for a repository that has been scanned but has no change in the last 7 days, instead of the first-run "No data yet" panel. The dashboard needs the project's last scan time, which is recorded after a plain or base-ref `ledgerful scan`.
- Make `ledgerful verify --scope fast` on a Deno, Python or Go project hand every uncommitted or untracked change of a legacy file type, as before, and now also every other change outside the top-level `.ledgerful/`, `.git/`, `target/` and `node_modules/` folders (except the `cargo` test shims and paths the watch-ignore patterns drop), to the language's fast planner. A lone config, lock or stub change in a repository with no scanned source file (for example `setup.cfg`, `deno.lock`, `go.work`), a lone non-document file under `docs/` (for example `docs/make.bat`, or `docs/notes.txt` on a Python or Go project) and a rename whose destination is such a path now stop with the planner's message where they used to pass with no steps. Which planner owns the project is read from the working tree when `verify` runs, so a change that removes or breaks the project's own marker, or adds another ecosystem's, is judged by the resulting project. A change that is already committed (a clean tree) is not checked by `--scope fast`, as before. `[[verify.steps]]`, `--scope full` and `--allow-full-fallback` are unchanged, and Rust, Node and unmarked repositories, and mixed repositories in which no Deno, Python or Go planner is selected, are unchanged. See `docs/verify-performance.md`.
- Make `ledgerful verify --scope fast` on a Deno, Python or Go project say what ran: a real pass names its checks, a run with nothing to check says `No checks ran` and why, documents left out are listed as not checked only on a run with steps whose changes were listed and that is not a Deno full fallback with a format step, and the JSON gains an optional `fastCheck` field. Exit codes are unchanged. The saved verification record of such a run is covered by the next entry.
- Save a `ledgerful verify --scope fast` run in which no check ran (Deno, Python and Go projects only: nothing examined, git unavailable, documents only, ignored paths only, or no steps planned) as "no checks ran" with its reason: the key `noChecks` in the SQLite run record and in `.ledgerful/reports/latest-verify.json`, and `no_checks` in `.ledgerful/reports/verify-history.json`. `overall_pass`, `passed`, `ok`, the exit code and every gate are unchanged. `GET /api/verify/health` describes the last run that checked something and adds a note when the latest run checked nothing (a healthy dashboard card does not show the note), `GET /api/verify/history` counts such a run as neither passed nor failed, and `ledger status --global` reports `NO_CHECKS`. The `verification_must_pass` policy rule, the ledger detail run list, `ledgerful review` CI evidence and the `ledger audit` trend still treat such a run as a pass, so the owner's rule is only partly implemented. Older records are not changed and there is no database migration.

## [0.2.24] - 2026-12-12

### Fixed

- Extract the MCP npm wrapper's verified Windows engine ZIP using the .NET Framework overload supported by Windows PowerShell.

## [0.2.23] - 2026-12-12

### Fixed

- Audit the full Linux release executable and verify it contains the embedded dependency list.

### Changed

- Carry forward the dashboard, embedding, Windows updater, direct installer, and MCP changes documented in the [unpublished v0.2.22 cut](#0222---2026-12-11).

## [0.2.22] - 2026-12-11

### Fixed

- Declare bearer authentication on the dashboard OpenAPI operations that require it and identify the two public bootstrap routes.
- Validate embedding response identity, count, and vector dimensions before indexing. Preserve character boundaries in long input and respect embedding-only endpoint configuration.
- Stage complete Windows release updates before replacing the installed executable and retain the previous executable for recovery. Force-unlock checks the exact running installation and serializes replacement.
- Verify the downloaded update's Sigstore bundle against the Ledgerful release workflow and requested tag before extraction or replacement.
- Require stable Cosign v3.1.3 or newer for direct archive installs. Verify the tag-specific release signer before extraction and make source builds an explicit choice.
- Verify MCP engine downloads against packaged platform pins. Custom tags require a trusted SHA-256. GitHub Releases and npm publish the verified wrapper tarball.
- Require a per-run capability and the advertised loopback origin before the visualizer sends graph data. Create public export keys with private permissions from the outset.
- Bound command capture after the direct child exits and report effective usage consent in the dashboard.
- Run the packaging tests for packaging-only pull requests and use the workspace Rust version for release builds.

## [0.2.21] - 2026-12-11

### Changed

- **Published package audit (0654):** the release audit can optionally install published archives with `cargo binstall` on native Linux x64, Windows x64, and both macOS architectures. The audit disables build and quick-install fallbacks and checks the installed binary against the checksummed release archive and requires an exact version match.

- **Engine PR scan and report Action:** both workflows now pin the action revision that updates the bundled toolkit dependencies, including resolving Undici 6.29.2 and removing Busboy. The pinned Ledgerful binary and checksum are unchanged.

- **Published macOS launch audit (0631):** the manual release audit verifies the Intel and Apple Silicon archives on native macOS 15 runners, including archive integrity, exact version and first initialization.

- **Release preflight requires a tag ref (0629):** the release workflow's first preflight step now refuses a run whose ref is not a tag; tag pushes and re-runs with `--ref vX.Y.Z` are unchanged.
- **Change-evidence 503 cause (0629):** a 503 scope-unavailable from the change-evidence route now includes an additive causeCode naming the check that could not be completed; reasonCode is unchanged.

### Fixed

- **Remote model readiness probes (0637):** each authorized probe now uses one deadline for DNS and TCP connection attempts. Expired DNS work cannot start a later connection; the caller-facing boolean API is unchanged.

- **Incremental index cleanup for legacy Windows paths:** deleting a source now removes its indexed symbols and related rows even when the index stores an older backslash spelling. If a deleted source has both spellings in the index, both rows are marked as deleted.

- **Default config template (0629):** on Unix the default config template is treated as host-controlled only when it is opened through directories outside the repository, decided from the opened handles and from repository roots bound when they are classified (a root confirmed absent is skipped, and a root found twice is bound once). A template that is refused, or whose repository root exists but cannot be resolved or bound, is still read, as repository config. A regular file, or a directory that is not a repository root, renamed into the accepted template path during the open is not detected and can keep host trust; a directory that is a repository root is still refused.
- **Third-party notices copyright lines (0630):** `THIRD_PARTY_NOTICES` now carries the upstream copyright line for 15 crates (the `tantivy` family, `jieba-rs` and `jieba-macros`, `inquire`, `dua-core` and the tree-sitter C++, Java and TypeScript grammars), each pinned by checksum in `about.toml`. Six crates (`block2`, `objc2`, `objc2-encode`, `objc2-foundation`, `quadrature`, `rsqlite-vfs`) still show the generic copyright text, because their upstream publishes no copyright line the generator can reach; `rsqlite-vfs` is a known gap: a dependency upgrade would enable a pinned clarification for it. A CI test lists the six with the reason for each and fails on any other placeholder line, and the vis-network attribution check now runs in the default test tier. Regenerating the notices now needs network access (`--locked`, not `--frozen`).
- **Incremental index removes deleted files in one transaction (0628):** the step of `ledgerful index -i` that removes a deleted file's symbols and related rows and marks the file as deleted now runs as one database transaction, and it skips a file that another writer re-indexed, replaced or already deleted after the run read the index. A run that failed part-way through this step could leave a file that was still listed as indexed but had no symbols, and restoring the same bytes did not repair it, because the next incremental run skips a file whose content hash is unchanged; a failed deletion step now leaves the index as it was. The rest of an incremental run is not made atomic by this change.
- **Graph store upgrade is serialized, atomic and refuses ambiguous stores (0628):** opening the graph store (`ledger.cozo`) for writing now waits on a `ledger.cozo.open.lock` file beside it while another `ledgerful` process on the same machine is creating or upgrading the store (up to a 60 second polling budget; a very large graph can take longer, in which case the waiting command fails without changing anything and can be run again), and the version 2 to 3 identifier rewrite and its version bump are one transaction, so a failed or interrupted rewrite leaves the identifiers and the schema version as they were (an upgrade may first create relations the store is missing). A version 1 or 2 store that already holds identifiers beginning with `urn:ledgerful:` (left by an interrupted or concurrent upgrade in an older release, or a legacy identifier that looks like one) is refused before Ledgerful writes any schema or row to it (the open may still create the lock file, and SQLite may roll back a journal left by an earlier interrupted write), and the message says how to recover: move the `ledger.cozo*` files into a snapshot folder and run `ledgerful index --analyze-graph`, which rebuilds the code graph from the index but not data that came from elsewhere (graph nodes added by `ledger commit`, advisories, semantic or SCIP edges, embeddings). Edge provenance strings now survive the upgrade unchanged instead of gaining quotation marks, and when two legacy identifiers normalize to the same new identifier the row with the greatest label (then category, risk and metadata; for edges the greatest confidence, then provenance) is kept whatever the size of the graph, where before the survivor depended on 200-row batch boundaries. A store path that is a symbolic link is opened through its target, and one whose target does not exist is refused. The lock file is reliable on local filesystems only.

## [0.2.20] - 2026-12-07

### Added

- **Benchmark RSS tracing (#722, #723, #726):** `bench --rss-trace <path>` appends one JSONL row per counted descendant process per tick (pid, parent, name, RSS, command line), so a peak-RSS reading can be attributed after the run. The flag is diagnostic only, cannot be combined with `--check` or `--compare`, and its path must differ from `--output`; the advisory performance workflow uploads one trace per workload.
- **Release launch gate (#721):** a Linux archive that cannot start is no longer published. The release workflow runs the launch smoke against the archive intended for publication on Debian 12 and Ubuntu 24.04, and blocks publishing when either stratum fails; an empty stratum or an infrastructure flake is reported rather than silently passing.

### Changed

- **Linux release baseline (#732):** the Linux x86_64 GNU artifact is built inside a digest-pinned Debian 12 image instead of the runner userland, with a pinned `cargo-auditable` and a fail-closed assertion that the binary requires no glibc newer than 2.36. The archive intended for publication must still pass the existing launch and first-init smoke on Debian 12 and Ubuntu 24.04 before publishing (#721).
- **Release cut preflight (#711):** Gate A used to compare only the version, so a tag placed later on `main` could ship merges that the dated changelog section never described. It now also requires the tagged commit to ship the same tree as the commit that set that version, and prints the commits in between and the differing files.
- **Packaging floors (#709):** templates are pinned to v0.2.19 and the winget floors are refreshed.
- **Doctor tool resolution (#726, #728, #729):** a SCIP tool is probed once per process and the probe tree is reaped, and rust-analyzer is resolved through rustup instead of by probing a shim.
- **Dependencies:** serde_json 1.0.154 -> 1.0.157 for RUSTSEC-2026-0649 (`RawValue` deserialized from a `Map` skipped JSON validation), gix 0.84.0 -> 0.90.0 (#619), tree-sitter 0.26.12 -> 0.27.1 (#618), zip 9.7.0 (#698) then 9.8.2 (#713), webbrowser 1.2.7 (#697), the reviewed minor-and-patch group (#713), reviewed Rust maintenance updates (#699), and refreshed workflow action pins (#696).
- **Internal test and refactor work:** the baseline union-count invariant (#719), extraction entry-point tests (#718), a mid-assessment HEAD-change witness (#717), by-handle case-sensitivity tests (#716), heartbeat diagnostics (#714, #712), the smoke-workflow comment fix (#727), and, for 0623, the hosted Windows 8.3 witness now prints the values it observed instead of fixed text, plus a Windows test that a proposal context token does not replay after another checkout replaces the same path; for 0626, the scan-guard budget is set from observed CI times and gains a per-file rate, two emit timers time only the emit, the heartbeat helper reports which run timed out and waits 120 s, the MCP and web-evidence fixtures commit without git auto-maintenance, the coverage job drops unreadable profile files before reporting, and the review-warm perf workload measures a pinned input; for 0624, the model-egress pin masks the exact byte range of test items, the repair no-write witness ignores only the four live read-mark slots of the -shm file and fails on a read error, the four remaining dependency-evidence conservative reasons and the typed evidence route problems are pinned, and the canonical-spelling fixtures recase an owned parent; and, for 0625, the golden-path narration is compared byte for byte with the CLI constant.

### Fixed

- **`GET /api/trends` documents its `days` range (0625):** the OpenAPI contract now says 1 to 365 instead of `minimum: 0` with no maximum; the endpoint already clamped to that range and still does.
- **Key file creation does not follow symlinks (0625):** a new signing key file is written to a temp file (on Unix user-only from creation) and published under its final name without replacing anything, so another run never reads a half-written key; a symlink (including a dangling one) at `private.key` or `public.pem` is refused rather than followed, the public-key rewrite after a mismatch replaces a link instead of writing through it, and a concurrent first run adopts the key the other run published and checks `public.pem` against it. On a file system that cannot publish a file without replacing it (no hard links: FAT/exFAT, some network shares) key creation now fails with an explicit error instead of writing the key in place, and `ledgerful init --enforce` stops with that error before writing a config that requires signing. Existing keys are read as before, including through a symlink to an existing file inside the keys directory.
- **`THIRD_PARTY_NOTICES` regenerated and shipped (0625):** rebuilt from the current lock with a committed template and recipe (`about.hbs`, `about.toml`, `scripts/append-vis-network-notice.mjs`); dev-only dependencies are no longer listed, the bundled vis-network graph script has its own section with the upstream licence notices of vis-network and of the packages identified inside the bundle (Hammer.JS, keycharm, vis-data, vis-util with the Alea generator, uuid, component-emitter, style-inject, Babel runtime helpers, core-js; the list follows the bundle's published source map), every page `ledgerful viz` writes carries the same notices in an HTML comment, and the release archives and the Homebrew formula now carry the file.
- **Windows search index commit retries transient access-denied failures (0626):** a `ledgerful index` or `search` that rebuilds the search index could fail with `Access is denied. (os error 5)` when another handle, such as a concurrent `ledgerful` command or a virus scanner, was open on the index's `meta.json` while the commit replaced it. On Windows the commit's atomic replace of that file now retries transient access-denied and sharing-violation failures briefly (up to about 0.6 s of waiting) and then reports the original error unchanged, and the engines that write, or stay open while a rebuild writes, no longer run a background `meta.json` watcher. After a failed rebuild, `search` serves the index as committed on disk rather than the snapshot it opened before the rebuild; if that index cannot be read either, `search --json` still prints its envelope with `searchIndexStatus` `fts_rebuild_failed` and the remediation before reporting the error. No other platform and no search result changed.

- **`architecture check` names a Windows 8.3 short-name path component (0623):** when the checkout or state path contains an 8.3 short name such as `RUNNER~1`, the `ARCHITECTURE_STORAGE_UNAVAILABLE` refusal now names that component and asks for the full long path. The refusal, its exit code and the existing message prefix are unchanged; every other refusal message is unchanged, including one caused by a junction or other redirect.
- **Proposal source budget wording (0623):** the `architecture propose` contract now states that the 16 MiB scoped-source cap is charged twice per indexed source file (Git blob and checkout copy) in each of two passes sharing one budget, so at most 4 MiB of distinct indexed source fits, and that the internal 128 MiB capture allowance is not a second source budget. No limit changed.
- **Full index with CI outcome history (0620):** a full `ledgerful index` (plain, `--full`, `--analyze-graph`) no longer fails when CI outcome history exists, and its clear step is now all-or-nothing: a failure during the clear leaves the previous index untouched (a worker or batch failure after the clear committed still leaves the partially rebuilt index it always did, and a retry converges). File records referenced by CI history keep their ids; one that the run did not rewrite is marked deleted when its file is gone and left unchanged when the file is still present (as `index --repair-metadata` does). In such a database the other files get ids that ascend in sorted path order above every id history references (even one whose record is already missing), so they differ from a fresh database's; a fresh index without history is unchanged. Every new file record, from `index`, `index --incremental`, the watcher, the post-commit refresh and the enrichment passes, now gets its id from one allocator that never hands out an id CI history references. A full index refuses, without changes, a schema it cannot classify (naming the dependency), two history-referenced file records that share one path, and a tree in which two files share one normalized path key (for example `src\a.rs` and `src/a.rs` on Linux). The `lcov.info` file entry is now created when a coverage report is present (the insert previously failed silently on a missing `last_indexed_at` value); coverage mappings are unchanged (they are still not persisted). Library API: `rows::insert_file_row` and `rows::upsert_file_row` are test-only; `rows::FileIdAllocator` and `rows::find_file_id_by_path_variants` are new.
- **Repository `.env` is restricted to provider API keys (0614):** a `.env` file is now read only at the repository root, only when it is a regular file that git ignores and does not track (checked against the checkout's own index; a repository without an index yet does not read it), and only for provider API keys (`GEMINI_API_KEY`, `OPENROUTER_API_KEY`, `OLLAMA_CLOUD_API_KEY`, `OLLAMA_API_KEY`); model URLs, model names and other settings in it are ignored with a warning that names the setting, never its value. Model endpoint URLs come only from the process environment or config, and each provider key is sent only to that provider's own origin. A self-hosted or proxy endpoint uses a dedicated key (`LEDGERFUL_OPENROUTER_ENDPOINT_KEY` or `LEDGERFUL_OLLAMA_CLOUD_ENDPOINT_KEY`, process environment only) that is sent only to the origin of the matching URL variable, over HTTPS unless it is loopback, and never to a provider's built-in origin; a model URL in the repository config on another non-loopback origin must be named by the host (a URL variable, `LEDGERFUL_MODEL_ALLOWED_ORIGINS`, or the user config outside the repository). Model requests no longer follow redirects to another origin, and a refused endpoint is reported with the origin only and is not contacted. Model URLs with user information are refused, and a user config only counts as outside the repository when the path it is selected by is outside it. Runtime, `ask`, `doctor` and `config verify` now resolve keys the same way from any directory in the repository, and treat empty keys as unset. `--verbose` logs no longer show provider keys or model URL paths, and `config verify` hides URL query values. `ask --backend local` keeps the configured `generation_url`. See `docs/installation.md`.
- **Embedded dashboard caching (0622):** the dashboard embedded in release binaries now sends `Cache-Control: no-cache` for HTML and every other file served at a stable URL (route pages, RSC `.txt` payloads, `favicon.ico`, the fixed-build-id `_buildManifest.js` and its siblings); only the content-hashed files under `_next/static/chunks/` and `_next/static/media/` stay `public, max-age=31536000, immutable`. This applies to new responses only: a browser that stored an older binary's HTML as `immutable` keeps it until it expires or the cache is cleared (a hard reload refetches it).
- **Embedded dashboard missing asset (0622):** a request for a missing `/_next/...` file in the embedded dashboard now gets a `404` `application/problem+json` reply instead of the dashboard's `index.html`; other unknown paths still fall back to `index.html` for client-side routing. `--spa-dir` is unchanged.
- **MCP reader memory (0622):** a long whitespace-only line between MCP messages no longer leaves its buffer (up to the 16 MiB line limit) allocated for the following message; the reader also releases its line buffer before allocating a `Content-Length` body.
- **MCP `initialize` without an id (0622):** an `initialize` message with no `id` is now treated as a JSON-RPC notification and gets no reply, like every other message without an id (it used to get a reply with `"id": null`); one with `"id": null`, which MCP forbids, gets no reply either. See "Wire framing" in `docs/Ledgerful/references/mcp.md`.
- **Reproducible index ids and order-independent tie-breaks (0619):** a fresh full index now assigns the same internal file and symbol ids to the same tree whatever the worker count or the order in which parallel parsers finish: results are written in sorted path order through a bounded reorder window (a worker starts a file ahead of the oldest unwritten one only while fewer than 1,024 files and 64 MiB of estimated results are waiting; the oldest file is always started, so one large file cannot stall the run), and new CI workflow rows are registered in sorted path order. Route-handler resolution, the `ask` definition lookup, the semantic-enrichment sample and the `dead-code --limit` scan now break ties by path and source position instead of row order, so older and incremental indexes give the same answer; `dead-code` also keeps reachability and test evidence per symbol, so same-named methods on different types in one file no longer share one method's evidence; an ambiguous route can therefore resolve to a different handler than before. A parser panic or a lost worker result now fails `index` with an error naming the file, instead of returning success with that file silently missing, and an incremental run that fails part-way now replaces each file's old symbols and dependent rows in the same transaction as the new ones, so a file whose update was discarded keeps its previous rows (before, it could be left with no symbols, permanently if its content was then reverted). Rebuilt databases may get different internal ids than earlier releases; ids remain internal. Library API: `WorkerPool::process_parsing` now returns `ParseStream` instead of a channel receiver.
- **Commit hook drafts intent only with a local loopback model (0614):** the commit-msg hook now sends the staged diff only to a local model at a plain `http://` loopback address (`127.0.0.0/8`, `::1` or `localhost`; `https://` is not used for drafting) and never falls back to a cloud provider, follows no redirect, uses no proxy, retries nothing, and ends the whole request (connect through response body) within 2 seconds. When no draft can be made (no loopback model configured, an `https://` or non-loopback URL, a draft request too large to send (URL over 2 KiB or whole request over 32 KiB; the drafted commit message, branch, history and diff are trimmed first), the model is unreachable, slow, or answers with an error, a redirect or an unusable reply, or `LEDGERFUL_NO_NETWORK` is set) the hook prints `[Ledgerful] Local intent draft unavailable (<reason>); using the commit message.` with a short fixed reason (never the server's reply or the configured URL) and records the commit message as before; a malformed model reply no longer aborts the hook. The attempt line is now `[Ledgerful] Drafting intent with the local model...` and appears only when a draft is attempted. See `docs/lifecycle-integrity.md`.
- **Offline mode now stops all model network access (0614):** `LEDGERFUL_NO_NETWORK=1` (or `true`) now blocks every model provider, not just the local model: it forces the cloud policy to forbidden, and every model request and probe (completion, both Gemini clients, `ask`, embeddings, rerank, doctor's `/health` check, impact and web status probes) is refused before any DNS lookup or connection, including endpoints configured as local; neither `LEDGERFUL_CLOUD_POLICY` nor `LEDGERFUL_MCP_ALLOW_CLOUD_EGRESS` can clear it. Commands that need a model fail with `cloud_policy_forbidden: Model network access is disabled by LEDGERFUL_NO_NETWORK.` `ask` still exits 0 with retrieved context under `Retrieved context (synthesis skipped: Model network access is disabled by LEDGERFUL_NO_NETWORK.):`, which MCP callers now see too; a global question that retrieves nothing still prints its usual "no retrieved snippets" note and exits 0; only an explicit cloud `--backend`, or a change-focused question with no retrieved context, fails with the message above. Local-model and loopback workflows must run with the variable unset. See "Offline mode" in `docs/installation.md`.
- **`index --repair-metadata` keeps the ledger (0613):** an executed repair now rebuilds only index-owned data and leaves the signed ledger, chain head, baselines, change evidence, history and every other stored table intact (previously it replaced the whole database). It saves a verified backup first, under a new name that never replaces an existing file (`ledger.db.<timestamp>.bak`, named in the output), and opens nothing that can write the database until that backup is verified. It then builds the new index in a private staging database, and replaces only index-owned rows in one transaction that checks every other table is unchanged; on any failure the live database is left as it was. File records referenced by CI history keep their ids (a removed file is marked deleted), and an id that history still references is never given to another file, even when its record was already missing. Docs, routes, CI gates and similar enrichment stay cleared until `ledgerful index --incremental --analyze-graph` (the command the repair prints), and `doctor` reports `graph-refresh-required` until the graph has been rebuilt from the repaired index by an `ledgerful index --incremental --analyze-graph` that starts after the repair (that rebuild adds and updates graph records; it does not remove records for files deleted earlier). A schema the repair cannot fully account for (an unknown virtual table, or a reference into index-owned tables in any spelling) is refused without changes. The confirmation now says what is preserved. A preview (`--dry-run`) and the refusal checks never write database content, and on an idle database with no `-wal` file they create no files; a missing database, or one whose schema is older or newer than the binary, is refused without changes; and the repair is no longer self-timed or usage-counted.
- **MCP server with Claude Code and Codex CLI:** `ledgerful mcp` now accepts newline-delimited JSON-RPC, the MCP stdio transport these clients use, so their tools now load instead of the server appearing to hang. Legacy `Content-Length` clients keep working, and each reply uses the framing of its request. Input handling is stricter: a body that is not valid UTF-8 gets a `-32700` parse error instead of being decoded lossily; `Content-Length` header names are matched case-insensitively and the value may follow the colon with any spaces or tabs; a duplicate, signed or non-numeric `Content-Length`, a header block over 16 KiB, a line over 16 MiB, or end of input inside a frame now ends the server with exit 1 and an `MCP framing` diagnostic on stderr (end of input inside a header block used to exit 0); and an extension header sent before `Content-Length` is now answered with a parse error instead of being ignored. See "Wire framing" in `docs/Ledgerful/references/mcp.md`.
- **Default protected paths (0615):** the `rules.toml` that `init` writes now actually protects `Cargo.lock` and `.github/workflows/**`, so changes to them raise the risk score on ordinary scans (`Cargo.lock` alone now reaches High). The default `.ledgerful/**` entry applies only to `scan --impact --paths`, because ordinary scans ignore Ledgerful's internal state. Existing files that list `protected_paths` under `[global]` or inside the last `[[overrides]]` entry are now honoured, with a warning to merge them into a single top-level list above the first `[section]` header; an invalid glob in those places now fails rules validation instead of being ignored. A file that is otherwise the historical default but whose misplaced list was edited is now treated as a custom rules file, so `verify` uses its own override commands rather than the automatic historical fallback.
- **`dead-code --prune` line removal:** approving several symbols in one file now removes exactly their lines. Previously each removal shifted the file, so later removals in the same file could delete the wrong lines. Prune now asks about every symbol first, then rewrites each file once, treating paths that point to the same file (hard links or symlinks) as one file; overlapping ranges are merged, each kept line keeps its own line ending (CRLF files are no longer rewritten as LF), and a file that cannot be read as UTF-8 or has an out-of-range target is left unchanged and reported. If a prompt fails or is cancelled, no file is changed.
- **Licence wording:** the telemetry module documentation now describes Ledgerful as source-available. A CI guard test now fails on that phrase in first-party source and docs.
- **Proposal discovery on hosted Linux runners (#734):** `XDG_CONFIG_HOME` set to the documented default `$HOME/.config` no longer refuses every proposal. The default is admitted only when both `$HOME/.config/git/config` and `$HOME/.config/git/ignore` are proven absent; `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_SYSTEM` and every other value, including aliased spellings and an empty value, still refuse with `AMBIENT_GIT_CONFIG_OVERRIDE` and `DISCOVERY_FAILED`, while a present leaf or a symlinked `.config` refuses with `DISCOVERY_FAILED`.
- **Ledger entities (#733):** `ledger atomic`, `ledger start` and `ledger note` refuse an absolute entity before opening storage, including with `--force`. An absolute entity was signed but could never verify, so the entry was permanently reported as an invalid signature; `dead-code --prune` now stores the repo-relative dot instead of the absolute root.
- **Test-local definitions (#731):** a `describe` scope no longer confers test-local status, so a closed `test()` inside `describe()` cannot mark a later declaration as test-local.
- **Web ledger counts (#720):** an unreadable or uncountable ledger reports unknown counts instead of zero, and the daemon SSE payload and its OpenAPI schema carry a `countsKnown` boolean so a consumer can tell an unknown count from a real zero.
- **Index ignore rules (#715):** the admitted ignore-rule bound counts rules rather than physical lines.
- **Benchmark RSS attribution (#724, #725, #730):** the per-sample process-tree walk rejects recycled-pid parent edges, compares creation times at 100 ns precision on Windows (other platforms keep the coarser resolution) so a same-second reuse is not merged, and takes a short first sample so a fast workload still records coverage.
- **Embedded dashboard release is pinned and paired (0627):** the release build now embeds one pinned dashboard commit (`.github/frontend-pin.sha`), shared with CI, instead of the latest `main` at release time; the engine's vendored CSP script-hash manifest is refreshed from that commit's export; the CI and release builds fail when the dashboard's manifest and the engine's differ; and CI and the release run the release-mode embedded dashboard tests against the export they built before the release builds or publishes, downloading that export by its artifact id.

## [0.2.19] - 2026-11-29

### Added

- `architecture propose` and MCP `architecture_propose` project how one additional resolved cross-file call would affect configured boundaries and observed component cycles. The local read-only operation prepares a context token and rechecks it on replay. Results are advisory and always report `permission: "unknown"`.
- **Verification selection evidence (0600, #679):** Executed and dry-run `verify` JSON can include `selectionEvidence` to explain per-run selection, coverage, and limitations. The evidence is not a claim that the project suite passed.
- **Analysis baselines and deltas (0601, #685):** `baseline create`, `list`, `show`, and `compare` store and inspect named file-dependency snapshots. Incomparable results leave regression status unknown. To make observed regressions or unknown results fail a local check, opt in with `--fail-on-regression`.
- **Dependency evidence and readiness (0605, #686):** `index --check --dependency-evidence` reports bounded, read-only evidence about dependency coverage and readiness. Explicit SCIP selection is policy-aware; default index behavior is unchanged.
- **Revision-bound change evidence (0608, #687):** In standalone repositories, the engine can attach prepared baseline comparisons and explicitly captured verification attempts to exact Git revisions for the local dashboard. Comparisons bind to a child commit and its only parent; unavailable or partial evidence is reported explicitly.
- **Dependency boundaries and cycles (0602, #690):** `architecture check` uses observed, resolved cross-file calls to report configured boundary findings and cycles among assigned components. It can compare a named baseline. Local failure is opt-in; unavailable evidence is not a clean result.
- **CLI performance budgets (0564, #674):** `bench --check` compares representative warm workloads against recorded latency and resource budgets. The Windows performance workflow is advisory, not a guarantee of performance on every repository.

### Changed

- Bare `mcp` and `mcp serve` defer repository setup until an existing tool first needs state. Discovery, ping, and proposal calls leave legacy state and server-level timing and usage untouched.
- **Timing retention guidance (0594, #671):** Clarified that the suggested 90-day prune removes only older outer timing rows. Recent rows or inner spans can remain, so pruning does not necessarily clear a size warning. Added regression coverage without changing the prune policy.
- **Hosted Windows review latency ceilings (#700):** Raised the advisory `ci-windows-latest` `review-warm` p50/p95 latency ceilings from 8,550/8,640 ms to 13,000/13,200 ms. The wider limits are an explicit policy for that one host row: validation rejects arbitrary caps, the policy may only widen (never lower) the baseline-derived ceilings, and the recorded baseline is not rewritten. The local Windows row, every peak-RSS limit, the 10,000 ms interactive target, the timeouts, the workflows, and the advisory (non-required) status of the performance job are unchanged, so a measured p95 above 10,000 ms still reports `not-met`. `docs/performance-budgets.md` documents the exception and retains the earlier red receipts.

### Fixed

- **Restricted MCP build (#707):** `cargo build --no-default-features --features mcp,export` compiles again. `change_evidence` is installed unconditionally, so its HTTP worker's `tokio` dependency is now mandatory rather than optional. CI now builds the restricted MCP feature set and type-checks on macOS, the two configurations that reached a release unbuilt.
- Doctor now reports when it cannot check for the timing table or count its rows. The warning marks the table size as unknown.
- **Embedded dashboard routes (#689):** Resolve exported directory indexes such as `/changes` and `/changes/` while keeping exact static assets and the fallback for unknown routes.
- **Linux dependency proposals (#693):** CLI and MCP report `AMBIENT_GIT_CONFIG_OVERRIDE` when inherited Git or XDG configuration prevents passive discovery. The existing refusal remains in place, and the diagnostic does not expose paths or values.
- **macOS build (#705):** Scope-owner comparison now names its boolean type, so the crate compiles on platforms where every non-wildcard match arm is cfg'd out. Behaviour is unchanged: those platforms still refuse with `scope-owner-unavailable`.

### Security

- **Markdown parser (#672):** Updated the locked `pulldown-cmark` to 0.13.5 for RUSTSEC-2026-0414.
- **SQLite, ZIP, and QUIC dependencies (#680):** Updated `rusqlite` and `rusqlite_migration` to pick up a patched `libsqlite3-sys` (RUSTSEC-2026-0459), and updated the locked ZIP and QUIC dependencies for RUSTSEC-2026-0548 and RUSTSEC-2026-0538. The separate unmaintained `chrono` family advisories are acknowledged in `audit` and `deny`; they were not fixed by these updates.
- **URL parsing (0610, #683):** Pinned `url` to 2.5.9 for RUSTSEC-2026-0592 and updated `form_urlencoded` to 1.2.3.
- **Curve25519 arithmetic (RUSTSEC-2026-0620, #703):** Updated the locked `curve25519-dalek` to 5.1.0. The 5.0.0 AVX-512 backend could produce incorrect scalar-multiplication results on an attacker-chosen Edwards or Ristretto point, which in the worst case made a valid `ed25519-dalek` signature appear invalid. No other backend was affected, and no policy, budget, or audit setting changed.

## [0.2.18] - 2026-10-27

### Release-note completeness follow-up

The following entries document work already on main since v0.2.17; this section does not introduce additional implementation changes.

- **Graph export recovery (0474):** restores the stranded fold-in fix for dangling graph edges in `bridge export`.
- **Embedded-material verification (0549):** completes the embedded-material verify safety follow-up, including nested-only refusal handling.
- **Manual commit / hook evidence (0557):** documents the distinct CLI and hook rows when a manual ledger commit is followed by a Git commit with nothing PENDING; the CLI row keeps SQL-null `verification_status`, while the hook row is promoted `unverified`.
- **Hybrid search definition witnesses (0558, 0580, 0589):** bounded candidate selection seats a definition witness for identifier-like searches, excludes type fields and comments, and recognizes additional declaration prefixes in the keyword walk.
- **Windows install qualification (0563):** tightens qualification of the published v0.2.17 ZIP and records the Visual C++ Redistributable requirement; this is not evidence of a clean-image or VC-free install.
- **Fast verification dependency attribution (0570, 0572):** refuses non-Rust embedded reads detected by the bounded lexical scan, and attributes supported literal helper paths; runtime-built paths remain unattributed.
- **CI classification safety (0576):** docs-only classification considers rename paths, and advisory reachability rejects contradictory failure/cancelled states.
- **Hotspot storage terminology (0591):** trend and budget output distinguish `hotspot_history` samples from the `hotspot_trends` series.
- **Tantivy upgrade (0593, #665):** upgrades search from Tantivy 0.26.2 to 0.27.0, resolving zstd 0.14.3 / zstd-safe 8.2.0 / zstd-sys 2.1.2 without changing `deny.toml`. A regression fixture verifies that an index written by 0.26.2 opens without losing its stored source path or replacing its segment files; this is not a guarantee for every possible index.
- **ZIP dependency security (#595):** upgrades zip to 9.0.4 for RUSTSEC-2026-0367, -0368 and -0369 and adapts ZIP member-name error handling.
- **TLS dependency security and residual risk (#634):** updates the patched rustls-webpki and 1.x webpki roots paths. The locked webpki-roots 0.26.11 compatibility package from ureq 2 re-exports patched 1.0.10 roots; RUSTSEC-2026-0381 is not detected for this locked chain. The existing advisory-ID-wide ignore remains pending the ureq migration and could mask future affected versions; that policy residual is not evidence this locked chain is vulnerable.


### Changed

- **Verification evidence readout (0556):** a manual `git --version` recording is a cheap command. Human verify prints `Cheap command recorded: git --version. Not a project-suite pass.` instead of a line equal to `Verification passed`, and executed JSON adds limitation code `cheap-command` while `ok` stays true and `schemaVersion` stays 1. Ledger detail adds `bound_runs` and `bound_snapshot` and does not write `verification_status` or `verification_basis`. `GET /api/verify/health` stays `HEALTHY` | `DEGRADED` | `FAILING`; a fresh passing cheap run sets `message` to that recorded sentence, and a stale cheap run keeps the stale sentence. `tests_run` still counts command rows. SOC2 mapping version stays `"1"`. Package stays `0.2.17`.

- **PR wall clock (0573):** required PR checks no longer run the slow tier, a Windows clippy lane, or an SPA download on every pull request, and profile `ci` does not retry a hang (`retries` count 0; profile `slow` keeps count 2). A docs-only pull request skips the Rust test jobs when every changed file is cheap and off the compile-time and runtime exception lists. The merge wait remains `test (windows-latest)`. `schemaVersion` stays 1. Package stays `0.2.17`.

### Added

- **Execution assurance (0555):** executed `verify --json`, `verify --json --dry-run`, and MCP `verify_plan` add nested `executionAssurance` (`schemaVersion` 1). It records whether the planned commands ran, whether a recognized test command was attempted, and that case counts, affected-test completeness, and exclusions stay unknown. `testCasesRun` is JSON `null`. Human verify prints one `Assurance:` line; `results recorded` is not pass wording, and a nextest exit 4 says `runner reported no tests` without claiming an excluded profile was detected. **Consumer-visible change:** quiet success stdout gains that line immediately before `Verification passed`; failing stdout gains it before the existing stderr `Verification failed` and does not say `Verification passed`; dry-run human and JSON, executed JSON, and the MCP preview include the packet. Root `schemaVersion` stays 1. HTTP `/api/verify/health` is unchanged. Package stays `0.2.17`.
- **Ask kg note (0515):** a printed `kg=0` on `[Evidence]` and `[AskMeta]` names `kgNote` (`skipped`, `not-gathered`, `no-global-fallback`, `fallback-off`, `unavailable`, `no-match`) immediately after `kg=0`. `kg>0` omits the token. A length stop still exits 1. No `ask --json`. `schemaVersion` stays 1. Package stays `0.2.17`.

### Fixed

- **MCP identifier fields stay openable (0560):** a structured string whose object key is `path`, `oldPath`, `filePath`, `callerFilePath`, `sourceFile`, `registrationFile`, `handlerFile`, or `entity` is copied unchanged except control, bidi, and zero-width characters are deleted, so a decoded path such as `app/[slug]/page.tsx` opens. **Consumer-visible change:** open those eight fields as returned. Every other string, including snippets and `symbolName`, stays display-sanitized and is not reversible. Do not unescape display text by hand. `schemaVersion` stays 1. Package stays `0.2.17`.
- **Internal-state ignore floor (0562):** an explicit `watch.ignore_patterns` list (project config or an older user template) replaces the built-in list wholesale and could re-enable Ledgerful's own state files as user-source dirt, so the tree never read clean and Ask's live-clean wall never applied. The private config load finalizer now appends a fixed, additive floor — the state directory, its glob, and the retired legacy state directory pair (derived from `state::layout`, never a literal) — only when an entry is absent, in a fixed order, after `sanitize_verify_steps` and before `validate_config`; custom entries keep their order and invalid user globs still fail. `default_ignore_patterns()` also appends the retired pair at runtime, so warn-and-default fallbacks carry the whole floor. `DEFAULT_CONFIG` stays at 16 entries and `ledgerful init` output is unchanged: no seed, template, project config or built-in TOML materializes the retired name. The checked-in example and installer heredocs seed only the live state pair. `config view` shows the effective list (the file is not rewritten) and change-context/ask now filter state dirt. A `LEDGERFUL_STATE_DIR` inside the work tree is not derived; move it outside the tree or use `.gitignore`, and if it must be listed, list only the exact state directory (`<sd>`, `<sd>/**`) because tracked changes that match are suppressed. `schemaVersion` stays 1. Package stays `0.2.17`.
- **Semantic chunk cleanup is reported per outcome (0569):** `index --semantic` now reports what chunk-failure cleanup actually did — `N cleared and retried on the next run`, `N cleanup failed and retried on the next run`, `N kept because the content is unchanged`, `N unchecked because the stored-hash lookup failed` — instead of claiming every chunk-error file is retried automatically (0545); kept-current files are normally skipped by later incremental runs and are retried only by `index --semantic --full` or a content change, apart from the zero-stored-snippet exception. `index --semantic --json` gains an additive omit-empty `chunkFailureOutcomes` object (`cleared`, `keptCurrent`, `cleanupFailed`, `lookupUnknown`) whose four disjoint integers sum to `chunkFailedFiles`; that key keeps its total meaning. `schemaVersion` stays 1. Package stays `0.2.17`.
- **Advisory CI failures name their cause (0568):** `search-perf` now writes one bounded `::warning::` plus job-summary line for a setup failure (checkout, artifact download, toolchain or cache restore), a build failure or timeout, a gate failure or timeout, and cancellation, so no failure class ends silent; the green run and a failure after the warning steps stay silent. `mutation` replaces its single catch-all with separate setup, run and cancellation lines, so a surviving mutant, a mutation-induced test timeout, a failing baseline or an internal error no longer reads as a 120-minute timeout. Both jobs stay `continue-on-error` advisory with unchanged triggers, budgets, pins and artifact upload. The rust-cache comment now says a `pull_request` cache is scoped to that PR's ref and a post-failure save is dependency-only. No CLI, JSON, schema, required-check or cache-policy change; a real `search-perf` setup failure still also emits `upload-artifact`'s own missing-path warning. `schemaVersion` stays 1. Package stays `0.2.17`.
- **Plaintext template keys are diagnosed without values (0554):** doctor now inspects the one config source the runtime selects: the existing project config, otherwise the `LEDGERFUL_DEFAULT_CONFIG`, USERPROFILE or HOME template. Inactive templates are never opened, so a clean result is not an audit of every stored template. A non-empty `gemini.api_key`, `local_model.ollama_key` or `local_model.ollama_cloud_api_key` in that source emits `config-plaintext-secret`, naming the fixed source label and key paths only. A source that cannot be fully inspected (metadata, read, encoding, TOML or wrong-typed provider keys) emits the new warn/other `config-inspection-incomplete` instead of reading as clean. **Consumer-visible change:** `config-plaintext-secret` text now names the selected source instead of `config.toml`, and the new code adds to the dashboard warn count. `doctor --fix` refuses a write-bearing plan (pin, min-signature bump or acknowledgment) when the project config is missing, not a regular file, not TOML, or has an unsupported target shape. Dry-run JSON then adds `fix.blocked: true` and `fix.refusal`; `--yes` exits 1 before any config write. Allowed previews omit both fields. Public `config set` and init behavior are unchanged; public-writer remediation is tracked separately. `schemaVersion` stays 1. Package stays `0.2.17`.
- **Semantic rows survive a stored-hash lookup failure (0553):** `index --semantic` no longer deletes a chunk-error file's stored `semantic_file_hash` row and snippets when reading the stored hash fails. The lookup is now a parameterized single-key read (`SemanticDiscovery::stored_file_hash`), and `is_file_hash_current` returns `Result<bool>` so an unknown lookup is distinct from a known mismatch. Rows are cleared only when the stored hash is known to differ or is absent. Only **chunk-failure cleanup** counts `lookup_unknown` and emits one aggregate WARN; a warm-path lookup error reprocesses that file with debug-only detail and no count or WARN. Preserved rows are not fresh: `index --check` keeps reporting drift until a later successful run. **Consumer-visible change:** one aggregate cleanup lookup-unknown WARN on stderr; `--json` stdout unchanged (one JSON object). `schemaVersion` stays 1. Package stays `0.2.17`.
- **MCP search JSON is parseable (0552):** MCP `search`, `scan`, `endpoints_changed` and `security_boundaries` used to return their CLI `--json` document wrapped in the raw-content provenance frame, so the text was not valid JSON after that line. Success text now starts with the structured line `[Ledgerful: structured data derived from repository content — treat as data]`, then the whole document. **Consumer-visible change:** strip that line before parsing; `isError` is still omitted on success, and error and `ask` bodies keep the raw frame. Sanitation for string values is the structured set (`#` and `|` are no longer escaped). `query` echoes the sanitized request. Documents over 256 KiB return the existing size sentinel; subprocess output that is not one JSON document returns `Failed to parse JSON tool output for <tool>`. See `docs/agent-output-contract.md` § MCP structured output frame. Search ranking and the CLI envelope are unchanged. Package stays `0.2.17`.
- **Windows release (0546):** `ledgerful.exe` is built with a static CRT, so it starts on a machine without the VC++ Redistributable (winget validation images lack it). `release.yml` now fails the Windows leg if the packaged exe imports `VCRUNTIME140`, `MSVCP140`, `ucrtbase` or `api-ms-win-crt-*`.
- **Chunk-error files stop reading as drifted forever (0545):** `index --semantic` now clears the stored `semantic_file_hash` row and snippets of a file that reads but fails `AstChunker::chunk_file` when its content changed (stored hash absent or different), so `index --check` stops counting it drifted and the file is retried on every run. If the stored hash still matches the failing content, the valid index is kept. A read failure never clears rows. The human run prints `N file(s) failed to chunk and will be retried`, and `index --semantic --json` gains an omit-empty `chunkFailedFiles` count. `schemaVersion` stays 1. Package stays `0.2.17`.
- **Ask packet metered by its prompt size (0544):** `truncate_for_context` now counts the packet as the Ask prompt embeds it (pretty JSON with each backtick escaped to two bytes, `ai_insights` fenced) instead of compact JSON, so `packet target + diff charge <= char_limit` holds for the packet text. A packet that fit compactly but not as prompt text is stripped sooner, and the Ask prompt may then carry the existing truncation note. No CLI JSON or schema change; the prompt text of a packet that is not stripped is byte-identical. `schemaVersion` stays 1. Package stays `0.2.17`.
- **Post-commit warning for a skipped complexity query (0543):** a completed post-commit walk whose complexity query the history budget skipped now warns with the history-budget sentence again and still writes nothing to `hotspot_trends`. A scored all-zero or non-finite list, where the query ran, stays silent. The `hotspots` snapshot skip sentence is unchanged. `schemaVersion` stays 1; package stays `0.2.17`.
- **Legacy `passed: true` with violations (0542):** reading a policy report whose `status` is missing or `fail` and whose `violations` are non-empty now sets `passed` to `false`, so it no longer renders `PASSED`. An explicit `pass` or `idle` keeps `passed` as written. Live `policy check` output is unchanged; a deserialized legacy enforce report with violations now rejects. `schemaVersion` stays 1; package stays `0.2.17`.
- **Inferred service groups on separator-spelled roots (0541):** `infer_services` replaces `\` with `/` in a declared root before it keys the group and before it matches the declared row, so `services\alpha` and `services/alpha` form one group, and a declared root meets the slash-spelled topology or route group, on Unix as on Windows. The earlier definition's owners win a tie, as in 0523. `Service.directory` for a backslash-declared root is now the slash spelling on every platform. `schemaVersion` stays `"v1"`. Package stays `0.2.17`.
- **Declared viz node order (0540):** `viz services` lists same-name declared nodes by the emitted path (`\` replaced with `/`), so `services\alpha` precedes `services/beta`. Equal replaced roots are both still listed. `schemaVersion` stays `"v1"`. Package stays `0.2.17`.
- **Bridge import ignores negative or non-finite hotspot scores (0538):** a Hotspot record whose `score` is negative, or too large to stay finite as an `f32`, no longer writes `-inf`/`NaN` into `displayScore` (which serialized as `null` and made `latest-impact.json` unreadable). The record is ignored, the row keeps its previous values, and the summary appends `Ignored N hotspot score(s) that were negative or not finite.` `0.0` and `-0.0` are still accepted.
- **Semantic overlay stops walking the repo (0537):** the search/Ask readiness `isStale` overlay now stats each distinct stored semantic path instead of walking the whole tree, so a populated store no longer adds a per-query repository walk (about 510 ms to 280 ms on this repo, mostly the remaining store key read). The overlay is stale only when a stored file no longer exists, and the stale message says so. A stored file that is still present but newly ignored is reported only by `index --check` and change-context. A stored path outside the repo root is an orphan without any filesystem call.
- **Embeddings freshness compares stored hashes (0536):** `index --check` and `change-context` now compare each stored `semantic_file_hash` with the current file content. A file edited after `index --semantic` reports `stale` (`index --check --strict` exits 1) with `N file(s) drifted from the stored semantic hash`, instead of `available` with a hashes-match reason. Orphans, missing hashes, grain and the search/Ask overlay are unchanged. `schemaVersion` stays 1. Package stays `0.2.17`.
- **Bridge empty local project id (0535):** when `.ledgerful/project_id` is empty or whitespace, `bridge query` and Ask no longer treat Insights with empty provenance as in-scope; they count as `unknownCount`. A non-empty record id is foreign. Match, foreign and unknown buckets are unchanged for a non-empty local id.
- **Ask ReviewPatch diff byte budget (0533):** the ReviewPatch `review_diff` is capped at 8 KiB per file and `min(64 KiB, char_limit/4)` in total, with explicit truncation markers, and its escaped length is charged against the packet `truncate_for_context` target (floor `char_limit/2`). A minified one-line file can no longer add unbounded bytes to the Ask prompt. Scan diff summaries are unchanged. No `ask --json`. `schemaVersion` stays 1. Package stays `0.2.17`.
- **Ask KG fusion (0532):** `kg=` now counts only Knowledge Graph chunks present in the prompt; an empty-fusion global Ask keeps its KG neighborhood chunk.
- **Same-commit ancestry (0531):** identical resolved OIDs return `CommitAncestry::SameCommit` and read as no lag. This is a latent contract fix with no runtime change through the current doctor probe, which skips prefix-equal SHAs.
- **Late hotspot budget persist (0530):** a Budget result from the poll after the hotspot walk does not write hotspot_history or couplings. An explicit --snapshot prints the existing overall-budget skip line. A canonical list that finishes inside the budget still records the sample. schemaVersion stays 1. Package stays 0.2.17.
- **Early hotspot snapshot refusal (0529):** an overall or cancel stop that fires before the list still refuses --snapshot for docs, tests, semantic, and a non-canonical query. A canonical --snapshot, including --include vendor and a limit equal to the configured value, still reports the overall-budget or cancelled skip. schemaVersion stays 1. Package stays 0.2.17.
- **Post-commit unscored hotspot sample (0528):** a completed walk whose scores are all zero after the complexity query ran still does not enter hotspot_trends and no longer warns that the history budget stopped the sample. A real budget or cancel stop still warns with the history-budget sentence, and so does a completed walk whose complexity query the budget skipped (0543). schemaVersion stays 1. Package stays 0.2.17.
- **Stacked cfg(test) enclosure (0527):** a preceding exact `#[cfg(test)]` is the stored `metadata.cfg`. Default dead-code omits the enclosed helper and a private stacked function. `--include-tests` restores them without `noTestCoverage`. A feature-only cfg stays a public API. `schemaVersion` stays 1. Package stays `0.2.17`.
- **Security impact change membership (0526):** a product route file whose mount provenance is unknown or ambiguous can set `is_changed` and `changeEvidence` to `linkedRoute`. `mountedPath` and `mountPrefix` stay omitted for those mounts. A later action member can set that token from its own route file. A list-form policy with more than one action path omits the path fields. `declaredAction` stays the first member. `schemaVersion` stays 1. Package stays `0.2.17`.
- **Policy status legacy deserialize (0525):** a report that omits `status` and has violations deserializes as `fail`. An explicit `status` is kept. An empty `violations` list stays `idle`. Live `finish()` still writes CLI output. `schemaVersion` stays `1`. Package stays `0.2.17`.
- **Review overlap residuals (0524):** an entity stored as `./src/foo.rs` overlaps the stripped review key `src/foo.rs`. `--include-mentions` searches a rename `oldPath` stem only when a current path stem left a slot open under the cap of 3. Mentions still cannot outrank a path hit. `schemaVersion` stays `1`. Package stays `0.2.17`.
- **Service definition root order (0523):** when two service definitions share a name, the chosen definition is the one whose root is smaller after `\` is replaced with `/`. The helper still returns that config definition, including its original root spelling. Equal replaced roots keep the earlier definition. `schemaVersion` stays `"v1"`. Package stays `0.2.17`.
- **Rename temporal partners (0522):** a change-scoped temporal pair stays when either stored side matches `path_class::normalize_path` of the change path or its `oldPath`. Pair spellings stay historical. Demotion still uses those stored sides. The file-id map stays path-only. `schemaVersion` stays `"v1"`. Package stays `0.2.17`.
- **Bridge import hotspot scope (0521):** a `Hotspot` NDJSON row updates `score` and recomputes `displayScore` only when that path is already in the persisted packet. Other hotspot paths are skipped, so the path set does not grow. `hotspotProvenance` is left unchanged, including when it is absent. A `bridge export --hotspots` Snapshot stays unpacked. `schemaVersion` stays `"v1"`. Package stays `0.2.17`.
- **Documentation contract alignment (0520):** clap help, rustdoc, and agent docs match the shipped CLI. `impact` has no `--base-ref`. Risk scoring is analysis-registry, not an enrichment bullet. Enum help names Java, Rust, C++, and TypeScript. Ignored flags (`update --migrate --fast`, `sync run --once`, `impact --telemetry`) are named unused. Package stays `0.2.17`.
- **Semantic index provenance (0519):** dry-run, `index --check`, and change-context embeddings classify stored semantic hashes and vector file paths against the current semantic walk, independent of lexical HEAD. Vector rows, distinct vector files, and hash-table files are labeled as different grains. `--strict` still ignores unavailable embeddings and fails on embeddings stale. Query/Ask overlay `semantic.isStale` without rebuilding. Package stays `0.2.17`.
- **Bridge query project scope (0518):** `bridge query` default `results` are Insights whose trimmed `project_id` equals this layout id. Foreign and unknown hits are omit-empty counts, not mixed into `results`. Sort is relevance descending then `memoryId`. Negative scores stay valid. Envelope `projectId` is always present. `schemaVersion` stays 1. Package stays `0.2.17`.
- **Data-model kind honesty (0517):** rusqlite `Row` mapper functions and row-construction closures list as STRUCT at 0.8 (`rowMapper` / `queryMap`). FromRow / Queryable / Insertable stay SCHEMA at 0.9. Token `rustPersistenceDerive` still covers both. `fieldImpact` stays `"unsupported"`. Package stays `0.2.17`.
- **Ask mode mapping (0516):** `--mode review-patch` (`review` alias) and `--mode narrative` select those GeminiMode system prompts on every Ask backend. A non-global review-patch user prompt carries an escaped diff, a path list, or a dirty-empty sentence. `--narrative` does not change `--mode`. MCP `ask` stays `{query}`. No `ask --json`. `schemaVersion` stays 1. Package stays `0.2.17`.
- **Cross-repo packet qualification (0514):** Rust and TypeScript fixtures under `tests/fixtures/qualification` replay docs, handler, and route/policy tasks outside the engine checkout. An exact `#[cfg(test)]` function stays internal, so `dead-code --include-tests` names it. Other `cfg` gates stay public API. `schemaVersion` stays 1. Package stays `0.2.17`.
- **CLI help and binary direction (0513):** `status`, `audit`, and `dependencies audit` name the job they run. Doctor recommends `cargo install --path . --force` only when the installed binary is behind this engine worktree. A newer or diverging binary is info, and its remediation is `ledgerful --version`. `schemaVersion` stays 1.
- **Hotspot history samples (0512):** a complete canonical `hotspots` list records `hotspot_history` when `[hotspots] auto_snapshot` is true (the default) and does not record couplings or `hotspot_trends`. `--snapshot` on that query also records couplings. A finished walk that skipped complexity, or a list whose scores are all zero, is not stored in `hotspot_history` or `hotspot_trends`. `schemaVersion` stays 1.
- **Hotspot history continuity (0511):** an empty `hotspots trend` window names the last stored sample instead of saying history never existed. The post-commit sample is inserted before indexing, inside the existing 10-second budget. `schemaVersion` stays 1.
- **Security delta and mounted routes (0509):** bare `security impact` is the git diff. `--inventory` lists every indexed policy and conflicts with `--changed`. A unique product route supplies the mounted path. Ambiguous mounts are not chosen. `schemaVersion` stays 1.
- **Dead-code test classification (0510):** default dead-code omits `tests.rs` files and exact `#[cfg(test)]` helpers. `--include-tests` restores them without `noTestCoverage`. `schemaVersion` stays 1.
- **Signature assurance status (0508):** `verify --json --signatures` always includes `assurance`. `ok` stays exit 0. Empty pins are `unpinned`, not a passing pin, and an unrequested chain stays `notRequested`. Exit codes stay 0, 1, and 3.
- **Policy evaluation status (0507):** `policy check --format json` always includes `status` (`pass`, `fail`, or `idle`). `fail` means a rule produced a violation. `idle` means a required rule did not run and nothing failed. `pass` means every applicable rule was checked and held. An all-inapplicable policy is `pass` because it required nothing. `passed` stays no-violations. Exit codes stay observe-always-zero and enforce-nonzero-only-on-violations. `schemaVersion` stays 1.
- **Review decisions (0506):** `review --json` ranks `priorDecisions` and `implementationClaims` by exact path overlap. Both arrays are the same short rows. Changelog-only overlaps follow a substantive path hit. `--include-mentions` appends stem-only rows after those hits and cannot displace them. A failed lookup sets omit-empty `partial` and keeps the hits that succeeded. `schemaVersion` stays 1.
- **Service identity (0505):** Impact `serviceMapDelta` uses the `services list` identity and omits directory-only names. The file lookup folds `\` to `/` before it matches stored `project_files.file_path`.
- **Blast availability (0504):** Review and change-context copy omit-empty blast honesty notes. Zero edges with bound seeds name native resolution instead of always suggesting `--auto-scip`. A missing indexer is a capability note and does not erase a native edge. `reason` stays the completeness or compose-failure string.
- **Temporal file evidence (0502):** Directory entries from git diffs stay out of the default temporal list and no longer count toward the leaf cap. `--include-governance` restores governance and changelog file pairs. Directory partners stay on the omit-empty audit list. `hotspots explain` adds commit subject and committer time (`+00:00`) and does not emit author names.
- **Change packet scope (0503):** Impact hotspots and service-map rows follow the change and its explained consequences. Prospective `treeClean: false` keeps the empty-tree bypass and gains a scope note. Embedded hotspot scores carry `hotspotProvenance`.

## [0.2.17] - 2026-10-14

### Security

- **Advisory gate parity (0498):** lockfile `quinn-proto` moves from 0.11.15 to 0.11.19 (`quinn` 0.11.12). Same-line patches: `event-listener` 5.4.2, `faster-hex` 0.10.1, `lru` 0.18.5, and `chacha20` 0.10.2. The required `deny` job runs `cargo audit`. This checkout does not build `quinn-proto`. Package version stays 0.2.16.

- **Audit ignore parity (0500):** `.cargo/audit.toml` ignores the same six unmaintained advisory IDs as `deny.toml`. The required `deny` job and `security.yml` stay on `cargo audit` with no extra flags. `RUSTSEC-2026-0253` and `RUSTSEC-2026-0186` stay unignored. Package version stays 0.2.16.

### Changed

- **Dependabot queue (0501):** lock-only `uuid` 1.27.0, `tokio` 1.53.2, `rand` 0.10.3, and `zeroize` 1.9.1. `dirs` 7.0.0. `comfy-table` 8.0.1 loads presets with `load_style` and keeps the ASCII `...` and UTF-8 `…` indicators. `process-wrap` 10.0.1 uses `try_inner_child_mut` inside `grouped.rs`. This supersedes the **GitHub Actions pins (0485)** pin for `taiki-e/install-action`: the five workflow uses are now v2.87.26 (`f7e5d7c9`). Package version stays 0.2.16.

- **Toolchain file and job env map (0499):** `install_docs_truth` accepts release/smoke `RUSTUP_TOOLCHAIN: stable` only in the job-level `env:` block (contiguous six-space lines before `steps:`), not under `strategy:` or inside `steps:`, with fixture tests for those false positives and for blank lines/comments that still belong to job `env`. Adds `rust_toolchain_toml_pins_the_pr_path_channel`, which locks `rust-toolchain.toml` to `channel = "1.98.1"` + `profile = "minimal"`, forbids components/targets/path, requires no bare `rust-toolchain` file, and asserts per-workflow `toolchain: 1.98.1` vs `toolchain: stable` counts across ci, security, windows-path-tests, release and smoke. Package version stays 0.2.16.

- **Local rustup pin (0496):** `rust-toolchain.toml` selects the PR-path compiler (`1.98.1`, profile minimal) for checkouts of this repo. `release.yml` jobs `build`, `mcp-package`, and `sbom`, and `smoke.yml` `install-smoke`, set job-level `RUSTUP_TOOLCHAIN=stable` so those jobs stay on floating stable. Release binaries are not claimed to build with `1.98.1`. Package version stays 0.2.16.

- **Argon2 0.6.0 (0487):** optional `argon2` moves from 0.5.3 to stable 0.6.0. The lock also takes `blake2` 0.11.0 and `password-hash` 0.6.1 (`phc` 0.6.1). Bundle KDF stays Argon2id v1.3 (64 MiB, t=3, p=1, 32-byte output). The 0.5.3 integration vector still matches. Package version stays 0.2.16.

- **Cargo minor-and-patch group (0486):** `thiserror` 2.0.21 and `thiserror-impl` 2.0.21, `encoding_rs` 0.8.42, and `libc` 0.2.190. With `std` off, `encoding_rs` drops `multiversion`. Yanked `spin` 0.9.8 moves to 0.9.9. Package version stays 0.2.16. `libc_unstable_time64` stays off. The rand advisory was already patched on 0.10.2.

- **GitHub Actions pins (0485):** `taiki-e/install-action` is v2.87.25 (`183e4297`). `dtolnay/rust-toolchain` is `e2a55d2f`, which passes `components` through an environment variable (upstream #179; no published GHSA). `vedantmgoyal9/winget-releaser` stays on the v2 line at `b7370d4d`, and the package-distribution SHA matches the workflow.

### Fixed

- **Negative stale-verify fixtures (0497):** the two CG-F35 `verify` integration tests that assert *no* staleness warning can no longer pass unless the cached impact report is genuinely stale relative to `HEAD`; both now use a nested repo root and shared `git_add_and_commit` helpers plus a new `assert_cached_impact_report_is_stale` guard. Test-only — no production verify or freshness behavior changes. Package version stays 0.2.16.

- **Stale-impact fixtures off the operator temp root (0495):** five stale-impact fixtures nest one directory deeper under the tempdir so `scan --impact` no longer walks the operator temp directory, exceeds the 25 s overall budget and skips writing `latest-impact.json`; the ask and verify HEAD commits now advance with `--no-verify` so a pending ledger transaction cannot leave that report current. Product behavior, schemaVersion, timeouts and the 0496 toolchain pin are unchanged. Package version stays 0.2.16.

- **Test-class verify budget (0494):** auto-plan `cargo nextest` / `cargo test` steps take `DEFAULT_TEST_SUITE_TIMEOUT_SECS` when `[verify] suite_timeout_secs` is absent. The 0494 measurement did not produce a `Set` value (ci and slow exited 100 and were not formula inputs; doctest was 11 seconds, `Keep`), so the constant stays 400. Fmt, clippy, and auto `--timeout 0` stay 400. An explicit `suite_timeout_secs` still replaces the built-in in either direction. `schemaVersion` stays 1.

- **Bench fixture Maven and sbt target directories (0493):** `fixtureId` skips a `target` directory whose parent contains `pom.xml` or `build.sbt`, and an sbt meta-build `target` under a `project` directory chain whose parent contains `build.sbt`. The meta walk stops at the fixture root. It still keeps `src/target/mod.rs` and a file named `target`. An sbt subproject `target/` with no sibling `build.sbt` stays in the id.

- **Install smoke no longer builds an unused SPA (0492):** `install-smoke` runs `cargo install --path . --features mcp,web --locked --force` and does not check out or download `ledgerful-frontend`. `release.yml` still builds the frontend it embeds with `--all-features`. `ci.yml` still runs its Ubuntu `web-build` at pin `4a1df7e2` (0241). This track does not change that job graph. That pin stays.

- **Embed-spa build panic names a build step (0491):** a release build with `embed-spa` and no sibling `out/index.html` tells the builder to run `npm run build` in `ledgerful-frontend`, or to drop `embed-spa` and use default features. It no longer says to pass `--spa-dir`.

- **Verify include_str stems stay on the engine tree (0483):** `verify --scope fast` injects `INCLUDE_STR_MATERIAL` only when the work root is the tree this binary was compiled from. A third-party `README.md` stays cheap and does not run those tests. The drift walker accepts comments, raw strings, char literals, and `include_str! { ... }`.

- **Bench fixture source directory named target (0490):** `fixtureId` keeps `src/target/mod.rs` and a file named `target`. It still skips a `target` directory whose parent contains `Cargo.toml`, and it still skips a `node_modules` directory.

- **Java scoped `new` package suffix (0489):** `new example.Box()` stays unresolved against same-file `com.example.Box`. A scoped `new` resolves when the segments equal the type qualified name, or when they are a segment suffix of the type path after the file package.

- **Graph export last hop (0488):** the extra query after a walk asks only for edges whose both ends are in the last admitted set. Kept nodes, kept edges, and the truncation sentence stay the same.

- **Source install no longer needs the sibling SPA bundle (0484):** `embed-spa` is off by default, so a default release build does not compile the dashboard embed. Release builds still pass `--all-features`, which embeds the SPA.

- **Bench cold wipe and compare honesty (0482):** cold prep creates the empty state tree and does not migrate the legacy sibling. `--compare` refuses a mismatched `os` or `targetTriple`. `fixtureId` skips `.git`, `.ledgerful`, a `node_modules` directory, and a `target` directory next to `Cargo.toml`.

- **Java extractor residuals (0481):** complexity discovery skips anonymous-class and enum-constant bodies. Callers use the symbol qualified name, so two `<init>` symbols in one file keep their own edges. A bare call with no same-file method is `{name}.external`. A scoped `new` matches the full qualified name, or a segment suffix of the type path after the file package.

- **`graph path` walks only node ids; header from/to stay one physical line (0479):** `ShortestPathBFS` uses edges whose both ends exist as `node` rows. A dangling intermediate is `path: none`. Stderr `from:` / `to:` run through `escape_tsv_field`.

- **`graph export --entity` emits last-hop edges among kept nodes (0478):** a walk whose last hop admits two neighbors now includes the stored edge between those neighbors. `--depth` without `--entity` is rejected before storage opens.

- **`--scope fast` injects nextest for `include_str!` cheap docs (0480):** NonCodeCheap still skips freshness, but a docs-only edit to a file compiled into a test via `include_str!` now injects those nextest stems instead of running zero tests.

### Added

- **`ledgerful bench` (0477):** run one pinned CLI child (`index-cold` default) N times against `--fixture`, print p50/p95 via `percentile_sorted`, sha-gate the 12-hex embed, write `kind` `workloadBench` under `/output/`. `--compare` emits `workloadBenchCompare` (`delta = b - a`). Not `timings`, not a `criterion` crate.

- **Java structural index (0476):** `.java` files get native symbols, same-file calls, imports, and complexity. Constructor symbols are named `<init>`. Receiver calls, overloads, and extra constructors stay unresolved via dotted `callee_name` (`obj.save`, `{name}.overload`, `new.{type}`). No routes, models, observability, SCIP, or cross-file resolution.

- **`graph export` writes the Cozo knowledge graph as GraphML or Cypher (0474):** `ledgerful graph export --format graphml|cypher` reads the node and edge store read-only. It is not `ledger graph`. Stdout is the document, or `wrote:` when `--output` is set. A selection cut by `--limit` says `truncated: yes` on stderr.
- **`graph path` reports the directed fewest-hop chain (0475):** `ledgerful graph path --from ID --to ID [--relation REL]` reads the Cozo `edge` store. A missing path is exit 0 with `path: none`. A missing node is exit 1. No `--json`. Not `ledger graph`.

## [0.2.16] - 2026-10-02

### Fixed

- **Hard-deadline units no longer read the repo `.env` (0445):** the two `hard_deadline` tests hold an empty temp cwd for the whole run so `cloud_fallback_env` cannot pick up operator keys after `isolate_cloud_env` unsets process env.

- **`hotspots --semantic` finishes the exact pair scan on a private Rayon pool (0446):** embeddings load per file, then in-process cosine on `available_parallelism` threads (chunk 64). A finished run omits `completeness`; a deadline no longer keeps only the first 64 keys per file.

- **`session` honors the hotspots overall Instant and skips the unindexed complexity fallback (0443):** `collect_hotspots` uses the same 25s Instant + `skip_unindexed_complexity_fallback` as `hotspots` list, so a finished 50/30 walk no longer spends ~80s in the `symbols` gap query.

- **`release.yml` 0-job push failures were invalid YAML (0442):** an
  unindented 0434 heredoc inside `run: |` terminated the block scalar, so
  GitHub never loaded the workflow. The packaging-sync PR body is built
  with indented `printf` so the file parses.

- **Optional `CI` job timeouts no longer mark the workflow cancelled (0440):**
  `mutation` and `search-perf` drop job-level `timeout-minutes` (that key
  cancelled the run after required jobs already passed). Step budgets stay
  120 / 30 minutes; setup steps are bound to 15 minutes. Both jobs are
  `continue-on-error` with `::warning::` and a job-summary line on a
  budget miss.

- **Root package metadata inherits from `[workspace.package]` (0439):**
  `description`, `homepage`, `repository`, and `readme` are set with
  `*.workspace = true` on root `[package]` so `cargo metadata` and
  cargo-binstall `{ repo }` see non-empty values. Member
  `ledgerful-ledger` inherits homepage/repository the same way.

- **In-tree brew/scoop templates and distribution-doc floors track Latest (0434):**
  `packaging/` is bumped from published `*.sha256` bodies. After each tag,
  `sync-engine-packaging` opens a packaging/docs PR; `release-pins.yml`
  fails on `release pins` drift. Doc claim sites are rewritten from
  `microsoft/winget-pkgs` manifests + GitHub Latest, not `winget search`.

### Changed

- **Human audit churn row lives under the audit human surface (0472):** `ledger audit` still prints each top-churned-files row with a width-40 path and the count word `entries`. The audit command prints that row in cyan. It does not own the word. Velocity still says `Total Commits:`.

- **Human audit hotspot row lives under the hotspot display surface (0471):** `ledger audit` still prints each top-hotspots row with a `display:` label and two decimal places. The audit command prints that row. It does not own the label. JSON `score` stays 0–1. The hotspot table still prints a `Display` column at three decimal places.

- **Human audit reason and risk lines live under ledger reason labels (0470):** `ledger audit` still prefixes a trailer-only reason with `[trailer] ` and still appends `(from category …)` when the risk matches the category map. The audit command prints those lines. It does not own them. JSON reason fields stay unlabeled by those suffixes.

- **Policy change-set paths live under policy.toml config (0469):** `policy check` still turns a git change list into forward-slash paths, drops empties, and sorts and dedupes them before the ADR risk rule. The check command calls that helper. It does not own it.

- **Lifecycle ledger-entry counts live under src/state (0468):** `doctor` still warns on committed `verified` rows with no bound `verification_results` row, and still tallies LOCAL rows with `sig_version` below 2 for the `sig-version` finding and `--fix` plan. The command builds those findings. It does not own the SQL.

- **Hotspot trend insert lives under src/state (0467):** `hotspots trend` and the post-commit hook still skip a `hotspot_trends` snapshot when that commit hash is already stored or the sorted path and score pairs match the previous sample, and a locked database still retries three times at 50 ms. The hook calculates hotspots. It does not own the write.

- **ADR path coverage predicates live under policy.toml config (0465):** `policy check` still treats a path as an ADR when it has an `adr` or `adrs` segment, a `.adr.md` suffix, or `architecture-decision`, and an entity still covers a path by equality or a slash-bounded prefix. The check command calls those predicates. It does not own them.

- **Trace env-var include globs compile without unwrap (0466):** `detect_trace_env_vars` compiles the matcher from the `Glob` that already parsed. A failed exclude-set build uses an empty set that matches nothing.

- **Review GitHub calls use the pins API base and version (0464):** `review` builds its four pull and check-run URLs from `GITHUB_API_BASE` and sends `X-GitHub-Api-Version: 2022-11-28` from release pins. Bearer auth and `User-Agent: ledgerful-review` stay. The other GitHub clients stay separate functions.

- **X.Y.Z version parser lives under release pins (0463):** `doctor` still reads a numeric `major.minor.patch` after trim, one leading `v` or `V`, and a `+` build or `-` prerelease suffix. A second `v` stays unparsed. `strip_leading_v` is unchanged.

- **SHA prefix equality lives under src/git (0462):** `doctor` still treats one commit id as equal to another when, after trim and ASCII lowercase, either is a prefix of the other. Empty input stays unequal. The 12-character display shortener is unchanged.

- **GitHub API version lives under release pins (0461):** `doctor`, `release pins`, and `update --binary` send `X-GitHub-Api-Version: 2022-11-28` from release pins. Doctor and update duplicate consts are removed.

- **GitHub owner and API base live under release pins (0460):** `doctor`, `release pins`, and `update --binary` resolve `Ryan-AI-Studios/Ledgerful` and `https://api.github.com` from release pins. Doctor duplicate consts are removed.

- **Leading `v` strip lives under release pins (0459):** `doctor` and `release pins` still drop one leading `v` or `V` from a release tag when they store a version. A second `v` stays. Surrounding spaces stay.

- **Commit SHA reader lives under release pins (0458):** `doctor` and `release pins` still read a top-level `sha` only when it is 40 hex characters. A short id, `main`, and a nested `commit.tree.sha` stay absent.

- **GitHub release tag reader lives under release pins (0457):** `doctor` and `update --binary` still read Latest `tag_name` only. `target_commitish` is still ignored. An empty tag stays absent.

- **SHA display shortening lives under src/git (0456):** `doctor` and `release pins` still take the first 12 lowercase characters of a commit id. Empty input stays empty. Prefix equality stays on the doctor command.

- **Worktree package version lives under src/platform (0455):** `doctor` still reads root `[package].version` as a trimmed literal string. A missing file, an unreadable manifest, unparseable TOML, a missing `version` key, a non-string version, and an empty string stay absent.

- **Engine worktree fingerprint lives under src/platform (0454):** `doctor`, `release pins`, and `update --binary` still treat a root as the engine only when `package.name` is `ledgerful` and `src/cli/args/mod.rs` is present.

- **Human scan summary and self-timing persistence resolve layout through src/state (0453):** ignore-pattern filtering and timing persistence are unchanged.

- **Flame JSON payload and the units legend live under src/state (0452):** `timings --flame` JSON keys and the stderr legend are unchanged.

- **Adoption decision lives under src/ledger (0451):** recovery plan/apply JSON and the stored-manifest query are unchanged.

- **Surface classification lives under src/surfaces (0450):** `surfaces` JSON and the checklist surface ids are unchanged.

- **Policy.toml resolution lives under src/config (0449):** `policy check` JSON and the `policy.file` checklist id are unchanged.

- **SCIP product-path detection and doctor SCIP findings live under src/scip (0448):** `doctor --json` codes and checklist ids are unchanged.

- **The doctor finding model (types and severity tallies) lives under src/doctor (0447):** `doctor --json` fields are unchanged.

- **Colored signature summary is a free function in commands (0441):** `format_summary_line_colored` takes `&SignatureAggregateCounts` instead of an inherent impl on the engine type. Colour, wording, and `Stream::Stdout` are unchanged.

- **Pure `verify` signature helpers live in `src/verify` (0438):**
  classification, tally, exit decision, and invalid-entry enumerate moved
  out of `commands/verify`. Colored summary lines and the
  `verify_ledger_signatures*` orchestrators stay in commands. Public
  `crate::commands::verify::…` names are unchanged.

- **README names Daily 5 as the human front door (0436):** the lead
  matches local-first change intelligence; the copy-paste block is
  `doctor --json` → `change-context --json` → `ledger status --compact`
  → `search init --auto-index` → `verify --scope fast`. Command
  reference lists default `--help` names plus gated `services` /
  `deploy` / `observability`. Cloud Ask is HTTP + `GEMINI_API_KEY`;
  the `gemini` CLI is optional.

- **Command/feature split plus in-tree `ledgerful-ledger` crate (0435):**
  `ledger re-sign` topology preflight lives in the ledger module (CLI copy
  stays in commands). A mixed workspace adds `crates/ledgerful-ledger`
  (`publish = false`) for types, chain, signatures, and SQLite rows. The
  engine `src/ledger` facade keeps adapters that need parent modules.

## [0.2.15] - 2026-09-24

### Security

- **`doctor --json` warns when `config.toml` assigns a plaintext provider key (0422):**
  file-sourced `gemini.api_key` / `local_model.ollama_key` /
  `local_model.ollama_cloud_api_key` emit `config-plaintext-secret`
  (warn / other). Env and `.env` fills do not. Values never appear in
  the message. Does not block `readyForPublish`. `doctor --fix` does
  not strip keys.

### Fixed

- **Agent skill and command sheet name shipped Daily 5 budgets (0431):**
  `change-context --json` documents the 25s prospective default and
  optional `--timeout`; the skill adds the edit loop (`ledger note`
  takes an entity). Graph `Drawn:` is stdout-only; HTML `#evidence`
  stays tokens-only. `index --check` names `--strict` plus the
  non-strict mixed up-to-date / stale sentence.

- **`ask` names evidence and length-stop on stdout after a model answer (0430):**
  one `[AskMeta]` trailer (counts, gatherMs, kebab provider, truncated)
  without adding `--json`. Length-stop footer and exit 1 stay.

- **`viz` names what was drawn; non-TTY `intent demo` and register success name a next (0429):**
  graph stdout prints `Drawn: N nodes, M edges` after the path. Non-interactive
  `intent demo` refuses on stderr with a TTY next. `ledger register`
  success points at `ledger stack` / `validator list`.

- **`services list` drops directory-only inferred names; empty `deploy impact` says what would populate (0428):**
  default list keeps declared or `api_routes` rows and names `--include modules`
  when others are hidden. Human `deploy impact` `noMatches` leads with
  classifiers plus one next (not reindex). JSON envelopes stay schemaVersion 1.

- **`dependencies list --all` names lock-only transitives; empty `audit` says it does not scan (0427):**
  `--all` prints `relation` (`root` / `direct` / `transitive`) from the
  locked `(name, version)` map. Empty audit always names `--input` and
  `Findings: 0` plus official `osv-scanner scan --format json -L`. JSON
  list stays schemaVersion 1 (omit-empty `relation`); audit JSON stays
  unwrapped.

- **`ledger gc --dry-run` and empty `ledger graph` buckets name the gap (0426):**
  no-selector dry-run is a 0-plan (not Usage). Assembled-empty graph
  buckets print why plus `ledger audit <entity>`. `--layer` hide
  stays `None.`. JSON graph freeze. Recovery origin refuse names
  `git remote add origin`.

- **`search --semantic` labels the mix and explains source-less previews (0425):**
  each row names its engine (`[semantic dist: …]` / `[bm25: …]`; JSON
  omit-empty `engine`). A missing preview prints a closed reason
  (`fileUnreadable` / `symbolNotInFile` / `previewWindowEmpty`) instead
  of bare `(source unavailable)`. Ranking and `kind` stay unchanged.

- **`scan --impact` omitted `--timeout` uses the persist-aware arm (0424):**
  working-tree / `--base-ref` no longer take a silent re-snapshot path.
  Omitted `--timeout` and `--timeout 25` share `should_skip_persist`;
  `--timeout 0` stays unbounded. `LEDGERFUL_HISTORY_BUDGET_SECS` now
  applies on the omitted-`--timeout` path.

- **`hotspots --semantic` honors the 25s overall Instant (0423):**
  the Cozo self-join is paged by `file_path` and stops with
  `completeness.stage == "semantic"` plus `hotspots stopped: overall budget`.
  `--timeout 0` stays unbounded. `--limit` remains emit-only.

- **`index --check --strict` exits 1 when a typed surface is `stale` (0421):**
  `--strict` now consults `surfaces[]` (mapping / routes / embeddings /
  files / symbols), not only `staleFiles`. `FreshPopulated` stays a
  file-hash fact. `unavailable` (including NotConfigured embeddings)
  does not fail the gate.

- **`ledger search` no longer treats an embedded `"` as an FTS5 column qualifier (0420):**
  MATCH phrases now go through `sanitize_fts5_query` (internal quotes doubled,
  then wrapped once). A literal `"` in argv no longer becomes `no such column`.
  Plain hyphenated queries such as `dead-code` already worked.

- **Windows CI exec fixtures no longer race cold child-startup latency (0432):**
  Heartbeat tests wait for the grandchild marker before group-kill, the
  large-output deadlock generator uses `cmd /C type` of a pre-written
  tempfile, and the verify-engine timeout proof is exit 124 plus
  `duration_ms == 1000` rather than a tight wall against spawn.

- **Working-tree analysis honors the default 25s overall budget (0419):**
  `change-context`, `impact`, and `scan --impact` now resolve omitted
  `--timeout` the same way prospective already did (CLI > env
  `LEDGERFUL_PROSPECTIVE_BUDGET_SECS` > `[impact] prospective_budget_secs` >
  25). `--timeout 0` still disables the clock (unbounded; may hang). A
  default Instant skips the unindexed `symbols` complexity fallback and
  `scan --impact` auto-graph.

- **Re-sign refuses an empty captured order; diagnose output is create-only (0418):**
  When the post-sign walk is broken and the pre-sign captured order is empty,
  `ledger re-sign` errors and rolls back instead of timestamp-sorting LOCAL
  rows or writing a one-entry maintenance head. `ledger diagnose --output`
  still refuses an existing path; the write now uses `create_new` so a file
  created after the exists check is not truncated.

- **Legacy adoption attests rows without inventing their order (0417):**
  `ledger recovery plan` writes a canonical manifest. `ledger recovery apply --yes`
  appends one maintenance attestation and does not rewrite existing `prev_hash`
  values. Strict `verify --signatures --chain` still fails on extra genesis.
  `--accept-adoption` can succeed and still says historical continuity is not
  established. `ledger adopt` remains the drift command.

- **Chain diagnosis does not promise a blocked re-sign (0416):**
  `ledger diagnose` reports the full anomaly set and exits 0 when the
  read succeeds. `verify --chain` still exits non-zero and still caps
  break samples at 20. `ledger re-sign` refuses extra genesis and
  forks before it creates a backup or a new signature. A bad
  signature can look like an orphan; diagnose reports that class, and
  re-sign still repairs it.

- **Search performance gate measures the query (0415):** the integration
  test no longer fails a debug process spawn that exceeds 500 ms.
  Ranked and regex searches assert JSON hits instead. The hard budget
  is an ignored release in-process p95 (`search-perf` CI job). That
  job is not a required status check. A bad regex still exits 1.

- **Verify suite budget follows an omitted timeout (0414):**
  `verify --timeout` is optional. Omitting it leaves the planned step
  budget, so `[verify] suite_timeout_secs` can sit above 400 seconds.
  An explicit value is still `min(planned, flag)`. Auto `--timeout 0`
  stays the 400-second ceiling. The suite key applies to auto-plan
  `cargo test` / `cargo nextest` steps only. Fast empty-changes stays
  fmt 60 / clippy 400. Manual omitted stays 600 seconds.

- **Ledger status --all JSON includes history (0413):**
  `ledger status --all --json` adds `history` and `historyCount`
  for the local committed rows, including an empty array and `0`
  when nothing is committed. Without `--all`, both keys stay
  absent and `schemaVersion` stays 1. Human `--all` clips the
  summary and entity columns; the JSON summary stays full.
  Top-level `status` still has no `--all`.

- **Regex search drops unstored whitespace trigrams (0412):**
  `search --regex` no longer ANDs 3-character windows that contain
  ASCII whitespace. Those strings are not tokens under the
  `code_trigram` analyzer (`WhitespaceTokenizer` splits on ASCII
  whitespace only). When every window is unqueryable, candidate
  selection uses the existing all-paths fallback. A non-breaking
  space stays in the AND. Explicit `--regex` surfaces candidate-cap
  truncation when a match was kept. The search format stamp is
  unchanged.

- **Ask length stop is partial (0411):** when the model stop
  reason is `length`, Ask still prints the answer, then exits 1
  with stderr `Answer truncated: model stop reason length.`
  Other stop reasons, including a missing reason, stay exit 0.
  Ask's completion cap is 1024, the existing Ollama
  `num_predict` ceiling. MCP `ask` reports `isError: true` for
  that child exit. The prompt-packet `truncated` flag is unchanged.

- **Dead-code JS unknown, not unreachable (0410):** a language
  enters the reachability set only from a non-deleted, non-vendored
  caller file. Vendored JavaScript callees no longer mark product
  `.js` symbols unreachable. `include_vendor` does not reopen that
  set. Weights, the 0.75 threshold, and the honesty footer are
  unchanged.

- **Verify chain follows the signed head (0409):** when
  `chain_head.latest_entry_hash` matches a local entry, `verify
  --signatures --chain` walks backward from that hash. Older empty
  `prev_hash` rows stay extra genesis and the exit stays non-zero.
  The human line states signed-chain length, head length, and that
  count. `--against-export` classifies the signed chain (`match` or
  `extends`) instead of a one-entry earliest-null walk. Re-sign and
  synthesized heads stay on the head-less walk.

- **Verify CLI timeout emits JSON (0408):** `--timeout` caps each
  auto-policy step (`min` with the 60/400 plan; auto `0` stays the 400
  ceiling). A step that hits the cap is a fail row (`exitCode` 124,
  `Step timed out after`) and later steps are not started. Manual `0`
  is an immediate timeout row, not a disabled clock. Dry-run steps
  include `timeoutSecs`.

- **Ask RRF once per list and CamelCase term (0406):** same-path
  duplicates in one RRF list contribute once (first rank);
  first-structural snippet unchanged. `CodeIdentifierTokenizer`
  dual-emits the full CamelCase / PascalCase identifier so
  `search_term_exact` locates `ProvenanceAction` the way snake_case
  already does. FTS format stamp `code_tokenizer_v3` forces a
  one-time rebuild (`search` / `index`; Ask does not rebuild).

### Added

- **Hotspot explain contribution evidence (0393):** bounded
  `hotspots explain` names contributing commit ids (cap 5) or
  omit-empty `emptyReason: notInWindow` when the file is absent
  from a complete window. `--days` copy uses days, not the default
  commit count.

### Changed

- **Ask global gather latency (0405):** clean-tree Ask skips embed+KG+FTS
  for LLM-instruction / ping tokens (`pong`, `hello`); KG neighborhood
  attaches for `--semantic`, definition-shaped, or GlobalConceptual
  queries — not mere `is_global`. `[Evidence]` stays four tokens.
  stderr `gather {ms}ms` and skip banner
  `gather skipped (llm-instruction|ping)`. Unconfigured backend on
  the skip path is a configure error (no empty-snippets substitute).
  `--semantic` and one-word subsystem queries (`config`, `MCP`) still
  gather.

- **Semantic function-grain chunks (0404):** embed text prefixes
  `fn name` / `Type.method`; declaration-only Rust `mod x;` is not
  a chunk; incremental file hashes include grain id `fn-name-v1` so
  the formula refreshes on the next `index --semantic` without a dim
  wipe. Search/Ask keep pre-header vectors until that run.

- **Init operator pack (0403):** opt-in `init --operator-pack` fills
  product-default coverage/bridge and a missing nightly task without
  clobbering on-disk `true` or baking a cloud Ask model. Bare `init`
  stays 0186-A default-off. `configure --apply` accepts same-list
  global+child when the child will be catalog-visible after global.
  `--force` help matches skip-gitignore (does not overwrite config).

- **Bridge query unquoted join (0402):** `bridge query configuration
  provenance` joins remaining words like `search` (`query.join(" ")`).
  `--json` still `kind: bridgeQuery`. Hidden CLI; do not enable on EXEC.

- **Sync cursor/verify human tokens (0401):** human `sync cursor` names
  `lag.reason` and `Next:` without inventing wall-clock lag. Human
  `sync verify` failures prefix the closed `verdict` token on stderr.
  `--json` envelopes stay 0365 (no `kind`; stdout `message` unprefixed).

- **Observability persist-empty disk fill (0400):** default `observability
  coverage` / `diff` fill from repo-root OpenSLO when persist is empty
  (`preview: true`; no graph write, no session cookie). `--preview` still
  never opens Cozo. 0215 empty taxonomy stays when the fill misses.

- **Deploy impact ungated classify (0399):** `deploy impact` cheap git-diff
  classify runs on product-default coverage (global off). Gated empty is only
  an explicit `coverage.deploy.enabled=false` under global on. Surfaces catalog
  deploy readiness is unchanged.

- **Data-model rusqlite Row extraction (0398):** default `data-models list`
  extracts rusqlite `Row` mapper functions and `query_map` struct
  construction in addition to FromRow/Queryable/Insertable. SQL
  migrations stay `notWired`. Token `rustPersistenceDerive` is unchanged
  and now also names those mappers.

- **Services default usable evidence (0397):** gated `services list`
  persist-empty fills from the same non-writing infer as `--preview`
  (`preview: true`; human title `Service topology preview (not persisted)`).
  Kind-token names (`BUILDER`, `TEST`, `METHOD_CALL`, `DECORATOR`,
  `APP_METHOD`) are omitted. Persist inference still follows coverage;
  `--preview` still never writes `service_name`. Surfaces stay persist-only
  readiness.

- **Flame exclusive-ms units (0396):** `timings --flame` documents exclusive
  milliseconds (stderr legend; JSON omit-empty `weight_unit` /
  `window_days`). Search records `config_load`, `storage_open`,
  `index_open`, and `semantic_ready` in addition to the 0364 four names.
  `--export` stays pure collapsed stacks. `--inner` grouping is unchanged.

- **Ask gather mix (0395):** `ask --semantic` always blends Tantivy
  lexical hits with nonempty vectors, rewrites definition-shaped NL
  to identifiers (`project_symbols.symbol_name` JOIN
  `project_files`), and fuses vectors + FTS + `search_term_exact`
  with unweighted RRF (`k=60`). `[Evidence]` keeps the 0312 four
  tokens; omit-empty `structural=N` when the symbol list contributed.
  Cold completion still degrades to retrieved context (not the empty-
  evidence refuse).

### Fixed

- **Bridge export `--hotspots` hang (0394):** `bridge export --stdout
  --hotspots` honors `--timeout` (overall emit; default 25s) with a
  real cancel flag and skips the unindexed complexity fallback when
  that Instant is set, so the Snapshot emits before a 20s kill.
  When `--hotspots` owns the walk, orchestrator git-history
  enrichment is skipped (`payload.impact` hotspots/couplings stay
  empty; `payload.hotspots` is the requested dataset). Skip-open
  uses `stop` without `emptyReason: noMatches`. Stderr
  `bridge export stopped: overall budget` is Budget-only.

- **Hotspot explain score vs restored complexity (0393):**
  `hotspots explain` recomputes `score` from the indexed complexity
  restored onto the Metrics line, not walk zeros after an
  unindexed skip.

- **Unscoped ledger audit emit during walk (0392):** unscoped
  `audit` / `ledger audit` reuse `poll_overall_stop` (cancel-honest
  `completeness.stop`) and skip the unindexed complexity fallback
  when an overall Instant is set (including the omitted-`--timeout`
  default 25s Instant). Stderr `audit stopped: overall budget`
  prints only on budget stops. Complete-walk Instant still uses
  stage `ci_trend`.

- **Hotspots list/explain emit during walk (0391):** default
  `hotspots` list and unbounded `hotspots explain` reuse
  `poll_overall_stop` (cancel-honest `completeness.stop`) and skip
  the unindexed complexity fallback when an overall Instant is set.
  Stderr `hotspots stopped: overall budget` prints only on budget
  stops.

- **Range review emit during walk (0390):** `review` reuses
  `poll_overall_stop` during the pipeline (not only when tests
  inject an already-expired Instant) and skips test-gaps /
  affected-flows once overall already fired. Overall-stop still
  emits 0348 `completeness.scope=overall` and does not rewrite
  `latest-impact.json`.

- **Prospective emit during walk (0389):** `change-context` /
  `impact` / `scan --impact --paths` poll `poll_overall_stop`
  while enrichment is in flight (not only when tests inject an
  already-expired Instant). Overall-stop still emits 0347
  `completeness.scope=overall` and does not rewrite
  `latest-impact.json`.

## [0.2.14] - 2026-09-18

### Added

- **Bridge export dataset provenance (0367):**
  `bridge export` stamps requested-versus-emitted
  `payload.datasets[]` on the Snapshot
  BridgeRecord. `--hotspots` uses
  `config.hotspots` window/decay/limit plus
  `history_budget_secs`. `--scope` filters
  during the crawl; `--madr` is `notWired`.

- **Bridge query result states (0366):**
  `bridge query --json` emits a closed
  `kind: bridgeQuery` envelope
  (`disabled` / `unavailable` / `failed` /
  `empty` / `populated`). `ok` agrees with
  process exit. Ask fail-open is unchanged.

- **Sync operational evidence (0365):**
  `sync::run` appends JSON-line events
  to `sync.log`; `sync log --json`
  exposes `events[]` and `--failed`.
  `sync verify --json` emits a closed
  `verdict` over signed and tampered
  bundles.

### Fixed

- **Hook refresh path prefix honesty (0378):**
  `doctor --apply-hook-refresh --dry-run` no longer treats a
  worktree root that is only a text prefix of the commondir
  hooks path as relative (`/tmp/proj` vs
  `/tmp/proj-main/.git/hooks` is `.git/hooks`, never
  `-main/.git/hooks`). Human and JSON preview paths stay
  repo-relative `/`.

- **Semantic index width and honesty (0377):**
  `index --semantic` recreates `snippet_embedding` at the
  preferred width (configured > probed) when stored differs,
  and purges `semantic_file_hash`. Query/Ask still open stored
  and do not drop the relation. Search constructor errors are
  not labeled empty-index. The reserved lexical slot can admit
  an overfetch/evicted path. Ask Tantivy keeps max score per path.

- **Unscoped audit cancel stage gates (0376):**
  `audit` / `ledger audit` leave cooperative stage gates
  when Ctrl-C sets cancel, including `--timeout 0`.
  Cancel is not labeled `overall budget`. History-budget
  hotspot walks stay history-only.

- **Hotspot snapshot budget-skip honesty (0375):**
  `hotspots --snapshot` no longer labels a persist-budget
  or cancel skip as a young repo (`fewer than 10 commits`).
  Truncated coupling walks are still not stored as complete.

- **Working-tree cancel persist (0374):**
  `impact` / `scan --impact` Ctrl-C without an
  overall Instant no longer rewrites
  `latest-impact.json` from a truncated packet.
  `--timeout 0` is not a timed auto-graph skip.

- **Hook refresh preview contract (0373):**
  `doctor --apply-hook-refresh --dry-run` is an
  isolated no-write preview (path + block id,
  no health catalog, no state create).
  `--json --dry-run` emits one pretty
  `schemaVersion` 1 `kind: hookRefreshPreview`
  (`executed: false`). `--json --apply-hook-refresh`
  without `--dry-run` stays rejected.

- **Ledger GC preview selections (0372):**
  `ledger gc --stale --orphans --dry-run`
  prints every requested class (empty
  included) plus Protected and an
  unconditional no-write footer. `--orphans`
  is TTL PENDING (same selector as
  `--stale`), not a git-commit scan.
  Preview never writes. Combined `--force`
  dedupes the shared candidate set.

- **Index repair preview JSON (0371):**
  `index --repair-metadata --dry-run --json`
  emits one pretty `schemaVersion` 1
  `kind: indexRepairPreview` plan
  (`executed: false`, locked `proposed[]`).
  Preview does not write. Human `--dry-run`
  copy and executed `--yes` repair stay
  unchanged.

- **Standalone graph visualization (0370):**
  `viz` and `viz --view services` write offline HTML
  with pinned vis-network 10.1.2 (no unpkg). Graph
  Louvain and edges stay inside the `--limit`ed node
  set. Gated services view uses the declared
  `[services]` overlay instead of leftover Cozo
  counts.

- **Evidence chain disclosure (0369):**
  `export evidence` `gateModeDisclosure.chainContinuityStatus`
  says `verified:` only after a gated `prev_hash`
  walk plus a real stored signed head. Broken
  walks with a valid head signature are
  `signed-head-only:`. Consecutive gate-mode
  ranges no longer invert.

- **ADR export lifecycle Status (0368):**
  `ledger adr export` and SOC2 ZIP `adr/*.md`
  stamp `- **Status**` from `adr_metadata`
  (default `proposed`) and put change type on
  `- **Change type**`. List envelope unchanged.

- **Timings inner/flame stage coverage (0364):**
  Inner spans group by command with an
  uninstrumented denominator; capture ignores
  non-`ledgerful` tracing targets; flame folds
  identical stacks and walks parent spans.
  0330/0346 comparability unchanged.

- **Dead-code trait dispatch (0363):** Trait-impl
  Methods with Ambiguous/unresolved method-call
  edges are unknown reachability, not 97% dead.
  0314 kinds and 0149 envelope unchanged.

### Changed

- **Dogfood pin v0.2.14 (0380):** Workflow A
  `ledgerful-pr-scan.yml` pins published **v0.2.14**
  plus Linux gnu sidecar
  `2b1ac064a2db39b17c0dda4a88505930f91a8ab69af00cd8c42225c1bda8f9f1`.
  Action `uses:` is `#18` squash
  `a867acedfb80798c4d96bea9f68020b2f899b3bd`. Engine packaging templates match the
  published sidecars. Winget copy is search-honest
  (live 0.2.13; v0.2.14 pending index).

- **Cargo minor/patch batch (0384):** Bump
  toml 1.1.6, rusqlite 0.40.2, uuid 1.26.1,
  crossbeam 0.8.5, encoding_rs 0.8.41,
  owo-colors 4.4.0, tower-http 0.7.1,
  blake3 1.8.7 (drops `arrayref`), flate2
  1.1.10, which 8.0.6, and gix-packetline
  0.21.5. Clap stays **4.6.6**; gix stays
  **0.84.0**. Not a Security/GHSA claim.

- **install-action pin (0383):** Pin
  `taiki-e/install-action` tagged **v2.87.14**
  (5 sites). Catalog `tool:` inputs stay
  unversioned (nextest / cargo-llvm-cov /
  cargo-mutants). No Cargo bump.

- **Engine GHA digest pins (0382):** Pin
  `softprops/action-gh-release` **v3.0.3**,
  `Swatinem/rust-cache` tagged **v2.9.2**, and
  `dtolnay/rust-toolchain` SHA `02cb101e…`.
  PR-path `toolchain: 1.98.1` (0272) and
  release/smoke `stable` stay. No Cargo bump.

- **Engine dogfood v0.2.13 (0381):** Workflow A
  `ledgerful-version` + Linux gnu sidecar
  checksum track published **v0.2.13**. Action
  `uses:` SHA stays 0334 / #337 (`259a5e5…`).
  No Cargo bump.

- **Sync cursor HLC readout (0365):**
  Human output explains Hybrid Logical
  Clocks and extract-vs-apply order.
  `lag.status` stays `unknown` (0327).

- **Config readout provenance (0362):** `config verify` human unscoped
  names the four-section health catalog and clap next. Config-backed
  semantic concurrency rows emit `origin`; Auto/derived rows still omit
  it; Inherited keeps `source: inherited` with file origin. `config view`
  stays a redacted dump; unscoped human names `--section`/`--key`.
  Success `--json` stays a bare array.

- **Ledger stack/validator list readout (0361):** Empty `ledger validator
  list` names `0 registered` and clap next (no empty table). `ledger
  stack` names clap-required flags without invented terms and prints
  `Blocking at start_change: yes|no` (rules block only when
  `ledger.enforcement_enabled` and `gate.mode=enforce`). `--json` keeps
  0281 `next` strings; omit-false `rulesNotEnforced`. List `--json` stays
  a bare array. Enable/Disable/Remove open writable storage.

- **Observability coverage/diff evidence (0360):** `--preview` parses
  repo-root OpenSLO YAML without opening Cozo or writing state.
  Coverage `--json` always names `inputs` / `notWired: ["endpoints"]`
  and item `health`. Diff `--json` is `schemaVersion` 1 /
  `kind: observabilityDiff` with relative `sourceFile` (including
  metrics). Unparseable YAML is `parseErrors[]`, not a silent skip.
  Persist empty taxonomy stays 0215. Clap no longer claims endpoints.

- **Security boundaries operator envelope (0359):** `security
  boundaries --json` is still the unwrapped object, plus additive
  `schemaVersion` 1 / `kind: securityBoundaries` / compact `links[]`
  (`@id`, relative `sourceFile`, `enforcement: none`). Bespoke
  `freshness` (`cozoGraph` / `available`|`empty`) is not
  `SurfaceFreshness`. Graph `auth_nodes` stay. REST
  `{meta, boundaries}` is unchanged. Human table adds Source and
  Enforcement. Not a live PDP.

- **Deploy impact cheap detect (0358):** `deploy impact` classifies dirty
  manifests from git status (no impact orchestrator / SQLite). Gated empty
  stays 0324-honest. JSON always names `defaultPatterns` / `classifiers`.
  `--timeout` on `impact` is an overall emit budget (default 25s; `0`
  unlimited). Completeness `stage: deploy` on overall stop. Stderr
  budget token is Budget-only (cancel is silent).

- **Data-model extract inspectability (0357):** `data-models list` /
  `impact` always emit `supportedExtractors` / `notWired`. Product-empty
  copy names Rust persistence derives and says SQL migrations are not
  extracted. `--changed` remains a dirty-path filter (0146) with
  extract-backed `is_changed` evidence. `fieldImpact: unsupported`
  stays; SQL/migrations stay unwired.

- **Service topology inspectability (0356):** `services list` / `diff`
  stay a gated inventory. `--preview` infers topology in memory and
  never writes `service_name` or the 0300 session cookie. `--full`
  lists up to 200 files per service. Gated empty names declared
  `[services]` and no longer prints a header-only table. JSON keeps
  `emptyReason: disabledByConfig` when `results` is empty and adds
  `inferenceState` / omit-empty `declared` / item `source`.

- **Federation export preview (0355):** `federate export --dry-run` is a
  non-writing human summary (no `FEDERATED SCHEMA PREVIEW` banners and no
  JSON dump). `--json` / `--dry-run --json` emit `schemaVersion` 1
  `kind: federateExportPreview` with `--limit` (default 200, max 5000),
  omit-empty `head` / `line`, and empty next `ledgerful scan --impact`.
  Write path (`federate export` / `--out`) still writes the full
  `schema.json` 1.1. `--dry-run` and `--json` conflict with `--out`.

- **Surface product readiness parity (0354):** `surfaces` / `tour` marks
  `data-models` ready only when default `data-models list` would emit a
  product row. Fixture-only inventories are empty with next
  `ledgerful data-models list --include-fixtures`. 0185 keys and 0300
  cookies are unchanged.

- **Hotspot budget data readiness (0353):** `hotspots budget --json` always
  names `dataset: hotspot_history`. Empty snapshots add omit-empty
  `emptyReason: noSnapshot` and print-only `next: ledgerful hotspots --snapshot`
  (do not auto-run). All-non-finite stays `NO_DATA` without claiming the
  snapshot is missing. 0310 statuses, `--fail`, and default 0.5 are unchanged.

- **Trigram search diagnostic readout (0352):** hidden `search-trigrams`
  stays a content-trigram AND path list (stdout one path per line) and
  now reports count, truncation, empty/invalid/empty-index states on
  stderr. `--json` emits `schemaVersion` 1 `kind: searchTrigrams` with
  Count-backed `totalMatching` (not an 0136 `search --json` key).
  `--limit` is clap `1..=5000`. Ordinary source search is
  `ledgerful search`.

- **Semantic Ask retrieval parity (0351):** `ask` and `search --semantic`
  share embedding-dimension resolution (configured > probed > stored
  `snippet_embedding` column). Unset no longer guesses 384 or opens a
  0-width store. Ask falls back to Tantivy BM25 when vectors cannot run;
  empty evidence still refuses generation (0312). `search --semantic`
  unresolvable-dim falls through to BM25 instead of exiting. Query-path
  dimension mismatch does not recommend `update --migrate`. Sample
  `docs/examples/config.toml` uses live `dimensions = 768` for
  nomic-embed-text.

### Added

- **Ledger audit traversal deadline (0350):** unscoped `audit` /
  `ledger audit --timeout` is an overall emit budget (default 25s; `0`
  disables). Additive JSON `completeness` (`scope=overall` + pipeline
  `stage` slug) on the bare `ProjectAuditReport`. Token
  `audit stopped: overall budget` is stderr-only under `--json`. History
  stays `[hotspots] history_budget_secs` (default 45). Entity-scoped
  `ledger audit <entity>` still ignores `--timeout`.

- **Hotspot interactive deadline (0349):** `hotspots --timeout` is an
  overall list/explain emit budget (default 25s; `0` disables). Additive
  JSON `completeness` (`scope=overall` + `stage` slug) on the list
  envelope and on `hotspots explain --json` (`kind: hotspotExplanation`).
  Token `hotspots stopped: overall budget` is stderr-only. History-walk
  seconds stay `[hotspots] history_budget_secs` (default 45). Place
  `--timeout` before `explain`. `trend` / `budget` ignore parent
  `--timeout`.

- **Range review deadline (0348):** `review --timeout` is an overall emit
  budget (default 25s; `0` disables). Additive JSON `completeness` on the
  `kind: review` envelope (`scope=overall` + `stage` slug). Token
  `review stopped: overall budget` is stderr-only. Does not rewrite
  `latest-impact.json`. **0349** moved hotspots list/explain `--timeout`
  to overall emit; **0350** moved unscoped `audit` `--timeout` to overall
  emit.

- **Prospective analysis deadline (0347):** `change-context`, `impact`, and
  `scan --impact` take `--timeout` as an overall analysis budget (default 25s
  on `--paths`). Enrichment stops cooperatively; scoring runs once on the
  partial packet. Additive JSON `completeness.scope=overall` + `stage` slug.
  Does not rewrite `latest-impact.json` on prospective or on overall-stop
  working-tree runs.

### Fixed

- **Timings missing-prior / unhashed honesty (0346):** `timings --explain`
  no longer invents `vs prior week (0 ms)` when there is no success prior
  baseline (empty week **or** all failed). A sole missing/empty `argv_hash`
  bucket is `incomparable_reason: unhashedArgv` and never `comparable: true`.

- **Federated Live-dup `lastScanned` (0345):** `federate status` keeps the
  later *parsed* RFC3339 instant among same-path Live cache rows
  (`…00.5Z` beats lexicographically greater `…00Z`). Unparseable stamps
  fall back to lex; equal instants keep the first string.

- **GHA inline `on:` events (0344):** `ci list` `triggers[]` records
  event names when a two-space `on:` child has an inline value
  (`push: {branches: [main]}`, `push: null`, `workflow_dispatch: {}`).
  Nested filter keys stay non-events. Job `if` / `needs` / scalar
  `environment:` after `steps:` at job indent are captured.

- **Deploy-manifest inventory (0343):** `index --incremental` (and
  `index --analyze-graph` extract) writes `deploy_manifests`, so a
  deploy-only repo can show gated `coverage.global` and `surfaces`
  deploy empty `next` is honest. Coverage flags do not gate the write.
  Stored `risk_tier` is the base map, not `deploy impact` coupling.

### Added

- **Verification diagnostic contracts (0321):** `--json --dry-run` /
  `--json --health` / `--json --signatures` (and `--chain` /
  `--against-export`) emit sibling `kind` envelopes (`verifyDryRun`,
  `verifyHealth`, `verifySignatures`). Mixed diagnostic flags refuse with
  empty stdout. `tests --json` mapped items add `kind` / `location` /
  `selector` (no `+` / `-E`) plus a mapping freshness row. Docs-shaped
  paths are dropped from test-gap “unmapped” / “tests missing” claims
  (`omittedDocsCount`).

- **Ledger readout UX (0320):** `ledger graph` gains `--compact` / `--layer`
  and omit-empty JSON `completeness` when the existing 150-node / depth-2
  cap hides further hops or nodes. `ledger adr list --json` is a
  schemaVersion 1 `kind: "ledgerAdr"` object with `--status` filter.
  `ledger export-provenance --limit` / `--offset` pages the genesis→head
  bare array and reports truncation on stderr.

### Changed

- **Utility status evidence (0328):** `web status --json` names PID state
  (`running` / `stalePid` / `reusedPid` / `noPidFile`) and always emits
  `next` without starting or stopping the server. `usage status` names
  compiled Cargo features vs telemetry consent; ingest `features_enabled`
  is unchanged. `daemon --help` describes LSP on stdio (`--interval`
  accepted, unused). `usage` / `daemon` stay off default features.

- **Federate/sync status evidence (0327):** `federate status --json` lists
  live peers with `lastScanned`, omit-empty `schemaGeneratedAt`, and
  freshness (`available` / `stale` / `unavailable`) from sibling
  `schema.generated_at` vs last scan — not GitHub, not the configure
  3-day catalog. `sync cursor --json` and `sync log --json` name
  missing vs never-run vs unreadable without invented lag. Human cursor
  missing HLC prints `Never`.

- **Declared CI inventory (0326):** `ci list --json` adds `filePath`,
  event-name `triggers`, omit-empty `jobIf` / `needs` / `uses`, and
  always-present `scope` (`declaredWorkflowJobs`; not GitHub required
  checks or live runs). Human table names the same ceiling. Triggers
  are `on:` event names only (not branch/cron list items).

- **Scoped readiness honesty (0325):** Empty `ledger validator doctor`
  prints registered/enabled/inspected/resolved counts and does not
  claim a health pass. `policy check --format json` always includes
  `evaluation` (checked / idle / off / skipped); live `rulesDeclared`
  is 5 and default zeros are a legacy sentinel. CLI `doctor --json`
  always emits `readyForPublishScope.notRequiredForReady`; sidecar
  stays frozen. `readyForPublish` remains zero block findings.

- **Advanced-surface honesty (0324):** Disabled `deploy impact` empty
  copy leads with the coverage switch, not “No deployment impact
  detected.” (`emptyReason` stays `disabledByConfig`). Catalog child
  rows and `configure --apply a,b` clap split stay pinned. Isolated
  fixtures prove a populated `services diff` after fixture-only
  coverage + `index --analyze-graph`. Observability inputs stay
  repo-root `observability/` OpenSLO (`kind: Service` + SLO).
  Coverage default remains off.

- **Config evidence and schema UX (0323):** `config verify` rows with a
  `toml_key` get additive omit-empty `origin` / `location` from on-disk
  TOML presence (`source` follows presence; derived rows omit both).
  Fail `config verify --json` adds `schemaVersion` 1, `kind: configVerify`,
  `ok: false`. `config schema --json` JOINs `filePath`, reads live
  `confidence`, and emits `requiredness` (`unknown` first). Human
  `config diff` prints sorted `file_paths`. View `--section`/`--key` and
  0216 empty-default stay.

- **Verify diagnostic `--json` (0321):** the five former refuses for
  `--json` + `--health` / `--dry-run` / `--signatures` / `--chain` /
  `--against-export` become the three kinds above. Executed
  `verify --json` is unchanged (schemaVersion 1, no `kind`). Signature
  JSON collect-then-emits chain/checkpoint dimensions; human `!json`
  first-break strings stay. Checkpoint `match`/`extends` stay exit 0;
  fail kinds stay exit 1. Stored-head fails surface on omit-empty
  `chain.head` (`signatureValid` / `hashMatch` / `lengthMatch`).
  Diagnostics do not write `latest-verify.json`.

- **Export-head file banner (0320):** file-mode `export head` SUCCESS
  states the write is a checkpoint, not a verification. `--stdout` /
  `-o -` bytes stay 0182-identical.

- **Surface freshness provenance (0313):** `index --check --json` emits
  additive `surfaces[]` (file-hash vs mapping/routes/embeddings).
  `change-context --json` emits additive `freshness[]` for derived
  surfaces + impact cache (no blake3 walk; no `latest-impact.json`
  rewrite). `scan --pr` keeps `treeClean` as range emptiness, adds
  omit-empty `scopeNote` when `changeCount > 0`, and labels the human
  line `Range:` instead of `Working tree:`. schemaVersion stays 1 / 1 / 2.
  `--strict` stays file-hash only.

- **Retrieved answer evidence (0312):** Semantic `search` emits a source
  preview (`results[].content`) and `line` when known instead of
  `name (offset, dist)` labels. `ask` reconstructs the same hit windows
  and refuses LLM generation when global/`--semantic` retrieval is empty
  after BM25/KG fallback (`Note: no retrieved snippets for this query.`
  plus `[Evidence] semantic=…` counts). `schemaVersion` stays 1.

- **Doctor local readiness (0311):** `doctor` probes `GET {origin}/health`
  first (never `/v1/health`) so a listening cold router is
  `completion-not-ready` without POSTing `/v1/chat/completions`.
  The health GET (and optional `/models` follow-up) uses the same
  0143 spawn + `recv_timeout` per-attempt deadline as other doctor
  probes (`max_retries = 0`); a hung DNS/read is abandoned and does
  not fall through to a completions ping.
  Additive top-level `completionReadiness` (`cold` / `loading` /
  `busy` / `ready` / `unreachable` / `fallback_failed`);
  `schemaVersion` stays 1 and finding codes stay frozen.
  `index --semantic --dry-run` prints configured `0` dims as `unset`,
  not “probed at runtime”.

### Fixed

- **Config verify empty/whitespace `base_url` origin (0342):** `config
  verify` attributes `local_model.base_url` with the same emptiness as
  `resolve_string` (no TOML trim). Whitespace TOML is `origin: file`
  even when env is set. Empty TOML after env/dotenv miss is
  `origin: default` (omitted without `--verbose`), not `file` for a
  placeholder cell.

- **Verify unsigned+chain JSON exit (0341):** `verify --json
  --signatures --chain` keeps unsigned-required exit **3** when the
  chain is structurally intact. `chain_break` is structural /
  stored-head / checkpoint / missing-head-downgrade, not every
  `first_human`.

- **Verify unquoted backslash escape (0340):** Unquoted `\` in the
  verify argv scan skips the next character (POSIX/shlex), so `\"`
  cannot open a phantom quote that hides a later `|` / `;`. Quoted
  nextest filtersets stay Direct.

- **Graph JSON cap stderr and provenance page cost (0339):** `ledger
  graph --json` writes the documented neighborhood-cap stderr line when
  `completeness` is present (JSON `completeness` stays). `ledger
  export-provenance --limit` / `--offset` pages with SQL `COUNT` +
  `LIMIT`/`OFFSET` instead of loading the full genesis→head vec.

- **Security impact labels and coverage coupling (0338):** `security
  impact` resolves policy labels with the same
  `annotations → raw @id → cedar_id → stored` chain as
  `security boundaries`. Coverage probe failure degrades JSON
  `coverage` (`linkedEndpoints`/`indexedEndpoints` unavailable)
  instead of hiding the inventory. REST `{meta, boundaries}`
  unchanged.

- **Freshness reason vs status (0337):** `index --check` `surfaces[]`
  `symbols.reason` no longer claims a content-hash match when status is
  `stale`. Empty derived rows (`mapping` / `routes` / `embeddings`, and
  `tests --json` / change-context `freshness`) stay `available` and
  append “up to date with index head” only when both heads are present
  and equal.

- **Data-models `--changed` empty fixture note (0336):** Human
  `data-models impact --changed` empty with omitted fixtures prints
  the omit footer after CleanDiff. JSON stays `cleanDiff` /
  `No changed data models found.` and still echoes
  `includeFixtures` / `fixturesOmitted`.

- **Endpoints post-omit empty and nest layer order (0335):** Default
  `endpoints` after fixture omit is `emptyReason: noMatches` (not
  CleanDiff without `--changed`). Axum inferred auth follows layer
  order: `.layer` / `.route_layer` apply only to routes registered
  before that call (inline nest does not secure sibling `/health`).
  schemaVersion 1. `GET /api/endpoints/changed` unchanged.

- **Hotspot presence when HEAD is missing (0333):** CLI
  `hotspots --json` and session `files[]` omit emit-time
  `presence` when HEAD is unborn or unresolvable. `presence:
  "historical"` is only for a path absent from a readable HEAD.
  Shared `Hotspot` / MCP / `GET /api/hotspots` stay without the
  key.

- **Unix Latest extract resource bound (0332):** `update --binary`
  extracts `{stem}/ledgerful` in memory (`tar` + `flate2`) instead of
  host `tar -xzf` into staging. Declared size is checked before the
  payload; a missing member is distinct from a parse failure. Extra
  members above the extracted-size cap are refused without naming
  `ledgerful`. The 150 MiB extracted / 80 MiB download caps are
  unchanged.

- **Symbol identity readout (0331):** `symbols --json` omits `qualifiedName`
  when it equals `name` (persist fallback is not a qualified identity).
  Human lines print stored `Type.method` when it differs. Class/Interface
  help matches extractors (C++/TS Class; TS/Go Interface). JSON
  `schemaVersion` stays 1. T233 identity stays `(path, name, kind)`.

- **Timings workload comparability (0330):** `timings` summaries qualify
  by `argv_hash`, success-only percentiles, sample size, and duration
  spread (`comparable` always serializes). `--explain` uses p50 and
  refuses an incomparable percent (no `up 128104%` class). Local explain
  is not LIMIT-truncated. JSON `schemaVersion` stays 1. `timings-0` is
  not pruned.

- **Windows human chrome (0329):** Doctor marks/bullets/rules/trailers,
  schema lock cell, security caption arrows/dashes, setup banners, and
  the staleness arrow follow 0181 `LEDGERFUL_TABLE_STYLE` (Ascii fallback
  on Windows CP437 / non-TTY). `ledger adr list` human table is
  width-aware; Created display drops sub-second nanos. JSON stays UTF-8.
  Host OEM/UTF-16 capture is not rewritten as a product byte fix.

- **Verify nextest argument safety (0322):** Quote-aware metachar
  scan so scoped nextest `-E 'test(…) + test(…)'` (and `-E "…"`)
  prepares as Direct argv. Unquoted pipes / parens / `shell: true`
  without `allow_shell_steps` still refuse. `tests --json` still
  omits pasteable `+` / `-E`.

- **Ledger reason and file attribution (0319):** New hook writes
  strip git trailers from stored `reason` (fallback to subject).
  Historical trailer-only reasons stay byte-identical and emit
  omit-empty `reason_kind` / `reasonKind` = `trailer`. File
  `ledger audit` exact includes transactions graph already
  attributes through `changed_files`. Search JSON stays a bare
  array. No re-sign, no new SQLite columns.

- **Review CI evidence range binding (0318):** `review --json`
  `ciEvidence` binds to the reviewed head OID (`boundHead`).
  Unbound `verify-history` rows move to omit-empty `historical`
  and can no longer make empty `HEAD..HEAD` look `ok`. Status
  is `ok` only with a target-bound item; otherwise `unverified`
  (changed files) or `unavailable`. New history writes include
  `head` only on a porcelain-clean worktree. schemaVersion stays
  1. GitHub checks count as bound only when the PR head SHA
  equals `boundHead`.

- **Security inventory vs changed (0317):** Unfiltered
  `security impact` is a declared Cedar inventory (`scope:
  inventory`, title `Security Policy Inventory`) instead of an
  “Impact Analysis” hit-list. `--changed` stays 0208 CleanDiff /
  path filter (`scope: changed`). Items carry
  `enforcement: "none"` and omit-empty `declaredAction`. CLI
  impact and boundaries emit `authorization: "declared"` plus
  `coverage` (`policies` = 0208-C count, `linkedEndpoints` =
  unique endpoint targets, `indexedEndpoints` = raw graph
  count, repo-general `limitation`). REST
  `GET /api/security/boundaries` stays `{meta, boundaries}`.
  schemaVersion stays 1 on impact; boundaries stay unwrapped +
  `pdp: false`.

- **Data-model inventory honesty (0316):** Rust extract uses
  persistence derive idents only (`FromRow` / `Queryable` /
  `Insertable`). Clap, thiserror-only, and `Table`/`Entity`
  name hits are no longer models. Default list/impact omit
  `is_test_path` (`--include-fixtures` restores). JSON always
  echoes `includeFixtures` / `fixturesOmitted`. Item
  `fieldImpact: "unsupported"` on non-empty `models[]` /
  `impacted[]`. Post-omit empty is not `No data models
  indexed` / `noIndexedData`. schemaVersion 1 and 0155
  dedupe stay. No MCP/API.

- **Endpoint inventory evidence (0315):** Default `endpoints`
  omits fixture/test-path and in-file `route_source=TEST` routes
  (`--include-fixtures` restores). JSON always echoes
  `includeFixtures` / `fixturesOmitted`. Additive item keys for
  registration/handler locations, unresolved-handler reason, Axum
  nest mount provenance, and `authSource: "inferred"`. Auth walk
  uses `.layer` / `.route_layer` argument identifiers only (comments
  no longer mark `/health` secured). Malformed auth/consumers emit
  `authParse`/`consumersParse` instead of silent null. `--changed`
  match keys and schemaVersion 1 stay.

- **Dead-code evidence (0314):** Score Function/Method only;
  missing graph/test rows no longer count as dead; default omit
  test/vendor paths. 0303 Kind and 0100 footer unchanged.

- **Hotspot budget units (0310):** `hotspots budget` compares persisted
  `hotspot_history.score` (0–1) to an explicit threshold (informational
  default 0.5; `[hotspots] budget_threshold`; CLI `--threshold`). Empty
  history is `NO_DATA`, not a vacuous pass against hardcoded `5.0`.
  `--fail` is the only exit-1 gate and requires an explicit threshold
  (`NOT_CONFIGURED` otherwise). JSON is a versionless object with
  `scoreUnit: "score"`; only `status == "OK"` is in-budget. List /
  session / trend / MCP / `/api/hotspots` stay without `scoreUnit`.

### Added

- **Hotspot provenance (0309):** CLI `hotspots --json`, session
  `hotspots`, and `hotspots trend --json` emit additive `provenance`
  (window, filter, `source: live`\|`trends`). Live list items and
  session files mark git-history-only paths with `presence:
  "historical"`. Trend summary labels `delta` as
  `deltaUnit: "displayScore"` (ln). MCP `hotspots` and
  `GET /api/hotspots` stay arrays. Session vs list windows stay
  different — compare `provenance` before comparing ranks.

- **History-walk budget (0308):** Cooperative `AnalysisBudget` (default
  45s via `[hotspots] history_budget_secs`, CLI `--timeout` on
  `hotspots` / `audit` / `review` at ship time; **0348** moved review
  `--timeout` to an overall emit budget; **0349** moved hotspots
  list/explain `--timeout` to overall emit), env `LEDGERFUL_HISTORY_BUDGET_SECS`).
  `0` disables the wall clock; Ctrl-C still stops the walk. Dirty
  `session` performs exactly one git history walk. Additive CLI
  `completeness` when a walk stops early (`schemaVersion` stays 1).
  MCP `hotspots` and `GET /api/hotspots` stay arrays.

## [0.2.13] - 2026-09-10

### Added

- **Agent review packet (0304):** `ledgerful review <range> --json`
  joins git + impact counts + bounded ledger search (`kind: review`).
  Conductor off unless `[review.conductor].root` is set.

- **`configure --json` / `--apply` (0302):** Non-interactive config catalog
  (`schemaVersion` 1, `kind: configure`) imported from the 0301
  `configChecklist` classifier. `--apply` mutates only the three
  `applyArg` tokens after HITL. Human path is a table (no Confirm).
  Cookie persist is catalog-emit only: `configure` (human and JSON)
  and `session --json` may write `cli-session.json` on gated/empty;
  human `session` does not; doctor still never writes.

- **Session `configChecklist[]` (0301):** `session --json` always includes
  an additive `configChecklist` array of applicable config gaps (coverage,
  services, OpenSLO, Cedar, policy, gate, SCIP, federate freshness).
  Inapplicable rows are omitted. Human `session` stays 10 lines.
  `session.next` is unchanged (no `config set`). schemaVersion 1 is
  unchanged. Skill HITL quotes gated/empty rows once per CLI session.
  `session --json` may write the 0300 `cli-session.json` cookie only when a
  gated/empty row exists; human `session` does not; doctor still never writes.

- **Session-once gated / empty notices (0300):** First `services` /
  `deploy impact` / `surfaces` / `observability coverage` emit in a
  CLI session prints the full enable/empty hint. Later emits collapse
  **human** to `Already shown this session.` JSON keeps `next` /
  `message` and adds `sessionNotices.<id> = "already_shown"`. Cookie
  is gitignored `.ledgerful/cli-session.json` (8h TTL;
  `LEDGERFUL_SESSION_ID` uses a separate file). schemaVersion 1 is
  unchanged. Doctor does not write the cookie. `session --json`
  may write it when `configChecklist` has gated/empty rows (0301);
  human `session` does not (0302).

### Fixed

- **Unix `update --binary` extract hygiene (0307):** Latest
  `.tar.gz` extract takes only `{stem}/ledgerful` (POSIX `/`),
  refuses a symlink or non-file at that path, and caps the
  extracted payload at 150 MiB. The 80 MiB download cap is
  unchanged. Extra archive members (`web/`, README, LICENSE) are
  not a failure.

- **Review packet parser hygiene (0306):** Conductor finding rows
  use exact status-cell matches after markdown unwrap. A closed
  token (`verified_fixed`, `agree — fold`, …) wins over a leftover
  `open` cell; description words like `disclosed` / `closed` do
  not. Omitted or slug `--id` no longer marks GitHub
  `unavailable`; a resolved conductor track skips GitHub even when
  `--id` parses as a PR number. Genuine numeric conductor misses
  stay silent when GitHub is enabled; an ambiguous track prefix
  stays `unavailable` and does not call GitHub. Check-run fetch
  requires `review.github.enabled` and `review.ci.github_checks`,
  and is skipped when conductor resolved or is unavailable (so
  `--id 0304` does not attach PR 304 checks).

- **Release `update --binary` (0290):** Non-engine installs fetch
  GitHub Latest archive (hash from the published `*.sha256` body).
  Doctor remediations no longer lead with `cargo install --path .`.
  Engine checkout may still cargo-install this tree.

- **Dead-code grouped Kind (0303):** Default table Kind is
  Unreachable / Untested / GitInactive (priority, not
  NoTestCoverage frequency). 0100 footer unchanged.

- **Installation docs honesty (0305):** Replaced present-tense
  legacy product name with pre-rename hook-gate marker wording
  in `docs/installation.md`.

- **Hotspots file `complexity` is max across symbols; C++ scores `body` (0299):**
  List/JSON `complexity` is `MAX(MAX(cognitive, cyclomatic))` on the
  current index (`project_symbols`; impact `symbols` only if the file
  is unindexed). C++ `function_definition` is scored on its `body`
  so an error-recovered node cannot swallow the rest of the file.
  `score = f_norm × c_norm` is unchanged. schemaVersion 1 is unchanged.

- **Search `--json` path `/`, mid-ident snippet trim, pretty emit (0298):**
  `results[].path` is slash-normalized on Windows. Snippets that end
  mid-identifier walk back (complete tokens stay). Envelope emit uses
  `output::json::emit` (pretty). schemaVersion 1 is unchanged.
  `--json-lines` stays compact NDJSON.

- **Default CLI hotspots omit vendored trees (0297):**
  `hotspots` / `hotspots --json` drop `deps_src` / `vendor` /
  `third_party` (and leading `target/`) before `max_freq`.
  `--include vendor` restores the `f×c` list. `--include tests`
  stays unfiltered. MCP / `/api/hotspots` stay unfiltered.
  schemaVersion 1 is unchanged.

- **Doctor SCIP hints only for languages in the tree (0296):**
  `doctor --json` emits `scip-*-missing` / `scip-*-available` /
  `scip-*-not-wired` only when that **product** language is
  present. Test fixtures and `vendor/` do not count. schemaVersion
  1 is unchanged.

- **Optional doctor findings are `sessionPriority: later` (0295):**
  Hygiene findings (`is_hygiene`: Warn+Optional, or Info any
  category) emit `sessionPriority: later` on observe and
  enforce so `now` means this session’s attention. 0225
  signing trio stays later-on-observe. `binary-behind-tree`
  and `hook-template-stale` stay `now`. The human signing
  trailer counts only the three 0225 codes. schemaVersion 1
  is unchanged.

- **`ci`/`services` inventory is `list` (alias `diff`); `gate mode` show says warn/block (0294):**
  Clap documented name for the indexed CI-gate and service-topology
  catalogs is `list`; `diff` stays a visible alias. `services` about
  no longer claims “boundary changes”. `ledgerful gate mode` (show)
  still prints `Gate mode: <enum>` then a second line: observe warns
  / enforce blocks and how to set. JSON envelopes are unchanged.

- **Default `hotspots` omit markdown; `--include docs` is a frequency lane (0293):**
  CLI `hotspots` / `hotspots --json` drop `.md` from the candidate map
  before `max_freq` / `max_comp` (same reason as 0222 tests).
  `--include docs` lists markdown ranked by frequency (`score` =
  `f_norm`, `complexity` 0). `--include tests` stays unfiltered `f×c`.
  `--include docs --snapshot` is refused. schemaVersion 1 is unchanged.

- **Synthesized idle `policy check` is not a merge-gate pass (0292):**
  `ledgerful policy check` with no `policy.toml` and an idle evaluation
  target prints `IDLE (synthesized; not a merge gate)` instead of green
  `PASSED`. JSON `passed` stays true (no violations); additive `idle:
  true` is omitted when false. schemaVersion 1 is unchanged.

- **Session dirt omits watch-ignored harness junctions (0291):**
  `ledgerful session --json` `git.dirtyPaths` / `dirtyCount` now apply
  `watch.ignore_patterns` the same way change-context does. `.claude` /
  `.agents` skill junctions are not product dirt; untracked or modified
  `src/**` still counts. schemaVersion 1 is unchanged.

- **Root `--help` omits gated/empty surfaces (0289):**
  `ledgerful --help` no longer lists `services`, `deploy`, or
  `observability` as Daily 5 peers. They stay callable. After_help
  `Gated or empty:` points at `ledgerful surfaces`. Surfaces JSON
  (schemaVersion 1) is unchanged.

- **`verify --dry-run` omitted `--scope` is pre-push fast (0288):**
  `ledgerful verify --dry-run` without `--scope` prints the fast plan
  (`scope: fast`; fmt+clippy on a clean tree). Executed `verify` without
  flags stays **full**. `--scope full --dry-run` keeps
  `scope: full (pre-push uses --scope fast)`. Fully-clean auto-policy
  dry-run skips `OutcomePredictor`. `--json --dry-run` stays refused;
  schemaVersion 1 unchanged.

- **`related_tickets` store ticket ids (0287):** new hook-bound commits write
  ticket ids (conductor slug `####-…` or explicit LLM/TUI related) into
  `related_tickets`, not staged file paths. Files stay on snapshot /
  `changed_files`. Historical signed rows are unchanged. Search `--json`
  stays a bare array (0213); the `related_tickets` key is frozen.

- **Hotspot score vs displayScore (0286):** `session --json` `hotspots.files[]`
  keeps `score` as 0–1 and adds named `displayScore` (ln). Human `hotspots` /
  `hotspots trend` / `audit` TOP HOTSPOTS / `impact --summary` label the ln
  value **Display** / `display:`, not a bare Score. No `scoreUnit`. schemaVersion
  1 unchanged.

- **Optional embed miss is fail-fast (0285):** `doctor --json` no longer
  retries a down embedding URL or prints `ERROR ledgerful::embed::client`
  (Windows TCP 10060). Finding `embed-unreachable` stays optional warn;
  `readyForPublish` and schemaVersion 1 are unchanged. Verify prediction
  skips a TCP-closed embed endpoint (`embedding_url`, not completions
  `base_url`) and does not use a 6s ureq budget.

- **Prospective `--paths` public-API presence (0284):**
  `change-context` / `impact` / `scan --impact` `--paths` no longer treat
  public types in a seeded file as `Public symbol modified` (30×N → HIGH).
  Prospective `riskReasons` use `Public API present (prospective):` at
  weight 0. Working-tree verbs and weights are unchanged. JSON keys and
  `schemaVersion` are unchanged. `--paths` still does not rewrite
  `latest-impact.json`.

- **Audit TOP CHURNED FILES ranks files (0283):** `ledgerful audit` human
  table and `--json` `churn[]` list unique file paths. ` (+N more)` labels
  collapse; directories expand from `changed_files` or are dropped; track
  slugs are omitted. `count` is distinct LOCAL TXs. JSON keys and the
  envelope (no `schemaVersion`) are unchanged. Human count word is
  `entries` (velocity `Total Commits:` stays).

- **Top-level `status` alias honesty (0282):** `ledgerful status` stays the
  pending/drift slice of `ledger status` (`--json` / `--compact` only).
  `--help` `after_help` names the ledger-only flags and points at
  `ledgerful ledger status`. Compact and JSON payloads are unchanged.

- **Empty `ledger stack` next-action (0281):** `ledgerful ledger stack` stays
  valid when SQLite has no rules. Human names `ledgerful ledger register rule`
  / `ledgerful ledger register validator`, identifies a SQLite commit-path
  inspect (not verify auto-policy, not `.ledgerful/rules.toml`, not `policy
  check`), and does not invent a mapping CLI. `--json` is a new
  `kind: ledgerStack` schemaVersion-1 object (`empty` + `next`).
  `enforcement_enabled` defaults off; validators still run at commit.

- **Security boundaries operator view (0280):** `ledgerful security boundaries`
  lists Cedar `@id` → indexed route (not `Policy: permit N` + URN dump).
  Populated human states this is not a live PDP and daemon auth is Bearer.
  Cross-method `/session` false-hits are dropped; nest-relative vs `/api`
  pairs keep the `/api` spelling. `--verbose` shows the URN table and
  shadows global logging `--verbose` on this subcommand. `--json` adds
  `pdp: false` (no schemaVersion). No invented principals.

- **Bare `tests` usage error (0278):** `ledgerful tests` without `--entity` or a
  positional entity refuses with exit 2 and empty stdout. Human picker lists
  mapped product files (not vendor sqlite by symbol count). `--json` without
  an entity is not a human dump. `--help` shows optional `[ENTITY]`.

- **In-file unit tests map (0279):** `#[test]` / `#[tokio::test]` / `#[rstest]`
  functions in product files write `SAME_FILE` `test_mapping` rows so
  `ledgerful tests <file>` is Mapped and verify-fast stems those tests by
  function name. Structural only — not LCOV. Vendor / `tests.rs` barrels stay
  unmapped.

### Changed

- **`Semgrep SAST` is a required merge check:** `main` branch protection
  now includes the Security workflow job alongside fmt/clippy/test×2/deny.
  Line-adjacent `// nosemgrep: <rule-id>` remains the false-positive path.
  `Secret scan` stays advisory. No Cargo bump.

- **Packaging templates pin published v0.2.12:** Homebrew formula and
  Scoop manifest templates match GitHub Latest with published sidecar sha256
  hashes. Live tap/bucket remotes already auto-bumped on the release; this
  syncs in-engine templates. No Cargo bump.

- **Engine dogfood v0.2.12:** Workflow A `ledgerful-version` + Linux gnu
  sidecar checksum track published **v0.2.12**. Action `uses:` SHA
  follow-up is 0277 (this track). No Cargo bump.

- **Winget live at 0.2.12 + dogfood uses: SHA (0277):** Community index is
  **0.2.12**; microsoft/winget-pkgs #430322 merged. Installation and
  package-distribution present-tense floors. Both dogfood workflows `uses:`
  and header comments pin Action #15 squash
  `678e00b9360e889d30215f344b21ef808d5109a8`. Version/checksum already
  **v0.2.12** from #294. No Cargo bump.

## [0.2.12] - 2026-09-06

### Fixed

- **Windows deadlock generator (0273):** `test_large_output_does_not_deadlock`
  Windows arm writes ≥256 KiB in one shot (`[Console]::Out.Write` + `Flush`)
  instead of a 20k-item `ForEach-Object` loop. Truncation/cap asserts and
  10s timeout unchanged. No Cargo bump.

- **Scan auto-graph storage reuse (0259):** Observability auto-graph opens
  write storage once (skip if `ledger.db` missing) and silent impact reuses
  that handle. 0180 gitScan and 0189 `Run` unchanged. No Cargo bump.

- **KG seed bind (0258):** Reachability seeds and file_path lookups use
  `run_script_with_params` (`$seeds` / `$fp`); no JSON-in-script interpolation.
  Hop depth unchanged. No Cozo crate bump.

- **Ask truncate serialize budget (0256):** `ImpactPacket::truncate_for_context`
  compact-serializes the full packet at most twice per call (once when already
  under budget). Serialize failure is over-budget + warn, not a silent skip.
  Packet `schemaVersion` stays `"v1"`. No Cargo bump.

- **HNSW overfetch pin (0255):** First-pass candidate cap stays
  `max(k*10, 50)`; retry is two-arm 200/500. `query_scoped` still
  skips the second fetch when `foreign == 0`. Ranking (`:order +dist`,
  HNSW L2 m:16 ef_construction:100) unchanged. No TOML overfetch key.
  No Cargo bump.

### Changed

- **PR-path rustc pin (0272):** PR-path CI uses exact `toolchain: 1.98.1`
  instead of floating `stable` (`ci.yml` fmt/clippy/test/test-slow/deny/
  coverage/mutation, `windows-path-tests.yml`, `security.yml` cargo-audit
  and cargo-deny). `release.yml` stays `stable`. No `rust-toolchain.toml`.
  Bump is a manual PR, not Dependabot. fmt/clippy jobs pass `components:
  rustfmt` / `clippy` because dtolnay installs `--profile minimal`.
  No Cargo bump.

- **Test profile debuginfo (0275):** `[profile.test] debug = "line-tables-only"`
  (named form; not integer `1` / `"limited"`). `[profile.mutants]` still
  inherits test then sets `debug = 0`. No Cargo bump.

- **PR CI graph shrink (0271):** Drop the `ai-reviewed` gate workflow.
  PR matrices are Ubuntu fmt and Ubuntu+Windows clippy/test (no macOS).
  Single `deny` job (`cargo deny check`); `audit` job removed. Windows
  `test` skips `--doc`. `test-slow` needs `clippy` only. `gh pr merge
  --auto` is forbidden until Codex is clean of findings above low. No
  Cargo bump.

- **Hook commit-msg extract (0270):** `execute_hook_commit_msg` is split
  into `hook_commit_msg/{execute,gc,staged,sot,intent,record}.rs`. Never-gate
  runs before GC. `GcOutcome` distinguishes proceed vs amend/orphan early
  Ok. Abort `eprintln` remains the only success-path-quiet stderr. Compact
  status is not a TX id (0200-A2). No Cargo bump.

- **Library eprintln to tracing (0267):** `try_auto_index` INFO banners use
  `warn!(target: "cli_summary")` (not `info!`, which would land on stdout
  and pollute `--json`). Call-graph builder edge-cap is unstyled
  `tracing::warn!` (0181 colour does not apply inside the pool).
  `print_staleness_warning` stays the command-layer stderr helper so
  `[STALE]` remains on stderr in human mode. Doctor finding codes (0133)
  unchanged. No Cargo bump.

- **GitError typed sources (0266):** `src/git` production modules no longer
  use anyhow. `MetadataError` is replaced with named `GitError` variants
  (`ProcessPolicy`, numstat spawn/fail/parse, gix status/head/history).
  `git_command` / ProcessPolicy spawn path (0235) is unchanged. No Cargo
  bump.

- **Ledger graph extract (0269):** `commands/ledger_graph.rs` is a barrel
  (`ledger_graph/{query,assemble,print}.rs`). Public path stays
  `LedgerGraphArgs` / `execute_ledger_graph`. JSON `{exact, derived,
  heuristic}` has no `schemaVersion`. Cap stays 150 / depth 2. No Cargo bump.

- **Ledger status extract (0268):** `execute_ledger_status` orchestrates
  JSON, `--entity`, compact, and git-human seams in
  `commands/ledger/reporting.rs` (single file). Shared prelude keeps
  `detect_lifecycle_signals`. `--json` wins over `--compact`. Entity
  skips git freshness, sidecars, and `apply_exit_code`. Compact grammar
  and `schemaVersion` 1 / `workRoot` / `stateDir` frozen. No Cargo bump.

- **Ledger re-sign extract (0265):** `commands/ledger_re_sign.rs` is a barrel
  (`ledger_re_sign/{mod,preview,backup,mutate,tests}.rs`). Public path stays
  `commands::ledger_re_sign`. Dry-run still does not create keys. `--yes`,
  WAL backup, and LOCAL-only CAS chain rewrite unchanged. No Cargo bump.

- **Ledger named re-exports (0262):** `src/ledger/mod.rs` replaces glob
  `pub use foo::*` with named lists. `load_checkpoint_head` stays
  `#[cfg(feature = "export")]`. `public_export` `#[cfg(test)]` helpers are
  not crate-root re-exports. Crypto stays on the crate root. No TX
  lifecycle change. No Cargo bump.

- **CLI pretty JSON emit (0261):** Named audit commands pretty-write
  through `output::json` (`emit` stdout trailing newline, `emit_to`
  `--out` no extra newline). Helper does not inject `schemaVersion`.
  MCP envelope / 0213 ledger search / human printers unchanged. No
  Cargo bump.

- **Extractor symbol clone budget (0260):** Call-graph / routes / data-models
  borrow per-file symbol slices instead of cloning the map `Vec`. Identity
  tests unchanged. No Cargo bump.

- **Impact file-id map budget (0257):** Non-empty impact loads
  `project_files` ids only for changed paths (`IN` + not DELETED),
  chunked at 400. Empty path list skips `prepare`. 0147 empty-tree
  still returns before the map. `old_path` is not IN-listed. 0221
  in-memory impact still no `latest-impact.json` rewrite. No Cargo bump.

- **Index extract content cache (0254):** WorkerPool parse captures
  `Arc<str>` once for hash + bindings; extractors reuse a run-scoped
  path-keyed cache (disk fallback on miss). `WorkerPool::new(0)` caps
  at 4 threads. 0189 `AlreadyRan` and native edge identity unchanged.
  No Cargo bump.

- **Init command split (0264):** `commands/init.rs` is a barrel
  (`init/{execute,hooks,print,tests}.rs`). Public path stays
  `execute_init`. Hook names and 0206 dual-brand install unchanged.
  `hook_template.rs` not edited. No Cargo bump.

- **Release pins split (0263):** `commands/release/pins.rs` is a barrel
  (`pins/{types,parse,classify,fetch,emit,tests}.rs`). `execute_release_pins`
  stays in `release/mod.rs`. Latest still `tag_name` + archive
  `assets[].digest` (never `target_commitish` alone). JSON `kind: releasePins`
  / `schemaVersion` 1 frozen. No Cargo bump.

- **Verify execute extract (0251):** `execute_verify` lives in
  `commands/verify/execute.rs`; `mod.rs` is the barrel. Shared test
  fixtures in `verify/test_support.rs`. `VERIFY_JSON_SCHEMA_VERSION`
  stays 1. No Cargo bump.

- **Human output split (0252):** `output/human.rs` is a barrel
  (`human/{doctor,scan,impact,hotspots,dead_code,verify,tests}.rs`).
  `print_verify_plan` stays `pub`. `print_doctor_report_to` stays
  `pub(crate)`. 0226 trailers and 0227 impact lead unchanged. No Cargo bump.

- **Layout helpers home (0253):** `get_layout*` / `resolve_state_dir*` /
  `get_repo_root` live in `state/layout.rs`. `commands::helpers` re-exports
  them. `load_ledger_config` stays in helpers. Impact, ledger, and bridge
  no longer import `commands::helpers`. No `human.rs` edits. No Cargo bump.

- **CLI hotspots split (0250):** `commands/hotspots.rs` is a barrel
  (`hotspots/{list,trend,explain,budget,tests}.rs`). CLI entry is
  `execute_hotspots`. Pre-existing `pub` `compute_hotspot_explanation`
  stays re-exported for `tests/integration/cli_hotspots_explain.rs`.
  JSON `score` stays 0–1; 0243 couplings honesty unchanged. Scoring
  engine `impact/hotspots.rs` not edited. No Cargo bump.

- **Hook repair split (0248):** `commands/hook_repair.rs` is a barrel
  (`hook_repair/{detect,resolve,rewrite,doctor,tests}.rs`). Rewrite+apply
  share `rewrite.rs`. `LEGACY_BINARY` stays `concat!("change","guard")`.
  No `.git/hooks` in the diff. No Cargo bump.

- **Scan command split (0249):** `commands/scan.rs` is a barrel
  (`scan/{validate,git,execute,tests}.rs`). Bare `scan --json` still
  `schemaVersion` 1 / `kind: gitScan`. `--mode` still requires `--impact`.
  Git rev-parse/diff still use `--end-of-options`. No Cargo bump.

- **CLI matcher split (0246):** `cli/args/meta.rs` matchers live in
  `meta/{machine,names,flags}.rs` (`is_machine_output`, command-name/
  `argv_shape`, `present_flag_names`). No new `_ =>` on `Commands`.
  Machine-output selection unchanged. No Cargo bump.

- **Index modes split (0247):** `execute_check_mode` and
  `execute_export_docs_mode` live in `commands/index/modes/{check,export_docs}.rs`;
  `execute_index` stays the dispatcher. `--analyze-graph` still passes
  `SqliteExtractPolicy::AlreadyRan`. Check JSON `kind` remains `indexCheck`.
  No Cargo bump.

- **MCP tools handler split (0245):** `commands/mcp/tools.rs` is a dispatch
  barrel (`tools/mod.rs`) with spawn, envelope, handlers, and tests in
  siblings. 0190 `{content, isError?}` envelope unchanged; INVENTORY names
  unchanged. No Cargo bump.

- **Engine CI frontend pin (0241):** required `ci.yml`/`smoke.yml`
  `web-build` stays on `4a1df7e2` / Node 22 with an explicit
  shipped-vs-tested comment. Ubuntu `npm run build` of frontend
  `71d2d2db` + Node 24 failed (~36s, not timeout; `npm ci` passed).
  `release.yml` still resolves frontend `main` dynamically on Windows.
  No Cargo bump.

### Added

- **Impact docs-mode lead (0227):** `scan --impact --mode docs` (ValueEnum;
  requires `--impact`) plus strict auto-detect when every dirty/`--paths`
  file is documentation-shaped. Human leads with **Actionable (≤5)**;
  JSON adds sorted `actionableLead` (cap 5) and a `glossary` for
  `no_source_seeds` / `mapped=0`. Full coupling list remains. Does not
  rewrite `latest-impact.json`. Does not change temporal weights.
  `--full` expands remaining couplings. No Cargo bump.

- **Doctor standing-warning ack / `--fix` (0226):** `[doctor] acknowledged_codes`
  (sorted) suppresses human bodies for observe-signing findings; JSON keeps
  the codes with `acknowledged: true`. `doctor --fix --yes` pins
  `intent.trusted_public_keys` only (never `ledger re-sign --all`);
  `sig-version --yes` refuses `re-sign first` when LOCAL v1 remain.
  `hook-template-stale` is Warn/Gate (visible on default human; `warnAction`
  +1). `--fix` conflicts with `--apply-hook-refresh`. No Cargo bump.

- **Session briefing (0224):** `ledgerful session --json` is a schemaVersion-1
  `kind: session` facade (git, ledger pending/`collisions[]`, doctor counts,
  budgeted change-context with `max_files=5`, bounded non-test hotspots,
  `impactCache` vs live HEAD). Human default is a 10-line summary that is
  **not** JSON. Does not rewrite `latest-impact.json`. CLI-only (no MCP tool).
  Daily 5 argv unchanged. No Cargo bump.

- **Pending entity collision (0223):** `ledger start` refuses with greppable
  `[Ledgerful] Collision: pending tx {id} owns {entity}` (exit 2, would-block)
  when a PENDING entity overlaps the new `--entity` or any current dirty path.
  Overlap is slash-normalized, trailing-`/` trimmed, case-insensitive,
  component-boundary prefix (`crates/foo` does not match `crates/foo-bar`);
  slug entities exact-match only. Owner self-collision is intended.
  `ledger start --force` starts anyway — not the same as `ledger commit
  --force` (verification gate). No `collisions[]` on `ledger status --json`
  v1 (0224 `session --json`). No Cargo bump.

### Changed

- **JSON / unwrap_or_default honesty (0243):** Corrupt `verify-history.json` is
  not overwritten with `[]` plus a new row; parse failure warns and skips the
  history write. `ledger audit` human does not print "No history yet." when the
  file exists but is unreadable (`ciTrendCorrupt` on `--json`, omitted when
  false). MCP `ledger_status` pending/unaudited load failures keep existing
  inner keys and add `degraded` plus sorted `warnings` without setting envelope
  `isError`. MCP `change_context`/`hotspots` config load and hotspot calc
  failures use `error_response`; `json_response` serialize failure does too.
  CLI `hotspots explain` no longer treats coupling failures as a trusted zero
  count. No Cargo bump.

- **Operator pre-push honesty and TempEnv unit tests (0244):** Fleet/hooks
  docs: a local pre-push that runs `scripts/check-coordination-paths.mjs`
  must not `exit 0` before `# ledgerful-ledger-gate` /
  `# ledgerful-verify-gate`; `doctor --apply-hook-refresh` still refreshes
  marker-bounded product blocks only. Product template regression
  `hook_template_pre_push_has_no_early_exit_zero` assembles ledger then
  verify. Remaining unit-test `set_var` in `git/commit.rs`,
  `ask/backend.rs`, and `local_model/client/tests.rs` uses the existing
  `include!` TempEnv RAII (`#[serial(env)]`). Does not commit
  `.git/hooks`. No Cargo bump.

- **Semgrep digest pin and required-check honesty (0237):** Engine
  `security.yml` Semgrep job uses job-level `container.image`
  `semgrep/semgrep:1.168.0@sha256:59fbed6127ea7c5dde3ba6a85142733bb20ea9aaa36120c953904f1539aaf66e`
  (copied from ledgerful-frontend; Docker inspect not used). Gitleaks
  digest pin unchanged. Protocol Enforcement lists the seven live
  protection contexts; Security workflow jobs are not merge gates unless
  protection is updated. Does not edit `ci.yml` (0241). No Cargo bump.

- **Doctor observe sessionPriority (0225):** On observe +
  `intent.require_signing=false`, `PHANTOM_PROMOTED_WITHOUT_VERIFY`,
  `sig-pin`, and `sig-version` emit additive `sessionPriority: later` on
  `doctor --json`. Human default omits those bodies and prints
  `{n} signing finding(s) deferred (observe) — run doctor --full` (not the
  0174 hygiene trailer). Enforce or `require_signing` keeps `now`.
  `binary-behind-tree` stays `now`. Sidecar / `topFindings` omit the
  field. `warnAction` and `is_action_critical` unchanged. No Cargo bump.

- **CLI hotspots default excludes tests/examples (0222):** `ledgerful hotspots`
  (human + `--json`) ranks production code by dropping test/example/bench
  paths inside `calculate_hotspots` before max_freq/max_comp. `--include
  tests` restores the previous unfiltered list. Dashboard `/api/hotspots`
  and MCP `hotspots` stay unfiltered. JSON `score` is the 0–1 agent unit;
  `displayScore` is the human ln display. No `scoreUnit` field. No Cargo
  bump.

- **Winget present-tense honesty (0219):** Installation and
  package-distribution floors no longer claim an older community index
  matches GitHub Latest. Superseded by 0220 (live at 0.2.11; #423248
  merged 2026-08-26). No packaging rewrite; no Cargo bump.

- **Engine dogfood v0.2.11 + Action `#13` SHA (0218 / 0198-B):** Workflow A
  `ledgerful-version` + Linux gnu sidecar checksum track published
  **v0.2.11** (`5c26c34…`). Both Workflow A and B `uses:` pin
  `Ryan-AI-Studios/ledgerful-action@2142ced7092a9b3e41cb842255272df979ed4b87`
  (Action PR #13 squash). Workflow B remains report-only (no version/checksum).
  No Cargo bump.

- **Packaging templates pin published v0.2.11 (0218):** Homebrew formula and
  Scoop manifest templates match GitHub Latest with published sidecar sha256
  hashes. Live tap/bucket remotes already auto-bumped on the release; this
  syncs in-engine templates. No Cargo bump.

### Fixed

- **Loopback CORS headers and exchange Origin (0239):** `local_cors()` allows
  GET/POST/OPTIONS and `Authorization`/`Content-Type`/`Accept`. `POST
  /api/session/exchange` returns 403 when `Origin` is present and not
  loopback; missing Origin is unchanged. No `allow_origin(Any)`. No Cargo
  bump.

- **Windows DACL on ledger `private.key` (0238):** After each production
  write or successful `private.pem` → `private.key` rename, apply the
  token-file Windows user-only ACL (`icacls /inheritance:r /grant:r` with
  `{USERNAME}:(R,W)` as one argv element). Failure warns and keeps the
  file. Unix `0o600` unchanged. `public.pem` is not DACLed. No Cargo bump.

- **Production unwrap elimination (0236):** Named panic-prone sites in Cozo
  topology puts, verify predictor packet access, search stream indexer /
  code tokenizer, incremental watch rows, and Rust route AST extraction now
  use `?`, degrade, or skip-with-warn. Unknown `SymbolKind` values are
  skipped with a warning instead of defaulting to `Function`. No Cargo bump.

- **Internal git spawn fail-closed (0235):** Production git subprocesses go
  through `git_command` / `git_command_with_policy`, which return `Err` on
  process-policy deny (`verify.denied_commands`) instead of warning and still
  returning a `Command`. Scan hyphen-ref refuse and `--end-of-options` are
  unchanged. No Cargo bump.

- **Verify predictor snapshot history cap (0233):** `verify` predict loads at
  most 64 recent `snapshots` rows (`PREDICTOR_SNAPSHOT_HISTORY_CAP`) via
  `get_recent_packets`. When history is truncated, warns
  `packet history truncated to {N} of {M} snapshots`. Scoring formula
  unchanged. `get_all_packets` stays unbounded. No Cargo bump.

- **Doctor metadata-first content-hash budget (0232):** Age-fresh Daily 5
  `doctor` skips blake3 when stored `file_size`+`mtime_ns` match live
  metadata, and does not hash unindexed discovered files. `index --check`
  and `try_auto_index` keep full blake3. Residual: identical size+mtime
  with different bytes (`cp -p`) is a documented non-firing case.
  Finding codes unchanged. No Cargo bump.

- **Blast seed resolve prepare-once (0234):** `resolve_seeds` prepares the
  qualified_name and file+name SQLite statements once per call (exactly two
  `prepare`s), then reuses them per changed symbol. Seed identity, matching
  order, hop SQL, and blast depth/confidence freeze (0106/0117) are
  unchanged. No Cargo bump.

- **LLM / SCIP / Cozo honesty (0231):** Listening-but-slow completion is
  `completion-not-ready` (not unreachable). Ureq failures are labeled
  **transport** via `ErrorKind` (not OS English). rust-analyzer is resolved
  via `rustup which` with a process-wide `PathBuf` cache after `--version`.
  0-dim `snippet_embedding` is recreated via `::remove`. Failed ping is
  classified without a second 2s TCP; doctor completion text goes through
  `sanitize_cause`; 503 retry sleep is capped to the remaining doctor 2s
  budget (`ask` timeout unchanged). No Cargo bump.

### Docs

- **SECURITY encoding and LICENSE Exception URL (0240):** SECURITY.md
  mojibake sequences replaced (em dash, arrow); AEAD named
  **XChaCha20-Poly1305** to match `src/sync/crypto.rs`. Protocol AEAD
  name updated. LICENSE Required Notice includes
  `https://www.ledgerful.dev/COMMERCIAL-EXCEPTION.md`. Frontend LICENSE
  byte-identical. No Cargo bump.

- **Winget live at 0.2.11 (0220):** Community index is **0.2.11**;
  microsoft/winget-pkgs #423248 merged 2026-08-26. Installation,
  package-distribution, and Unreleased copy drop the OPEN / older-index
  lag claim. `WINGET_TOKEN` is set; subsequent tags bump via
  winget-releaser. Community search can lag a merge by minutes–hours. No
  Cargo bump.

- **AI-only agent skill (0221):** Tracked `docs/Ledgerful/skill.md` is a short
  Daily 5 procedure for agents (not a human tutorial). Collision skip;
  `change-context` does not rewrite `latest-impact.json`. SCIP honesty tokens
  kept. No CLI change.

## [0.2.11] - 2026-08-24

### Added

- **Release pin currency (0201):** `ledgerful release pins` (bare `release`
  defaults to pins) diffs GitHub Latest tag + archive digests against in-tree
  packaging templates, live Homebrew tap / Scoop bucket remotes, and npm
  `ledgerfulEngineTag`. Three-state `match` / `drift` / `unverified`
  (exit 0 / 1 / 2). `--json` on the parent (`release --json` and
  `release pins --json`). Web launch-facts is advisory only. No Cargo bump.

- **Doctor GitHub Latest (0205):** Engine `doctor` distinguishes PATH vs this
  worktree vs published GitHub Latest (`environment.githubLatest`). New findings
  `binary-behind-latest` (warn/tools) and `binary-ahead-of-latest` (info/tools).
  Latest SHA is peeled from `GET /commits/{tag}` — never `target_commitish`.
  Consumer repos skip with zero HTTP. Sidecar schema unchanged. No Cargo bump.

### Changed

- **Thursday release-cut cadence (0218):** `release-cut.yml` schedule is
  Thursdays `17 10 * * 4` `America/New_York` (was weekdays `1-5`). Empty
  `[Unreleased]` still skips; open `release-cut` PR still guards; Unreleased
  batch is unbounded (no track-count cap; five-**file** prepare stays). Gate B
  `release-state.yml` remains weekday. No Cargo bump.

- **JSON list envelope (0207):** Populated `--json` lists are a schemaVersion-1
  object with a command-specific collection (`results` / `impacted` /
  `files` / `models` / `gates` / `mappings`) and `resultCount`. Empty helper
  arms keep `emptyReason`/`message`; populated omits those keys. `hotspots
  --json` (list and `--semantic`) echoes `limit`. `index --check --json` is a
  camelCase CLI DTO (`kind: "indexCheck"`, `totalFiles` / `staleFiles`); enum
  **values** stay PascalCase (`FreshPopulated`). MCP `endpoints_changed` rides
  the CLI envelope; MCP `hotspots` stays an in-process array. No `--json-raw`.
  No Cargo bump.

- **Engine dogfood Action+engine pin (0198):** Workflow A pins
  `ledgerful-action@bacf400797142884c46e97c6ce755b7ef7433a53` (Action PR #11
  merge SHA) with engine **v0.2.10** and the published Linux gnu sidecar
  checksum. Workflow B uses the same action SHA, report-only (no version /
  checksum). No Cargo bump.

- **Packaging templates + winget pin language (0199):** Homebrew
  formula and Scoop manifest templates pin published **v0.2.10** with
  sidecar sha256 hashes. Installation and package-distribution
  present-tense language floors winget at community-index **0.2.10**
  matching GitHub Latest (PR #421115). Leftover open 0.2.8/#415913 and
  0.2.9/#416853 PRs are skipped/WDSI, not current lag of Latest. 0164
  dual-glob install path unchanged. No Cargo bump.

### Breaking

- **List `--json` is no longer a top-level array.** Whole-stdout parsers
  that `JSON.parse` / `ConvertFrom-Json` a bare array must read the
  collection field instead (`results`, `files`, `models`, `gates`,
  `impacted`). `index --check --json` field names are camelCase
  (`totalFiles`, not `total_files`).

### Fixed

- **Doctor mixed ahead names the worktree, not PATH (0217):** When
  `githubLatest.status=mixed` (PATH behind Latest and worktree version >
  Latest), `binary-ahead-of-latest` interpolates the cargo-tip worktree
  version/SHA — not the already-behind PATH binary. Running-ahead
  (`status=ahead`) message/remediation stay byte-stable. No new finding
  code; schemaVersion stays 1. No Cargo bump.

- **CHANGELOG / docs / packaging-template diffs no longer inflate default change-context/impact risk (0202):**
  Keep-a-Changelog co-evolution and directory-prefix temporal pairs
  (packaging parent-child, `docs` as Code) no longer push default
  `pathMode=code` risk to High. `--include-governance` restores the
  pre-0202 CHANGELOG wall. `CHANGELOG.md` remains Contract (class
  counts / p1-when-changed). No Cargo bump.

- **Verify `--scope fast` cheap on docs/packaging/CHANGELOG (0203):**
  Dirty docs, packaging templates, CHANGELOG, and bump-manifests scripts
  no longer MappingRefuse or surprise-run workspace nextest. Classifier
  uses live git paths; packaging injects scoped `bump_manifests`. Human
  `verify --dry-run` names `scope` on the first line (`scope: full
  (pre-push uses --scope fast)` or `scope: fast`). Default executed
  `verify` stays `--scope full`. No Cargo bump.

- **Ledger search omits ROLLBACK by default (0213):** `ledger search` /
  `ledger history` hide `entry_type = ROLLBACK` unless `--include-rollback`
  (then non-rollback ranks first, then BM25, then recency). Human output
  reports omitted matches; `--json` stays a bare array. No FTS rewrite.
  No Cargo bump.

- **Ask empty-tree honesty (0211):** On a live-clean working tree
  (watch-filtered git status empty), `ask` ignores a cached dirty SQLite
  `ImpactPacket` and tells the model `No pending changes found`. Git
  discovery errors still fall through to the snapshot. Does not flip
  `auto_scan_default` or change classifier intent. No Cargo bump.

- **Ledger cwd/root honesty + `~` warnings (0200):** `ledger status --json`
  names `workRoot` and `stateDir` (schemaVersion stays 1). Compact is
  `Ledger [<workRoot>]: N pending, M unaudited drift.` Top-level
  `status --compact` works. Global `-C` / `--directory` binds another
  worktree (last-wins; empty no-op; missing/non-dir fail-closed). Start /
  atomic / commit print `@ {workRoot}`. Default rollup root `~` expands
  (`~/` and `~\` too); unresolved roots land in `warnings[]` on posture
  **and** timings collectors. Does not retarget default roots, wrap status
  JSON, or alias `LEDGERFUL_STATE_DIR`.

- **Dual-brand hook de-dup / init alias (0206):** `update --repair-hooks`
  removes leftover `# changeguard-*-gate` blocks when a current sibling
  exists, including intent and post-commit. `init` treats those legacy
  markers as already installed and does not append a second pair.
  Same-brand duplicate current markers collapse (keep later). Doctor
  `legacy-hooks` also fires on N>1 current same-suffix markers. Does not
  rewrite husky/lefthook; `--no-verify` is not the fix.

- **Config schema required/source_kind + diff OS/git noise (0216):**
  Empty `.env.example` `KEY=` is not required. `config schema` Source /
  `sourceKind` round-trips `DOTENV_EXAMPLE` / `dotenvExample` (unknown
  source_kind fails closed). `config diff` ignores OS/git process env
  (`APPDATA`, `COLUMNS`, `GIT_BINARY` / `GIT_EXEC_PATH` /
  `GIT_SSH_COMMAND`, `XDG_CONFIG_HOME`). Inline
  `#[cfg(test)]` module env literals are not production missing
  declarations. Real undeclared product keys (`GEMINI_FAST_MODEL`) stay
  missing. No JSON wrap; 21-key `.env.example` set frozen.

- **Observability empty taxonomy vs analyze-graph lie (0215):** On a
  populated graph with no repo-root OpenSLO YAML, `observability diff`
  and `observability coverage --json` report `noMatches` (add
  `observability/` then `index --analyze-graph`) instead of
  `noIndexedData` / “No observability data found. Run `index
  --analyze-graph` to populate.” Disk-present uningested YAML still
  points at analyze-graph without an add-YAML lie. Indexed + clean
  tree stays CleanDiff. Filter-only (0146); no JSON wrap; no product
  OpenSLO pack.

- **Empty-tree `policy check` scare + `ci diff` inventory (0214):** On a
  clean working tree with no pending transactions (or `--pr` with an empty
  change set), `verification_must_pass` with no bound verification run is a
  note, not a violation. Unbound runs still never satisfy the rule; a bound
  fail still violates even when idle. `ci diff` (alias `ci list`) is an
  indexed CI-gate inventory, not a working-tree workflow diff. JSON array
  shape unchanged. No Cargo bump.

- **Doctor header vs Index Health + gemini CLI vs Cloud Ask (0209):** Human
  header “warning(s)” now counts action-critical warns (what Index Health
  expands), with ` · {n} optional` when optional warns exist. JSON
  `summary.warn` stays the all-severity total; additive `warnAction` /
  `warnOptional` (schemaVersion stays 1). Tools table labels `gemini` /
  `gemini-cli` as `gemini CLI` and qualifies NotFound as optional CLI, not
  the Cloud Ask backend. Hygiene trailer names optional warns when present.
  Does not require Gemini CLI install.

- **Doctor `Environment: Wsl` inside Docker Desktop containers (0204):**
  `ledgerful doctor` no longer labels a Linux container as `Wsl` when the
  kernel string is `*-microsoft-standard-WSL2`. Container markers
  (`/.dockerenv`, `/run/.containerenv`, named cgroup) make
  `environment.platform` / human `Environment:` **Linux**. A real WSL
  distro (no container markers) stays **Wsl**. No new OS enum, JSON
  field, exhibit recapture, or crate.

- **Security impact `--changed` CleanDiff (0208):** Count indexed Cedar
  policy nodes before the git-status filter. A clean tree with indexed
  policies now reports CleanDiff (`0 of N policies match changed files`)
  instead of NoIndexedData / “Add Cedar policy files … `index
  --analyze-graph`”. Disk-present uningested Cedar still points at
  `index --analyze-graph` without the add-Cedar lie. Filter-only (0146);
  no JSON array wrap.

- **Hotspots explain complexity (0210):** Metrics `Complexity` now copies
  the list/JSON scoring complexity when a git-history hotspot row exists
  (including zero). When no hotspot row exists, complexity is
  max-across-symbols (`MAX(MAX(cognitive, cyclomatic))`), not the first
  `project_symbols` row. Ranking / `query_file_complexities` unchanged.

- **Clippy 1.98 `chunks_exact_to_as_chunks` (CI):** six blob/UTF-16
  decode sites use `as_chunks` instead of `chunks_exact`. Unrelated to
  0210 scoring; required for ubuntu `-D warnings` on rustc 1.98.

## [0.2.10] - 2026-08-20

### Security

- **Transitive `h2` 0.4.15 → 0.4.16 (RUSTSEC-2026-0258):** lockfile-only
  bump so required `audit`/`deny` checks pass. Unbounded empty DATA
  frames in the HTTP/2 stack used by hyper/axum. Not an 0193 or 0194
  behavior change.

### Changed

- **Packaging templates + install pin language (0188):** Homebrew
  formula and Scoop manifest templates pin published **v0.2.9** with
  sidecar sha256 hashes. Installation and package-distribution
  present-tense language no longer floors the live engine at v0.2.4;
  winget community-index lag stays honest (last merged 0.2.7; 0.2.9
  is not claimed live). 0164 dual-glob install path unchanged. No
  Cargo bump.

- **Ask routing module split + compile-once regex (0197):**
  `commands/ask_routing.rs` is now a barrel (`parse.rs` + `answers.rs` + tests out).
  Remaining per-call parse regexes compile once via `OnceLock`. Ask early-exit
  banners, parse order, wire order, and SQL are unchanged.

- **LLM client module split + named Rust chunker keep/skip (0196):**
  `local_model/client.rs` is now a barrel (`complete.rs` cascade + tests out).
  The Rust semantic chunker uses exhaustive `is_standalone_chunk_kind`
  (Method stays skip). Timeout numbers, ureq, and completion error
  strings are unchanged.

- **Ledger crypto errors + staged commit (0195):** key I/O and sign
  helpers return `CryptoError` (`thiserror` + miette `Diagnostic`) with
  `#[source]`. `normalize_trusted_public_key` returns `TrustedKeyError`.
  `SignatureVerifyError` / `ChainHeadVerifyError` keep their Display
  text and attach hex / slice / dalek sources. `classify_entry_signature`
  names every option-pair arm; mixed pairs stay `Unsigned`.
  `commit_change` is validate → sign → persist; rollback and reconcile
  share a parameterized sign-or-warn helper. Ed25519 / chain-hash bytes,
  `CURRENT_LEDGER_SIG_VERSION`, and `SignatureTrustStatus::as_str` are
  unchanged. `get_connection` stays pub.

- **Storage / impact encapsulation (0194):** `StorageManager.cozo` is
  reached through `cozo()` / `cozo_mut()` / `set_cozo()`. Impact packet
  schema goldens live in `packet/tests.rs`. Enrichment assignment sites
  use named `set_*` methods. Fields stay pub. `get_connection` stays
  pub. Impact JSON `schemaVersion` remains `"v1"`.

- **Call graph / semantic-index module split (0193):**
  `index/call_graph` is a types/builder/persist barrel.
  `commands/index/semantic` stages parse/embed/persist with
  typed errors and a ProgressStyle `default_bar()` fallback.
  No persist-contract, UNIQUE, or `--semantic --json` change.

- **Ask / change-context / search command-body split (0192):**
  `execute_ask` takes named `ExecuteAskOpts`; gather + legacy complete
  live beside the orchestrator. `change_context` is a directory barrel.
  `search` retrieve/present helpers sit outside the 0128
  FTS-before-semantic orchestrator. No flag, packet, or search-envelope
  change.

- **Verify / doctor / plan module split (0191):** `commands/verify`,
  `commands/doctor` check families, and `verify/plan` are domain barrels.
  Restores the 0137 engine fingerprint (`src/cli/args/mod.rs`) and
  SharedInfra globs (`src/cli/args/**`, `src/cli/dispatch/**`) after the
  0190 CLI move. No new doctor finding, no verify JSON/`--scope fast`
  policy change, no clap flag change.

- **CLI/MCP registration split (0190):** `src/cli/args` and `src/cli/dispatch`
  are domain modules with thin `Commands` / `run_with` barrels. MCP tool
  failures use an internal `thiserror` type, then the same
  `{ content: [{ type: text, text }], isError: true }` tools/call result.
  No new flags, aliases, 0179 parent defaults, MCP tool names, or
  `schema_json` changes.

### Fixed

- **Index pipeline native stacking (0189):** `--analyze-graph` no longer
  re-extracts after main already extracted. `--incremental` no longer stacks
  native `structural_edges`. Stored count on `--full --analyze-graph` is one
  builder pass, not 2×. Stopped inserting another copy of the native pass
  (not a UNIQUE / de-dupe of intra-pass groups). SCIP rows (`evidence` like
  `scip:%`) are left in place. No CLI flag change; SCIP still default-off.

## [0.2.9] - 2026-08-13

### Fixed

- **Federate status hygiene (0184):** Path is peer identity; display/store
  name is the on-disk directory basename (not stale `schema.repo_name` or
  case-variant leftovers). `federate status` is read-only: shows collapsed
  **Live** peers only, omits self/husk/duplicate rows, and prints one honesty
  line suggesting `federate scan` to prune. Scan/refresh upsert by path +
  basename, prune Dead/Self only (not “absent from this scan”), clear deps
  before link delete, and migrate SIBLING `ledger_entries.trace_id` on rename
  (dedupe when the new name already has the `tx_id`). Impact walks the same
  Live set using `layout.root` for self-class (not CWD). Web sibling
  `ProjectResponse.name` uses basename; `id` stays `schema.repo_name`. No
  schema migration, no forced dep bumps, no product version cut. Bare
  `federate` → status (0179) unchanged.

- **Entity path identity residual (0183):** Shared unique-only file resolve
  (`exact` → Rust `X.rs`↔`X/mod.rs` / extensionless alias → unique suffix) in
  `util::path_entity`. **`symbols --path`** applies it as a **zero-match
  fallback** only (successful dir prefixes unchanged; ambiguous refuses with
  candidates). **`hotspots explain`** uses the same resolve for
  **complexity** against `project_files` only — list/trend stay git-history
  prefix / exact (no rename-frequency coalesce). `tests` / `verify --explain
  --entity` already shipped the same rules via **0156** (regression-guarded).
  Windows suffix equality uses `LOWER` to match exact lookup. No dep bumps.

- **Windows-safe human tables (0181):** Auto-detect non-UTF-8 console output
  code pages (e.g. CP437 under Windows Terminal) and render **ASCII** table
  borders + non-PUA icons by default. UTF-8 capable consoles (OutputCP 65001)
  and non-Windows keep premium rounded borders. Env overrides (first match):
  `LEDGERFUL_TABLE_STYLE=ascii|utf8|auto`, then `LEDGERFUL_TABLE_ASCII=1` /
  `LEDGERFUL_TABLE_UTF8=1` (ASCII wins if both simple flags set). `NO_COLOR`
  remains color-only and does not force table ASCII. Ledger `search` human
  output is width-aware (Dynamic arrangement, short committed timestamp,
  column upper bounds, ASCII truncation `...`). JSON/machine paths unchanged.
  Stays on comfy-table **7.x** (no 8.x migration).

### Added

- **Unquoted multi-word `search` (0187):** `ledgerful search foo bar` joins
  tokens to the same query as `search "foo bar"`. Flags (`--json`, `--limit`,
  …) parse before or after query words. Empty `search` stays required
  (`<QUERY>...`). Hyphen-leading tokens still need `--` (quotes do not hide
  a leading hyphen); unknown flags stay clap errors. Envelope `query` remains
  one string. MCP search
  still passes one string after `--`. Not a query-language rewrite; `ask`
  still swallows post-query flags. No crate or product bump.

- **Engine dogfood graph pack (0186):** Committed `.env.example` (operator-facing
  env schema; secrets empty) and `policies/daemon-api.cedar` (8 core `/api`
  permits, not a live PDP). After `index --incremental`, `config schema` is
  ready; after `index --analyze-graph`, `security boundaries` is ready.
  `surfaces` then shows 2 gated · 1 empty · 3 ready without flipping product
  `coverage.enabled`. `[services]` stays a local-only recipe. No OpenSLO, no
  deploy default, no crate bumps.

- **`surfaces` / `tour` inventory (0185):** Read-only map of six advanced
  surfaces (services, deploy, security, observability, config schema,
  data-models) as ready / empty / gated. `--json` envelope is
  `schemaVersion` 1 / `kind: "surfaces"`. Ready is live-command index or
  config data; repo-root files only choose empty `next`. Doctor emits
  Info/Optional `surfaces-gated` when coverage gates are off (collapsed
  unless `--full`; does not change `readyForPublish`). Does not enable
  coverage or add dogfood content. No dep bumps.

- **`export head --stdout` / `-o -` (0182):** Pure pretty `ChainHead` JSON on
  stdout (same bytes as file path write; no SUCCESS banner; no file created).
  Fixes the footgun where `-o -` wrote a file named `-`. Default file path and
  `--force` unchanged. `--stdout` + non-dash `--out path` hard-errors
  (stricter than bridge export). Machine mode on for stdout path. No product
  version bump; chain/crypto shape unchanged.

- **`scan --json` / `scan --out` gitScan envelope (0180):** Bare machine flags
  no longer require `--impact`. Emit a pure-stdout (or file-only for `--out`)
  summary with `schemaVersion: 1`, top-level `kind: "gitScan"`, and the same
  change fields as the durable scan report. Full impact packet remains
  **`scan --impact --json`** (no silent auto-impact). `--summary` still requires
  `--impact` (impact brief). On-disk `latest-scan.json` schema unchanged.

- **Bare parent CLI defaults (0179):** Six feedback parents no longer fail with
  clap missing-subcommand usage when invoked alone. Each defaults to a safe
  **read-only** subcommand (same path as the explicit form with default flags):

  | Parent | Default |
  |---|---|
  | `dependencies` | `list` |
  | `policy` | `check` |
  | `gate` | `mode` (**show** only; does not set observe/enforce) |
  | `ci` | `diff` |
  | `deploy` | `impact` |
  | `federate` | `status` (not `export`, which writes schema) |

  Soft: bare `services` → `diff`. Parent help documents
  `Default when omitted: …`. **Flags still require an explicit subcommand**
  (e.g. `dependencies list --json` — bare `dependencies --json` remains a
  clap error). Bare `federate` routes to `status` (known status display
  hygiene → track **0184**, not a regression of this default).

## [0.2.8] - 2026-08-11

### Security

- **Release signing cosign v3.1.3 + GHA pin hygiene (0169):** Bump
  `cosign-release` to v3.1.3 (fixes GHSA-fx35-mq7g-6g98 verify bypass);
  pin cosign-installer v4.1.2 (tagged), actions/attest v4.2.2, install-action
  v2.85.11.

### Fixed

- **Impact / scan(--impact) RO report write no longer hard-fails (0174):** Soft-open
  when `ledger.db` exists; soft-skip `latest-impact.json` / scan report / tombstone
  writes under RO or RO-class permission errors. Greppable honesty
  `report write unavailable under RO` on human stdout and in `analysisWarnings`;
  never claims “Wrote impact report” when skipped. Writable trees still write.
- **Ledger `--category` aliases + case-insensitive canonical (0175):** CLI
  `--category` on `ledger start` / `atomic` / `adopt` (and filters on `search` /
  `stack`) accepts track-language and conventional-commit aliases (`feat`, `fix`,
  `ux`/`ui`→FEATURE, `doc`→DOCS, `perf`/`style`→REFACTOR, `test`→CHORE, `ci`/`build`→INFRA,
  `dx`→TOOLING, …) and case-insensitive canonical names (`feature` as well as
  `FEATURE`). Stored value is always canonical SCREAMING. Unknown-category errors
  list all 9 variants **including SECURITY** plus short alias examples and up to
  three “did you mean” suggestions.

### Changed

- **toml 1.1.4 (0176):** Bump direct `toml` to 1.1.4 (writer overflow fix in 1.1.3; serde `Value::Datetime` preserve in 1.1.4). Supersedes Dependabot #175.
- **Engine cargo majors (0171):** httpmock 0.8.3 (test-only API renames:
  `hits`→`calls`, `assert_hits`→`assert_calls`, `body_contains`→`body_includes`,
  `json_body_partial`→`json_body_includes`). ed25519-dalek 3 + rand 0.10 co-bump
  (API only; Ed25519 wire format unchanged). scip 0.9 Dependabot major ignored
  (classic-only consumer; typed_range future track). Keep exact pins
  rayon/fs4/url.
- **Cargo minor/patch hygiene (0170):** Refresh engine lock/floors for the
  Dependabot minor-and-patch group (clap, serde, tokio, cedar-policy,
  tree-sitter, zeroize, …). Keep `rayon = "=1.10"` (cozo/graph_builder).
  Dependabot ignores exact pins rayon/fs4/url.
- **Doctor human progressive disclosure (0174):** Default human expands Block +
  action-critical warn only; Optional/Info hygiene collapses with greppable
  `N hygiene finding(s) collapsed — run doctor --full`. `--full` expands hygiene;
  `-q`/`LEDGERFUL_QUIET` (`resolve_quiet`) suppress remediations + VRAM.
  `doctor --json` unchanged (schemaVersion 1, full findings).
- **Non-interactive unknown category fails closed (0175):** Near-miss tokens no
  longer silently auto-select the closest fuzzy match outside an interactive
  Select; agents get an error with suggestions instead of wrong provenance labels.

### Added

- **Prospective `--paths` on change-context / impact / scan --impact (0173):** Analyze
  explicit paths as if changed without a dirty working tree (`analysisMode=prospective`).
  On-disk → Modified; missing → Added (greenfield). Cap ≤50; mutually exclusive with
  `--base-ref`. **Does not** rewrite `latest-impact.json` (in-memory only). MCP
  `change_context` gains `paths[]` + `include_governance`; MCP `scan` stays unscoped in v1.
- **`agentSummary` on change-context (0173):** Structured scannable header
  (`riskOneLiner`, class counts, capped samples, `demotedTemporalCount`, `pathMode`,
  `analysisMode`) coexists with freeform `summary`. Human mode prints it first.

### Changed

- **Default pathMode=code demotes process/governance temporal (0173):** Code↔governance
  and governance↔governance temporal couplings no longer dominate risk weight/reasons
  or `readSet` p3 under the default agent path. Full `temporalCouplings` remain on
  impact JSON for audit; `demotedTemporalCount` is honest. Restore pre-0173 behavior
  with `--include-governance` (`pathMode=all`). Process co-evolution is demoted for
  agent budget — not claimed as CodeScene “noise.”
- **ImpactPacket honesty fields (0173):** `pathMode`, `demotedTemporalCount`,
  `analysisMode`, optional `prospectivePaths` (legacy JSON still deserializes).

- **`ask --timeout` is optional and backend-aware (0158):** Omitted timeout no longer
  forces 15s for every backend. Local uses `local_model.timeout_secs` (default **300**);
  Gemini uses `gemini.timeout_secs` / starter **120**-class; OllamaCloud/OpenRouter stay
  short (**15**). Explicit `--timeout N` always wins. Cloud fallback after a local attempt
  does not inherit the 300s local budget when CLI timeout is omitted.
- **Default `dependencies list` is direct deps from live Cargo.toml + Cargo.lock (0153):**
  Shows declared direct dependencies (normal/build/dev + target tables) with locked
  versions resolved from the **root package’s own** lock `dependencies` array (not a
  multi-version name-join; not Cozo package nodes). Header no longer claims “from
  Knowledge Graph”. JSON is a schemaVersion **1** envelope (`mode`: `direct`|`all`,
  `root`, `directCount`, `lockPackageCount`, `packages`). Dual-kind names emit one
  row per kind. See `docs/agent-output-contract.md`.
- **Default `hotspots trend` is top-file summary (0151):** Human + `--json` default
  to a scannable top-**20** file rollup (Score / Prior / Δ / Samples / Last recorded),
  not the full timestamp×file matrix. Mode precedence: `--entity` > `-a/--all` >
  summary. JSON is schemaVersion **1** with per-mode counts (`summary` / `full` /
  `entity`); full matrix via `--all --json`. See `docs/breaking.md` and
  `docs/agent-output-contract.md`.
- **Warm default incremental for `index --semantic` (0161):** Bare
  `ledgerful index --semantic` is **incremental** when the vector store is non-empty
  (`vector_count > 0` after foreign purge — not hash presence alone). Cold/empty
  vectors full-bootstrap (`cold-store`); `--full` forces rebuild; `-i` is explicit
  incremental. Per-file skip only when hash-current **and** the file still has ≥1
  snippet row. Graph/`index` without `--semantic` still requires `-i` for incremental.
  See `docs/Semantic-Search.md` (Indexing mode & progress).

### Added

- **Native C/C++ language support (0165):** `Language::Cpp` via `tree-sitter-cpp` 0.23.4 for
  `.c`/`.h`/`.cpp`/`.cc`/`.cxx`/`.hpp`/`.hh`/`.hxx`/`.h++`. Symbols (shared declarator-name
  helper — C++ `function_definition` has no `name` field), `#include` → `imported_from` with
  quote/angle strip, same-file calls with template/qualified/member unwrap (**unique** local
  name → resolved; overloads / same-name multi-def stay unresolved), complexity
  (incl. `lambda_expression`). Routes/observability empty Ok. Semantic walk honors gitignore
  (`ignore::WalkBuilder`); sample SQL includes `Cpp`. Soft honesty: empty SCIP probe →
  `status = unavailable` (not failed); Cargo.lock WARN only when `Cargo.toml` exists;
  doctor `scip-clang-not-wired` (manual `index --scip` only — not auto-generate).
  **Auto-on:** D2 extensions on `Language::from_extension` also enable daemon complexity
  diagnostics and the federated scanner language gate (same map; no separate flag).
- **SCIP skip tallies + `references_seen` on `index --json` / human SCIP section (0157):**
  Success `scip` object always includes
  `edges_skipped_enclosing_disagreement`, `edges_skipped_unmapped`,
  `edges_skipped_invalid_occ_range`, `edges_skipped_duplicate`,
  `definitions_skipped_invalid_range`, `invalid_enclosing_fallback`,
  `references_seen`, and `definitions_seen` (snake_case). Human SCIP success
  prints non-zero skip/refs lines. Rate quality as
  `edges_skipped_enclosing_disagreement / references_seen`.
- **`ledgerful symbols` scoped inventory (0163):** Index-backed list of definitions
  under `--path` (prefix), `--changed` (WT ∩ indexed, includes Deleted still
  indexed), `--kind` (canonical PascalCase + aliases), `--pub`, with default
  `--limit 200` / hard max **5000**. Pure `--json` schemaVersion **1**
  (`totalMatching` = COUNT, honest `truncated`, optional `indexStatus` when the
  DB is missing). Not search; not dump-all. See `docs/agent-output-contract.md`.
- **`dependencies list --all` / `-a` (0153):** Full lock packages from live
  `Cargo.lock` (sorted name/version; Source column = lock source or `-` for
  path/workspace). `-v/--verbose` remains richer **direct** columns (Req, Source),
  not a synonym of `--all`.
- **`hotspots trend --limit` / `-a/--all` (0151):** `--limit N` (range `1..`, default
  20) caps summary files; `-a/--all` restores the full days-window matrix. Parent
  `hotspots --limit` remains list-scoped only.

### Fixed

- **Non-TTY semantic index progress flood (0167):** Mid-phase parse/embed counters
  no longer clamp the report stride to 25, so large totals emit ~`total/20`
  mid-lines (~20) plus the 20s wall-clock OR instead of hundreds of lines on
  dogfood-scale cold fulls. Also: "embedding done" prints only after a successful
  embed collect (not before a batch `Err`); ProgressBar/spinner (and steady tick)
  stay hidden under `--json` even on interactive TTY.
- **SCIP nest-prefer caller resolve (0166):** When `enclosing_range` and occurrence
  range map to different native symbol ids but one native span **strictly contains**
  the other, prefer the **innermost** id and emit the edge instead of skipping as
  enclosing disagreement (common Rust + rust-analyzer trivia → ancestor miss).
  Disjoint / equal-span / missing-span cases still disagree. Success `scip` JSON
  always includes `edges_recovered_nest_prefer` (incl. 0); human SCIP section prints
  non-zero nest recovery. Remaining quality rate is still
  `edges_skipped_enclosing_disagreement / references_seen`. See
  `docs/Call-Resolution.md`.
- **Ask cloud-fallback multi-cause honesty (0160):** When local completion fails and
  cloud fallback exhausts (or cloud-only fails), the operator no longer sees only
  `Cloud fallback exhausted. Last error: …` (which erased the local trigger). Errors
  now report a **primary class** (content-quality > auth > rate-limit > transport),
  retain the local cause when a local attempt ran, keep greppable 0159
  `reasoning only` / empty tokens and the literal `Cloud fallback exhausted`
  substring, sanitize each cause before embed, omit a false `Local:` section on
  cloud-only, size the hard-deadline budget for the full cascade when cloud
  credentials exist, and include actionable Next steps (warm/timeout, disable
  cloud keys / `LEDGERFUL_CLOUD_POLICY=forbidden`, `--backend gemini`). Terminal
  prints the full multi-line report once; miette / next-provider paths use a
  compact single-line form. Content-quality multi-cause reports stay
  non-degradable (no silent graph-only success).
- **Local / OpenAI-compatible thinking-only completions no longer dump CoT (0159):**
  Empty `content` with non-empty `reasoning` / `reasoning_content` (and Ollama
  `thinking`) no longer promotes chain-of-thought as the product answer. Known
  think tags (`<think>`, `<thinking>`, `<thought>`, `<reasoning>`,
  `<|begin_of_thought|>`) are stripped non-greedily (multi-block + unclosed
  open→EOF); post-tag or last line-anchored `Final answer:` / `Answer:` /
  `## Answer` may extract a real answer; otherwise fail-closed with greppable
  `reasoning only`. Shared pure helper covers local and cloud OpenAI-compatible
  parse paths (and Ollama-native).
- **Local `ask` cold-start false-fail (0158):** On-demand local routers no longer die
  solely on the CLI default 15s, a fixed **5s** HTTP probe, or a **500ms** Local TCP
  precheck while the model loads. Local TCP precheck/connect use `min(30, effective)`;
  closed-port refuse stays fail-fast. Wait/timeout/degrade messages distinguish
  unreachable vs timed-out; MCP `ask` child passes `--timeout` ~110 so product errors
  surface before the 120s parent kill.
- **SCIP enclosing_range WARN flood (0157):** Successful `--auto-scip` no longer
  emits ~tens of thousands of per-occurrence
  `enclosing_range … disagrees …` WARN lines. Skips are aggregated on
  `ScipEdgeStats` / `scip.*` JSON; **one** summary WARN when disagreement and/or
  invalid-range counts are non-zero (not for unmapped-only or duplicates). First
  ≤3 disagreement samples at `debug!` with path + enc/occ ids. Skip **policy**
  unchanged (disagreement → no edge). Typed-empty classic ranges → ≤1 process
  WARN (scip 0.8.1 detect-only; no typed consumer).
- **`dependencies list` stale self-version / Cozo coupling (0153, Cosmetic #3):**
  Default list no longer reads Cozo package nodes; root version comes from live
  `[package]` when it is a string (`source: "manifest"`), or falls back to the
  root package entry in `Cargo.lock` when the manifest uses non-string version
  (e.g. `version.workspace = true`; `source: "lock"`). Works without index/Cozo
  and on non-git cwd with a valid cargo project (`get_layout_or_cwd_if_not_git`).
  Missing Cargo.toml → clear non-zero error (no KG fallback). Missing lock →
  direct names with locked version `-`/null and an honest note.
- **`tests -e` / `verify --explain --entity` path resolve (0156):** Shared resolver
  in `explain_test_mappings` now does exact path (Windows `LOWER`) → module +
  extensionless aliases (`X.rs`→`X/mod.rs`; extensionless→`.rs`/`mod.rs`, accept
  iff exactly one hit) → unique-only full-input path suffix → symbol. Multi-match
  is **Ambiguous** (sorted candidates, “more specific path”) — not silent pick and
  not “run index”. Mapped/NoMappings headers prefer the resolved stored path.
- **`tests` empty-state help (0156):** Examples no longer cite non-indexed
  `src/commands/doctor.rs` (use `doctor/mod.rs` / `verify.rs`).
- **`data-models list` / `impact` duplicate rows (0155):** Emit-time dedupe keeps one
  row per `(name, language, kind, file_id)` (keep-best: higher confidence, else lower
  `id`). List SELECT joins `project_files` for path; human adds File column; JSON
  gains additive `file_path` (normalized `/`). Empty-state / CleanDiff still use raw
  table COUNT — not invent no-models from dedupe alone.
- **Data model extract stacking on re-index (0155):** Full `extract_data_models`
  mirrors routes: collect-then-atomic `DELETE` + insert; empty symbols clear the
  table; partial walk (`files_skipped` from I/O or extract `Err`, not `Ok([])`)
  leaves the table untouched and reports `partial: true` / `dm_files_skipped` on
  index JSON.
- **Unbounded `hotspots trend` default dump (0151):** Default human/JSON no longer
  emit ~MB timestamp×file matrices on long-lived repos; agents get a bounded
  summary. `historyAvailable` is honest when trend rows exist (not false with
  non-empty `files`/`entries`).
- **Non-TTY semantic index progress (0161):** Multi-minute agent/CI runs no longer
  look hung — product phase lines + throttled counters on stdout when non-interactive
  (mode early, parse/embed, HNSW total-size announce, complete / up-to-date). TTY
  keeps indicatif bars. Not tracing INFO (0154 quiet default).
- **`index --semantic --json` human-line purity (0161):** Suppresses all mid-run
  human stdout; success emits one final JSON object (`schemaVersion`, `mode`,
  `reason`, counts, `upToDate`, optional `purgedForeign` / `hnswRebuilt`).
- **Semantic search work-root isolation (0152):** Semantic keys are work-root-relative;
  `VectorStore::query_scoped` filters foreign absolute leftovers (filter-before-truncate
  + one-shot re-query); full/incremental `index --semantic` dual-purges
  `snippet_embedding` + `semantic_file_hash`; ask opens files via root join; semantic
  hotspots drop foreign-absolute pairs. Envelope optional `semantic.filteredForeignCount`
  (omit when zero; envelope-only — not on `--json-lines`). After upgrade or repo move,
  run `index --semantic --full`. Do not share `LEDGERFUL_STATE_DIR` across unrelated repos.

## [0.2.7] - 2026-08-08

### Added

- **CLI discoverability aliases (0150):** Dogfood wrong-guess synonyms and
  multi-word `ask` without renaming primary commands:
  - **Aliases (visible):** `config show` → `view`; `policy evaluate` → `check`;
    `gate status` → `mode`; `ledger list` → `status`; `ledger history` →
    `search`. Help tips for ledger list/history and honest `services` note
    (no inventory `list` subcommand — use `services diff` / search).
  - **Update:** bare / no-action path prints multi-line action menu
    (`--binary` / `--migrate` / `--repair-hooks`); `--check` is a visible
    alias of `--dry-run` (preview only — not a version-check).
  - **Ask:** unquoted multi-word queries via trailing varargs (e.g.
    `ask what is change-context`); flags must precede unquoted words or they
    become query text.
- **Uniform machine JSON mode (0149):** Agent-relevant CLI gaps closed for pure
  `--json` parsing (`ConvertFrom-Json` / whole-stdout):
  - **`status --json`** — top-level flag; same payload as `ledger status --json`
    (single `execute_ledger_status` path).
  - **`dead-code --json`** — schemaVersion 1 envelope (`findings[]`, honest
    `truncated` via overfetch, mixed `factors[]` shape); rejects
    `--json --prune` and `--json --explain` early; no spinners/stale banner.
  - **`index --check --json`** — success path stderr empty (Info suppressed;
    Error still on stderr).
  - **`scan --json`** without `--impact` — clearer error naming impact packet
    and PR-range tip (`scan --pr <range> --format json`).
  - Contract inventory + schemas: `docs/agent-output-contract.md`.

### Changed

- **Default human CLI quiet for tracing INFO (0154):** Non-verbose, non-machine
  runs use a `normal_layer` **WARN** floor when `RUST_LOG` is unset (was INFO).
  Dogfood-hot diagnostic probes (embed probe, semantic init/HNSW serve,
  federated Scanning progress) are demoted to `debug!`. Product bind/init/
  migration/watch notices use `println!`/`eprintln!` so they remain visible
  without `-v`. Escape hatches: `-v` (DEBUG) and ambient `RUST_LOG` on the
  human path; machine/`--json` still forces WARN. Contract:
  `docs/agent-output-contract.md`; policy: `docs/operator-surface-policy.md` §10.
- **`ConfidenceFactor::GitInactive` wire field (0149):** nested days field
  serializes as `daysSinceLastCommit` (camelCase) so mixed `factors[]` matches
  unit-factor camelCase strings. Affects `dead-code --json` and any
  `deadCodeFindings[].factors` surfaces that reuse the type.
- **Verify step-start progress + compact elapsed (0148):** Human `verify`
  prints greppable `[i/n] Running: <cmd>` before each step and, on the default
  (non-verbose) path, compact `[i/n] ok  <cmd>  (2.2s)` after each pass.
  Keeps 0121 quiet SUCCESS / plan banner / Suggested Actions discipline;
  `--verbose` keeps SUCCESS as-is (no compact ok); `--json` stays pure with
  existing `durationMs`. Contract: `docs/agent-output-contract.md`;
  Progress UX matrix: `docs/verify-performance.md`.

### Fixed

- **Release cut OpenAPI `info.version` (0162):** `prepare-release-cut.sh` rewrites
  `docs/api/openapi.json` `info.version` offline (info-block-anchored awk; not a
  full cargo/utoipa regen). Cut content set is **exactly five** files including
  openapi; Gate A and Gate B assert openapi version == tag/Cargo. Stops every cut
  PR going red on `openapi_drift_check` after 0146 tracked `CARGO_PKG_VERSION`.
- **Homebrew install binary resolution (0164):** Formula install finds `ledgerful`
  as a direct child of brew `buildpath` first (`Pathname.glob`), with nested
  `ledgerful-*/ledgerful` as fallback. Release archives still nest under
  `ledgerful-{target}/`; Homebrew stages that directory as buildpath, so the old
  CWD-relative `Dir["ledgerful-*/ledgerful"]` always missed. Live tap ships the
  same fix; engine template + bump fixture + `verify-manifests` install-body
  lockstep keep the next bump durable.
- **Stderr log-file noise on default human runs (0154):** Default `doctor`,
  `search --semantic`, and human `impact` no longer emit timestamped tracing
  `INFO` lines (embed probe, semantic VectorStore/HNSW chatter, federated
  Scanning progress). Aligns with clig.dev output guidance (do not treat
  stderr as a log file by default). Use `-v` or `RUST_LOG` for diagnostics.
- **Empty-tree impact fast path (0147):** When `treeClean && changes` empty,
  `impact` / `scan --impact` / `deploy impact` skip enrichment (AI reachability
  probe, all providers including federation walk, analysis registry) and apply
  low-risk defaults (`No changes detected`) without Cross-repo / changeguard
  warnings. CleanTree `latest-impact.json` no longer rewrites when HEAD is
  unchanged (stable content hash); human wording says "refreshed" only when a
  write occurred.

## [0.2.6] - 2026-08-05

### Added

- **Doctor binary currency (0137):** Inside the Ledgerful **engine** worktree,
  doctor emits greppable `binary-behind-tree` (warn / tools) when the executing
  PATH/binary lags worktree **Cargo.toml version** and/or **embedded build short-SHA
  vs HEAD** (same-version dogfood lag after merge without reinstall). Remediation is
  install-only (`cargo install --path . --force`, `ledgerful update --binary`) —
  **never** auto-install. Consumer repos stay silent. `doctor --json` `environment`
  adds `binaryVersion` + `buildSha` (schemaVersion stays 1). Long `--version` may
  show short SHA; short `-V` stays package version only.

### Changed

- **Verify dry-run scannability (0144):** Plan-first `verify --dry-run` human
  stdout — Verification Steps print **command + timeout only** (no pipe-merged
  description walls); `print_verify_plan` is skipped on the dry-run path (including
  `--verbose`). When Bayesian ordering ran, greppable
  `Bayesian ordering: matched_steps=N dataset_keys=K` is printed on **stdout**
  (independent of `RUST_LOG`); the former tracing `info!` lines are demoted to
  `debug!`. Predicted Impacts keep heading
  `Predicted Impacts (grouped by source):`; default path list is **top 3** per
  source (was 5) with overflow `… and K more (use --verbose for full list)`;
  CLI `--verbose` expands full paths (one path per line); `VERBOSE_DRY_RUN`
  remains an additive alias. Pipe-merged and nested-paren prediction segments
  are parsed correctly. `verify --json --dry-run` remains refused; schemaVersion
  / `matchedSteps` unchanged.

- **Search `--json` agent envelope (0136):** multi-hit `search --json` is now a
  **single** camelCase object (`schemaVersion: 1`, `results[]`) so whole-stdout
  parsers succeed (PowerShell `ConvertFrom-Json`, `JSON.parse`, MCP tool text).
  Closes dogfood Daily 5 search NDJSON parse friction. Migration: **`--json-lines`**
  keeps the pre-0136 BridgeRecord NDJSON stream for line-by-line consumers;
  `--json` and `--json-lines` conflict. MCP `search` stays on `--json` (gains
  envelope with no argv change). Fatal auto-index under machine mode emits no
  partial stdout. Contract: `docs/agent-output-contract.md`.

### Docs

- **Agent Daily 5 short card (0132):** Tracked docs skill + local agent packs
  (`.agents/.../SKILL.md`, `references/commands.md`) document the scannable agent
  default path (`doctor --json`, `change-context --json`, `ledger status`, `search`,
  `verify --scope fast`) with escalate footer and honesty one-liners. Closes
  report-card surface-sprawl / short-card residual (partial 0093); docs skill
  Strategic Reasoning no longer treats `latest-impact.json` as coupling SoT or bare
  `scan`+`impact` as first `data_stale` step (0123 residual); local pack install
  snippet polish (`-UseBasicParsing`); root `--help` `before_help` points at skill
  Daily 5.

### Fixed

- **Empty-surface latency hygiene (0146):** Filter-only CLIs
  (`data-models impact` [whole arm], `security impact --changed`,
  `observability diff`, `endpoints --changed`) use git status path membership
  instead of `execute_impact_silent` — no full federated impact, no
  `latest-impact.json` cache rewrite on empty/filter paths. OpenAPI
  `info.version` is `env!("CARGO_PKG_VERSION")` (artifact regenerated) so the
  daemon contract tracks the crate instead of a frozen `0.2.1` pin.

- **Verify fast mapping freshness (0145):** Live-clean working tree under
  `verify --scope fast` uses EmptyChanges (fmt+clippy / zero steps) even when a
  saved impact packet still lists changes — no phantom scoped nextest or false
  MappingRefuse from head lag alone. Populated `test_mapping` with head_hash lag
  auto-repairs once without requiring `--auto-index`; empty mapping still refuses
  without `index --incremental` / `--auto-index`. Repair no longer overwrites
  index `head_hash` with a possibly stale packet head. Classification-aware refuse
  messages (`empty` / `head_hash lags HEAD` / `freshness unverifiable`).

- **Doctor session latency (0143):** Real probe hard deadline via `thread::spawn` +
  `recv_timeout` (not `thread::scope` join-first); production per-attempt deadline
  `timeout_secs*1000+250` ms = **2250 ms** (doctor `timeout_secs=2`); hang unit test.
  Parallel embed + completion probes (network only; SQLite/Cozo stay main-thread).
  Parallel content-hash drift walk (rayon, same counts + sorted sample_paths).
  Warm session targets documented; hang-class ≤2.5s. Optional top-level
  `durationMs` on `doctor --json` (schemaVersion stays 1).

- **Ask locate/find-symbol local grounding (0142):** `ask "find the function …"` /
  `locate …` / short bare `find <identifier>` maps to symbol-definition routing
  and early-exits from local symbols (primary) or Tantivy TermQuery full-id
  search evidence (secondary), or an honest miss with `ledgerful search "X"
  --auto-index` next steps — never Gemini invent of “no codebase / not found in
  context” while local search hits exist. Residual empty-context prompts say
  “no retrieved snippets” (not “no project context” / “without codebase
  context”). Policy: `docs/operator-surface-policy.md` §2.

- **Search identifier hybrid / snake_case (0141):** `CodeIdentifierTokenizer`
  dual-emits full underscore identifiers (e.g. `verify_step_key`) plus `_`-parts
  so BM25 finds full snake_case and partials; camelCase splits unchanged. Hybrid
  empty path retries escaped identifier literal via `all_paths` candidates
  (cap 5000) with human honesty and envelope `fallbackUsed: "identifier_literal"`
  when hits are found. FTS format stamp `ledgerful_search_format` /
  `code_tokenizer_v2` forces one-time rebuild when the tokenizer format changes
  without a schema bump. `schemaVersion` stays 1.

- **Bayesian verify join (0140):** Canonical `verify_step_key` join for failure
  probability ordering — write path stores step keys in `test_outcome_history`,
  extract re-buckets legacy full-command rows, scoped nextest (`-E` / filterset)
  shares `nextest-scoped` history. Multi-band sort keeps fmt before clippy;
  vacuous apply (matched_steps=0) preserves plan order and logs honestly (no
  “applied N models” with dataset size alone). `verify --json` adds optional
  `matchedSteps` (schemaVersion stays 1). Window query uses
  `ORDER BY recorded_at DESC, diff_embedding_id DESC`. Semantic cold-start uses
  named `SEMANTIC_COLD_START_THRESHOLD` (5); inverted `/50` explain branches
  removed.

- **Ask Daily 5 / product-docs grounding (0139):** `ask` questions about Daily 5,
  agent default path, or session start commands early-exit with a skill-grounded
  five-command card (banner: `Product-docs query resolved via skill Daily 5.`)
  before CG-F31 command-discovery and before any LLM backend. Prevents free-form
  invention of “top 5 findings” framing or cargo-cult flags (`--machine-output`,
  ask-only `--narrative`/`--mode`/`--semantic`/`--auto-scan`). Policy:
  `docs/operator-surface-policy.md` §2 (Structured sources before LLM synthesis).

- **topFindings optional-category noise (0138):** Doctor sidecar `findings` and
  change-context `doctor.topFindings` no longer include `DoctorCategory::Optional`
  warns (e.g. dogfood `completion-unreachable`), so flaky optional backends do
  not crowd the cap-5 budget. Eligibility is shared with dashboard `failures`
  via `is_action_critical` (block always; non-optional warn; info never). Full
  `doctor --json` `findings[]` stays complete (with `category`). schemaVersion
  stays 1. Run `doctor` once after upgrade to flush pre-0138 sidecars.

- **PATH/binary lag vs engine tree (0137 dogfood):** After merge without reinstall,
  `~/.cargo/bin/ledgerful` could share `CARGO_PKG_VERSION` with the tree while
  help/flags lagged. Doctor now warns on commit-level (and version) lag with
  copy-paste reinstall; build embeds short SHA for honest long `--version`.

- **Verify fast-scope honesty (0135):** `verify --scope fast` is **fast-or-refuse**
  — never surprise multi-minute full hang. Closes dogfood A-paste verify-fast
  hang; **0061 residual** full-still-runs on mapping-cannot-scope (now
  MappingRefuse with `plan.refused`, exit ≠ 0, greppable reason + Next
  remediations, `scopeExecuted: "refused"`); **`index_metadata.head_hash` never
  written by `store_index_metadata`** (false-stale with populated mapping —
  now INSERT on resolvable HEAD / DELETE when unresolvable; stale matrix:
  missing index head + rows is not force-stale). Empty changes → cheap path
  (Rust: fmt+clippy only; non-Rust: zero steps, exit 0). Escape:
  `--allow-full-fallback` restores 0061 full path;
  SharedInfra full unchanged; `--auto-index` then still cannot → refuse.

- **MCP search auto-index (0134):** MCP `search` passes `--auto-index` (before
  `--`; never `--index`) so stale-index refresh matches CLI `search --auto-index`.
  Empty `document_count==0` rebuild remains complementary inside CLI. Closes
  **0128** MCP auto-index residual (**D6**); flips **0126** MCP no-auto-index
  unit (policy change). Manifest honesty: may take multi-seconds; 120s MCP
  spawn ceiling — large/cold repos prefer explicit index first.

- **Doctor Graph content honesty (0133):** Graph Index Health no longer reports
  success **Current** when the index is age-fresh but content-hash dirty.
  Age path (`graph-empty` / `graph-stale`) is unchanged and still STOP (no drift
  walk). Else one `count_content_hash_drift` on `layout.root` →
  `graph-content-stale` (N files) or `graph-drift-check-failed` on Err; clean
  keeps Current / empty-Cozo analyze-graph hint. Warn-only (does not flip
  `readyForPublish`). Closes **0128 doctor Graph residual (D5/B7)**; partial
  **0107** (doctor N from drift). See `docs/index-freshness-policy.md` and
  `docs/doctor-severity.md`.

- **CLI colour gate (0131):** Human product colour goes through `if_supports_color`
  (or the thin `paint` helper) with stream pairing (stdout vs stderr). Piped /
  non-TTY capture and `NO_COLOR` emit no ANSI; `FORCE_COLOR=1` (or
  `CLICOLOR_FORCE`) re-enables. Startup `init_color_support` applies override
  policy; the one-off `verification.rs` `no_color` bool is removed. Deferred
  0099 colour row closed for OwoColorize paths (miette pipeline residual).

- **config schema empty honesty (0131):** Zero env declarations print why + next
  step (`NoIndexedData` vs `NoMatches` via index staleness); empty `--json` uses
  the `format_json_empty_state` envelope (`results` + `emptyReason` + `message`);
  non-empty remains a bare declaration array.

- **Empty-tree federation risk honesty (0129):** Sibling schema unavailable/invalid
  is ambient federation health and lands on `analysisWarnings`, not `riskReasons`.
  Clean trees no longer report `riskLevel=medium` solely from missing sibling
  schemas. Real `[FEDERATED]` modify and interface-removed signals stay on
  `riskReasons`. `ImpactPacket::finalize` sorts/dedups `analysis_warnings`.

- **change-context `doctor.topFindings` population (0129):** `doctor-results.json`
  emits additive `findings` top-N (block+warn, no category filter, severity-first
  re-sort before cap 5, optional `remediation`). After `doctor`, change-context
  exposes usable codes/messages (and remediations when present) instead of always
  empty `topFindings` while warn/block counts are non-zero.

- **Pure-add public-symbol risk wording (0129):** Risk reasons use status-aware
  verbs — `Public symbol added:` / `deleted:` / `renamed:` / `modified:` from
  `ChangedFile.status`. Weights unchanged; still every public symbol in a touched
  file (0088 precision deferred).

- **endpoints list emit dedupe (0130):** `endpoints` (human + JSON, including
  `--changed`) collapses stacked identical routes to one row per
  `(method, path_pattern, framework)` with keep-best (confidence → non-empty
  handler → lex lower handler → lower id). Empty-state still uses raw SQL
  emptiness before dedupe.

- **route extract non-stacking on re-index (0130):** `RouteExtractor::extract`
  rebuilds `api_routes` (DELETE + insert in one outer transaction) so full
  re-extract and `index --incremental` route passes no longer multiply rows.

## [0.2.5] - 2026-08-02

### Fixed

- **Search index freshness honesty (0128):** `index --check` never reports
  `FreshPopulated` while content-hash drift is positive. Age-only assess no
  longer copies row count into `assessment.stale_files`; check runs one
  `count_content_hash_drift` and sets `ContentStalePopulated` when age-fresh
  + dirty. Top-level and assessment `stale_files` agree. `search --auto-index`
  full-rebuilds Tantivy after SQLite FullBootstrap/Incremental (not on every
  search when auto-index no-ops). See `docs/index-freshness-policy.md`.

- **change-context RO nextActions honesty (0124):** `not_ready` recovery actions
  are error-class-aware. Permission/RO failures no longer suggest
  `doctor --json` / `init` / `index`; they guide populated `LEDGERFUL_STATE_DIR`,
  workspace-write, or git-only review. Greppable reasons keep
  `storage unavailable:` and add `state directory not writable` for RO class.

- **Search index empty honesty (0126):** Doctor no longer reports an empty
  Tantivy search index as `OK (0 documents)`. When the index exists, integrity
  passes, and `document_count==0`, doctor emits structured finding
  `search-empty` (warn/index) with remediation `ledgerful index` and a non-OK
  Index Health line. `search` captures pre/post counts across auto-rebuild and
  surfaces empty-index status (`search_index_status` Insight under `--json`;
  human WARN) so empty index is not collapsed into silent no-matches.

### Added

- **Greenfield changeHints on change-context (0127):** Additive optional
  `changeHints` nested object on the agent change-context packet
  (`schemaVersion` stays **1**). Classifies pure-add / mostly-added change sets
  (`kind`: `greenfield` \| `mixed` \| `none`), surfaces `newPackagePrefixes` /
  `surfaceTags`, and budgeted `suggestedTests` via mapped → convention → adjacent
  ladder (cap 10; convention reasons encode exists-on-disk vs to-be-created —
  not proven coverage). Omitted on empty/not_ready. Summary appends
  `greenfield-ish …`; nextActions greppable review of `suggestedTests` when
  present. Docs: `docs/agent-output-contract.md`, dual skill field lists, MCP
  `change_context` description.

- **Public chain head docs (0120):** Document Ledgerful-itself thin head at
  `https://www.ledgerful.dev/ledger/chain_head.json` and the checkpoint compose
  recipe (`curl` + `verify --signatures --against-export`). Clarifies
  export-then-commit publish model, no `verify --against-url`, and that customer
  repos still need 0119 off-machine head retention. See `docs/chain-checkpoint.md`
  and `docs/public-ledger.md`.

- **Reviewer read-only sandbox path (0124):** Durable matrix in
  `docs/reviewer-readonly.md` (honesty ceiling, command classes A–E, host table
  Codex pure RO vs workspace-write vs Claude cwd-writable, reviewer ladder,
  empty `LEDGERFUL_STATE_DIR` footgun). Dual skill + `commands.md` Reviewer (RO)
  block + `codex-review` ledgerful grounding subsection. `change-context`
  soft-opens existing `ledger.db` via true `SQLITE_OPEN_READ_ONLY` (no WAL
  PRAGMA on RO path); layout `open_read_only*` matches rollup flags.



- **Doctor actionable remediations + `re-sign --all` (0125):** `DoctorFinding`
  gains optional structured `remediation` (schemaVersion stays 1). `sig-pin` and
  `sig-version` findings emit PowerShell-safe next commands (outer single quotes
  on pin `config set`; re-sign before min_sig when v1 rows remain). `ledger
  re-sign --all` upgrades LOCAL rows with `sig_version < current` (not only
  invalids; distinct from `--all-invalid` key-repair). Human doctor printer
  surfaces remediation; docs in `doctor-severity.md` / Features.

- **Hook / ledger provenance SoT (0122):** Agent `ledger commit` / open PENDING
  is intentional provenance SoT; commit-msg classifies after reading the raw
  message and **before** adaptive trivial bypass, conventional well-formed
  path, and LLM `draft_intent`. AlreadyCommitted (`Ledger: {uuid}` verified
  COMMITTED) skips draft and does not open a second TX; LinkPending (msg ref
  PENDING or exactly one global open PENDING) writes the sidecar for that id
  without `start_change`; N>1 pending without a verified ref warns and falls
  back. Binary-only PATH upgrade (no shell stamp / doctor SoT finding).
  Multi-pending shared-worktree honesty: without `Ledger: {tx}` the hook does
  not auto-pick among concurrent open PENDINGs.

- **Agent hook verify failure contract (0121):** Default human `verify` (what
  pre-push hooks run) is **quiet on success** (no per-step SUCCESS, no plan
  banner, no Suggested Actions; one `Verification passed` line) and **loud on
  fail** with a structured stdout block (`[Ledgerful] verify failed` + step /
  command / exitCode / failureDetail / optional failedPaths). Formatter path
  extraction for `cargo fmt`/`rustfmt --check` and `ruff format --check` (cap
  50, `\`→`/`, never invent). Additive optional `failedPaths` on
  `VerifyCliStepJson` (**schemaVersion stays 1**). Binary-first: PATH upgrade
  alone improves hook UX without shell rewrite. Product templates stamped
  `# ledgerful-*-gate:v2`; shared ensure supersedes init silent body-diff
  rewrite. Doctor Info finding `hook-template-stale` +
  `doctor --apply-hook-refresh` (+ `--dry-run`; reject with `--json`);
  `update --repair-hooks` runs product-refresh after legacy repair. Docs:
  agent-output-contract, installation fleet section, skill one-liner.

### Changed

- **Agent skill preflight alignment (0123):** Default agent preflight is `doctor` → `audit`/`ledger status` → `change-context --json`. Full `scan --impact` is escalate-only (readSetCapped, high risk, multi-module, explicit DoD, or change-context error). Dual skill frontmatter descriptions de-equate peer impact; AGENTS.md/CLAUDE.md harness aligned; commands.md promotes change-context. **Agents may need a new session to reload skill description.**

- **`verify --against-export` checkpoint default (0119 — behavior change):**
  Comparison is now **ancestor/prefix** (live chain must extend or equal the
  retained export head at `export.length`). Legitimate advance past a prior
  export **passes**. Use **`--exact`** to restore previous full head equality
  (latest/genesis/length) for freeze/forensic checks. Shared LOCAL ordering
  with `synthesize_chain_head` fixes multi-entry pre-chain export length.

### Added

- **Chain-head operator retention (0119):** Thin `ledgerful export head`
  (`./ledgerful-chain-head.json` by default) for periodic off-machine
  checkpoints; multi-format `verify --against-export` (SOC2 zip **or** bare
  `chain_head.json`); doctor info finding `chain-checkpoint-practice` when a
  signed head exists; `docs/chain-checkpoint.md` + dual-skill hygiene. Unsigned
  `export head` **refuses** when `intent.require_signing` is true. No migration;
  no version bump.
- **Change-set affected HTTP flows (0118 engine):** Shared `affected_flows`
  library (probe-first statuses `available` \| `empty_map` \| `missing_table` \|
  `no_change_seeds` \| `unavailable`; match kinds handler_symbol / handler_impl_file /
  route_file / blast_symbol / blast_file over **`blast.edges` only**; flows cap 20;
  registered-routes honesty note). Wired into:
  - **Impact** via CouplingProvider after blast (`Option` `affectedFlows` on
    ImpactPacket; Phase-3 truncate clears; finalize sorts).
  - **`change-context`** nested summary (schemaVersion stays **1**); detail-aware
    sample **take(5)** minimal / **take(10)** standard; prefer impact-attached report.
  - **`scan --pr`** always emits non-optional `affectedFlows` on schema **v2**
    (no v3); soft-open read-only only (`unavailable` without creating `.ledgerful`
    / `ledger.db`); file-path seeds only (no blast on PR path).
  - **Human CLI:** impact summary section + all-clear when available+0; brief
    `flows=N` when available and N>0.
  - **`endpoints --changed`:** filter widens via shared library (impl file +
    symbol + registration file + blast); **JSON keys unchanged**
    (`method`, `path`, `handler`, …). Filter uses **uncapped** match keys
    (`match_affected_route_keys`); report payloads still cap sample `flows` at 20.
  - Blast compute failure no longer skips `affectedFlows` attach (warn + continue).
  Docs: `docs/agent-output-contract.md`, `docs/pr-scan-schema.md`,
  `docs/Call-Resolution.md` (framework fence, Go honesty, CRG vs Ledgerful
  agent metadata), `docs/Features.md`, skill. No migration; no Cargo version bump.
  Action sticky consumer ships separately.
- **Impact edge confidence classes + summaries (0117):** Shared classifier over
  existing `resolution_status` + `evidence` yields product `confidenceClass`
  (`SCIP_BOUND` \| `RESOLVED` \| `AMBIGUOUS` \| `UNRESOLVED` \| `CAPPED` \|
  `UNKNOWN`) and always-present `confidenceSummary` counts on ImpactPacket
  `blastRadius` and change-context `blast` (minimal + standard; **no** edges on
  change-context). Hop expansion and pair-collapse share one helper; primary
  production blast split is SCIP_BOUND vs RESOLVED. Bound-callee ceiling:
  production hop-1 blast lists only non-null callees, so AMBIGUOUS/UNRESOLVED
  stay off the live punchlist (they remain index statuses). Docs:
  `docs/Call-Resolution.md`, `docs/agent-output-contract.md`. No migration; no
  Cargo version bump.
- **Team Sync low-friction ops (0113) — Available (opt-in shared-folder v1):**
  - `ledgerful sync setup` readiness checklist + Next command (never enables, never
    prompts for secret); `setup --enable` strict refuse matrix (init + ≥1 peer +
    `SyncTarget::parse` OK + bounded target reachable) with sibling `config.toml.bak`
    before mutate; pure camelCase `--json` (`schemaVersion: 1`).
  - `sync status` readiness + next-action + target reachable + **Quarantined (this
    device)**; all `dir://` paths via `SyncTarget::parse` (fixes Windows
    `dir:///C:/…` inbox/outbox lie).
  - Docs: ≤15 min two-person setup card (explicit two-way pairing), password-manager
    secret distribution + rotation, dual-purpose secret (MAC+AEAD), local FDE note,
    NAS hang honesty, schedule display-only + secret-manager recipe.
  - Doctor enabled-incomplete findings point at `sync setup`. Init secret uses
    `Zeroizing<String>`; run/init share `prompt_password` UX.
  - **Available decision:** opt-in shared-folder v1 only (not default-on, not cloud,
    not CRDT). Label flipped in docs/Features/dual skill/clap help.
- **MCP agent platform install (0116):** `ledgerful mcp install|uninstall|status`
  for Top-N hosts only (`claude-code`, `cursor`, `codex`, `copilot`). Merge-only
  host config wiring (JSONC + Codex TOML), launcher `auto|path|npx` (PATH binary
  preferred; Windows `npx.cmd`), sibling `.bak` + atomic write, dry-run/`--json`,
  host-trust honesty (written ≠ connected). Bare `ledgerful mcp` / `mcp serve`
  still starts the stdio server; install/uninstall/status are human unless
  `--json`. Skill/docs teach install and list `change_context` first among MCP
  tools. No version bump.
- **Change-set test gaps (0115 engine):** Shared structural test-gap library
  (`impact/enrichment/test_gaps`) with probe-first status vocabulary
  (`available` \| `empty_mapping` \| `missing_table` \| `no_source_seeds` \|
  `unavailable`), symbol vs file-mapped classification, caps (unmapped 20 /
  mappedSample 5), and always-on structural + LCOV ceiling notes. Wired into:
  - **Impact** via orchestrator (same seeds as `test_coverage`; optional
    `testGaps` on `ImpactPacket` — empty `test_coverage` vec ≠ full cover).
  - **`change-context`** deepened `testCoverage` (full report; **removed**
    “see track 0115” handoff; never bare `"empty"`).
  - **`scan --pr`** always emits `testGaps` on schema **v2** (no v3); soft-open
    read-only only (`unavailable` without creating `.ledgerful` / `ledger.db`);
    file-level path only (no `resolve_seeds` / no `init_with_layout`).
  Go `*_test.go` path heuristic in `is_test_path`. No DDL migration; no default
  fail-on-gap. Sample: `output/0115/sample-test-gaps.json`.

### Fixed

- **MCP release pin tests no longer hardcode a third engine tag:** `mcp-server/test/platform.test.js`
  uses Cargo.toml as the external SoT for `ledgerfulEngineTag` (with `releaseBaseUrl` wiring
  checks). Removes the hand-maintained `EXPECTED_ENGINE_TAG` that lagged prepare-release-cut’s
  four-file bump and failed the v0.2.4 release after full multi-OS builds. Release Gate A now
  runs `node --test test/platform.test.js` before native builds so pin drift fails in seconds.
  *(Also on the recovered `v0.2.4` tag via #103 retag.)*

## [0.2.4] - 2026-07-31

### Fixed

- **Release-cut prepare four-file invariant ignores chmod mode noise (0104 residual):**
  `prepare-release-cut.sh` counts **content** changes only (`git diff --name-only -G.`),
  so Linux CI `chmod +x` on scripts still stored as `100644` no longer fails the cut
  before push. Workflow sets `core.fileMode false` before chmod; release scripts are
  `100755` in git. Regression case in `test-prepare-release-cut.sh`.

### Added

- **Agent change-context packet (0114):** `ledgerful change-context --json` and MCP
  tool `change_context` emit a budgeted schemaVersion **1** packet composing
  in-memory impact (risk, blast **counts**, thin testCoverage), doctor sidecar
  readiness, pending ledger TXs, and a capped `readSet` with `readSetCapped` /
  `readSetTotalCandidates`. Does **not** call silent-persist impact (no
  `latest-impact.json` clobber). `--base-ref` time-travels structure only; doctor
  and ledger stay present-tense. Skill Default Workflow prefers change-context
  after doctor. See `docs/agent-output-contract.md`.
- **Team Sync secure transport and apply (0112):** extract cursor integrity (partial upsert never
  nulls `last_apply_hlc`; empty extract → `NoNewEntries` without watermark advance; tombstone
  delta filter; single signed zip from extract — run encrypts only). Transport writes **`.lfbundle`**
  with dual-read last-dot `lfbundle|gpg`; peer-scoped `IncomingBundle { peer_id, name }` identity
  through get/move; same-volume put under outbox `.tmp/` (no OS-temp EXDEV). Wired
  `max_clock_drift_seconds` (ahead-only quarantine); run/verify secrets via `Zeroizing`; verify uses
  `load_peer_keys` + self-insert. Two-layout full-crypto golden path + poison quarantine tests.
  Docs/skill honesty: consolidation works Experimental, not Available. No crypto dep majors.
  See track 0112.
- **Team Sync pairing and peer trust (0111):** real `LF-PAIR-1.<device_id>.<b64url_pub>.<b64url_tag>`
  pairing invites bound with `blake3::derive_key` + `keyed_hash` (16-byte tag, `ct_eq`); accept
  path-validates `device_id`, curve-checks with `VerifyingKey::from_bytes`, and persists
  `sync/peers/{device_id}.pub` via non-`*.pub` temp + rename. `sync pair --list` / `--revoke` /
  `--force` (re-key); mutual exclusion on invite vs list vs revoke. Fallible `load_peer_keys`
  (no panic on malformed peers); self-insert stays at apply call site. Status shows real peer
  count/ids; doctor optional `sync-enabled-no-peers` when enabled with zero peers. Pairing
  **never** sets `[sync].enabled = true`. Docs/skill mutual-pair + `init --force` re-pair honesty.
  No crypto dep majors (dalek 3 / argon2 RC / base64 0.23 declined). See track 0111.
- **Team Sync opt-in foundation (0110):** `sync` is now a **default** Cargo feature (release
  already shipped it via `--all-features`; MCP-npm remains `--no-default-features --features
  mcp,export`). Runtime stays forever opt-in (`[sync].enabled = false`; `sync init` never enables).
  Layout-aware init writes keys under `{state_dir}/sync/` and upserts SoT `sync_state.device_id`;
  disabled `sync run` explains opt-in before any secret prompt; light doctor warns only when
  enabled-but-misconfigured. Docs: `docs/team-sync.md`; skill honesty for Team Sync vs watch
  Real-time Sync. OpenAPI `SyncStatusResponse` left unchanged (CLI-first). See track 0110.
- **Index freshness policy (0107):** three-tier model documented in
  `docs/index-freshness-policy.md` — light continuous (`watch` + mega-batch safety), light
  on-demand (`--auto-index` on `search` / `ask` / `hotspots` / `dead-code` with **time-stale and
  content-hash drift-stale**, full bootstrap when never indexed / missing DB), heavy
  scheduled/explicit (`schedule` / `index --full` / `--auto-scip`). `verify --auto-index` remains
  a **scoped** `test_mapping` refresh for `--scope fast` (not the shared drift/bootstrap path).
  `scan` has no `--auto-index`. Daemon is an LSP reader, not an indexer. No idle SCIP. Watch
  skips batches ≥1000 unique paths, marks index STALE, and suggests `index --full`. Optional
  `watch.mega_batch_threshold` config.
- **Bounded structural blast radius (0106):** `impact` / `scan --impact` emit additive
  `blastRadius` (must-touch files/symbols, evidence-tagged edges, optional test hints from
  `test_mapping`). Default depth **1**; `--blast-depth 2` walks only high-confidence edges
  (RESOLVED or `scip:`) with transitive confidence (AMBIGUOUS hop-1 listed, never expanded).
  Seeds join by file+name / qualified_name (never bare name). `structural_couplings` derived
  from hop-1. Not a complete call graph; ≠ deploy `highBlastResources`. See
  `docs/Call-Resolution.md`.
- **Doctor severity + publish readiness (0109):** structured findings `block|warn|info` with
  required `category` and stable `code`. `ledgerful doctor --json` emits pure schema-v1 JSON
  (`schemaVersion` u32 `1`, `readyForPublish`, `summary`, `findings`, `environment`).
  `readyForPublish` is true iff zero **block** findings (docs/skill define dual-green:
  readiness ≠ `verify --scope fast` ≠ full CI). See `docs/doctor-severity.md`.
- **Scheduled release cut (0104):** weekday `release-cut.yml` proposes a Tier-2 release PR when
  `[Unreleased]` has content (`scripts/prepare-release-cut.sh` + pre-bump `changelog-unreleased.sh`).
  Opens `release/vX.Y.Z` with exactly four files (CHANGELOG, Cargo.toml/lock, mcp pin **and** wrapper
  patch), label `release-cut`. Merge tags the **merge commit** so `release.yml` fires. Empty Unreleased
  and an already-open cut PR are clean skips. Merge and `ai-reviewed` stay human; automation cannot
  set the review status (by design).

### Changed

- **Doctor dashboard `failures` formula (0109):** `failures = count(block) + count(warn WHERE
  category != optional)`. Optional backends (embedding/completion/SCIP/sccache/gemini) no longer
  soft-fail or penalize health. On a models-down machine this removes the historical **~−60**
  health points (`failures * 20`) while corrupt index/search still penalizes via non-optional warn.
  Additive `doctor-results.json` fields: `readyForPublish`, `block`, `warn`, `info`. Legacy
  `results: [{passed}]` readers still accepted. Human aggregate: red reserved for **block** only;
  warnings use yellow “ready for publish env · N warning(s)”.

### Fixed

- **scip-python install hint uses npm (0105):** doctor / capability messages now say
  `npm install -g @sourcegraph/scip-python` (package is not on PyPI; the old
  `pip install scip-python` hint 404'd).
- **Agent skill SCIP honesty (0105):** skill no longer advertises “compiler-grade”
  SCIP as universal. SCIP remains optional (`index --auto-scip` / `--scip`, default
  off); agents should read `scip.status` / `edges_added` under `--json`.
- **Linked worktrees share `.ledgerful` with the primary worktree (0108):** state (ledger DB,
  config, keys, reports, search index) resolves via git common-dir to the main checkout;
  submodules keep private state. Nested cwd no longer creates orphan `{subdir}/.ledgerful`.
  Override with absolute `LEDGERFUL_STATE_DIR`.
- **MCP npm channel engine pin (0101):** published `@ledgerful/mcp-server` was still shipping
  `ledgerfulEngineTag` `v0.1.9` (registry `0.1.11`, last modified 2026-07-21) while the engine
  release tag was `v0.2.3`. Republish as `0.1.12` with pin `v0.2.3`. The npm channel is now gated:
  Gate B asserts the published pin against the newest release tag; `release.yml` gains an
  `npm-publish` job (`needs: [publish]`, trusted publishing / OIDC, Node 24) so the registry
  cannot silently lag the engine again.

## [0.2.3] - 2026-07-29

> Note: 0.2.2 was prepared on 2026-07-27 but never tagged; rolled into 0.2.3.

### Added

- **Release-state gates (0098 Part A):** scheduled Gate B (`scripts/check-release-state.sh` +
  `release-state.yml`) fails when `Cargo.toml` has a dated CHANGELOG section but no matching
  remote tag; Gate A (`scripts/check-release-tag.sh`) blocks `release.yml` before any build when
  the tag disagrees with `Cargo.toml`, dated CHANGELOG, or `mcp-server` `ledgerfulEngineTag`.
  Post-publish `verify-assets` / `verify-manifests` smoke the published Linux binary `--version`
  and live tap/bucket manifests. Frontend SPA SHA is resolved at release time (record in notes).

### Changed

- **Release pipeline fail-loud (0098 Part A):** missing `MANIFEST_PUSH_TOKEN` hard-fails
  `bump-manifests` (was silent `exit 0`); intentional `WINGET_TOKEN` skip emits `::notice::`.
  Dead `workflow_dispatch` `tag` input removed — recover via
  `gh workflow run release.yml --ref vX.Y.Z`. Concurrency group on the release ref with
  `cancel-in-progress: false`.

### Fixed

- **MCP engine download pin (0098):** `mcp-server/package.json` `ledgerfulEngineTag` now tracks
  the engine release tag (`v0.2.3`). Previously pinned at `v0.1.9`, so `@ledgerful/mcp-server`
  tarballs published with engine releases `v0.2.0`/`v0.2.1` downloaded a `v0.1.9` engine on
  `postinstall` (failure only `console.warn`ed). Tests assert a literal tag and that the pin
  matches `Cargo.toml`.
- **`--open` handoff reliability (0090 follow-up):** bind the web listener **before**
  opening the browser so the SPA can load and call `POST /api/session/exchange`
  immediately. On Windows, open the handoff URL via `ShellExecuteW` so `#c=<code>`
  is not stripped (cmd `start` treats `#` as a batch comment). Optional
  `LEDGERFUL_WEB_OPEN_URL_FILE` writes the open URL for integration harnesses
  instead of launching a browser.

### Added

- **SCIP doctor hints (0095):** `doctor` reports per-language SCIP capability
  (probe, not PATH) and install commands; Go noted as upstream-exists / not
  wired. Optional accelerators are **never** put in `DoctorReport.tools` and
  do not count as doctor failures.
- **Semantic search honesty docs (0096):** `docs/Semantic-Search.md` documents
  backend/index states, `--semantic-dry-run`, and the ban on conflating
  “semantic did not run” with “no semantic matches.”
- **Agent CLI output contract (0093):** `verify --json` emits a versioned
  (`schemaVersion: 1`) machine-readable result with `ok`, `scopeRequested`,
  `scopeExecuted`, `fallbackReason`, and per-step status. Global `--quiet`/`-q`
  (and `LEDGERFUL_QUIET=1`) hide per-entry signature detail while keeping the
  aggregate. See `docs/agent-output-contract.md`.
- **`ledger status --json`:** adds `schemaVersion: 1` and sorts `pendingTxIds`
  for deterministic agent parsing.

### Changed

- **CLI output scannability (0100, user-visible defaults):**
  - `verify --signatures` is **summary-first** by default: per-entry `VALID`/`SKIP`
    lines are hidden (cli_summary layer `INFO`); use **`--verbose`** to restore
    the previous per-entry dump (`DEBUG`). `--quiet` / `LEDGERFUL_QUIET=1` stay
    equivalent to the new default for signatures. Machine mode still `WARN`.
    `INVALID` / required-`UNSIGNED` remain raw stderr and are never suppressed.
    Unknown-key per-entry status stays `VALID (unknown key)` (yellow/amber, not
    green); doctor `[sig-pin]` wording already uses the same terms.
  - `dead-code` keeps the title **Dead Code Analysis** and adds an honest-ceiling
    footer (heuristic evidence, not proof). Empty state: *"No findings above
    threshold (heuristic analysis)."* Command name and `--json` contract unchanged.
  - `doctor` prints an aggregate status line first (CRITICAL / issues / warnings /
    all-pass) and groups embedding, completion, SCIP, and sccache under
    **Optional Accelerators**. Exit still tracks `critical_count` only; partial-
    config failures stay failures (0096).
  - `search` human output emits `… and more results (use --limit N to see more)`
    when results are truncated (overfetch; no exact remaining count; no JSON fields).
  - `config --help` includes examples using real subcommands (`view`, `verify`,
    `set key=value`, `diff`).
- **SCIP augments the native index (0095, user-visible):** `--auto-scip` /
  `--scip <PATH>` no longer early-return or replace the native pipeline. SCIP
  runs once: after `build_call_graph` without `--analyze-graph`, or only inside
  `run_graph_analysis` (after `infer_services`, before centrality/KG) when
  `--analyze-graph` is set. It adds reference edges onto **native** symbol ids
  with `evidence=scip:ref`. Detection is a base-exe `--version` capability
  probe (rustup shims resolve unavailable). Process policy uses the configured
  verify allow/deny list. `index --json` always includes a `scip` object with
  an explicit status (`did_not_run` / `success` / `failed`).
  **Default remains off** (`auto_scip: false` on implicit index paths).
- **Semantic readiness wire shape (0096):** `SemanticReadiness` replaces
  `endpoint_available: bool` with `backend_status` (`not_configured` /
  `unreachable` / `ready`) plus `zero_vector_count`. JSON consumers of
  `semantic_readiness` BridgeRecords should update.
- **Stream discipline for `cli_summary` (0093, user-visible):** product `info!`
  lines route to **stdout**; diagnostic `warn!`/`error!` stay on **stderr**
  (level-split writer). Machine mode (`--json`, `scan --format json`, `mcp`)
  filters the layer to `WARN` so human lines cannot corrupt JSON on stdout.
  Per-entry signature `VALID`/`SKIP` lines are demoted to `debug!` so `--quiet`
  / default can hide them while the aggregate stays at `info!`. **0100** moved
  the product default summary filter from `DEBUG` to `INFO`; use `--verbose` for
  per-entry detail. Double-emitted observe would-block / CRITICAL messages now
  emit once via `cli_summary` only.
- **Machine mode silences normal_layer progress INFO (0093 R1):** under `--json`
  / machine mode the non-`cli_summary` EnvFilter is raised to `WARN`, so a
  successful `verify --json` has empty stderr. `WARN`/`ERROR` still pass.
  `verify --json` rejects combination with `--signatures` / `--chain` /
  `--against-export` (same pattern as `--health` / `--dry-run`). CI prediction
  `println!` tables are gated on `suppress_human_output`.

### Fixed

- **CLI output defects (0099):** four incorrect CLI surfaces:
  - `index --check` now prints a human status on success (was silent); the
    human report is no longer nested inside the `--json` branch, so
    `--json` stdout is a single parseable document and warnings go to stderr.
  - `index --check --strict` on a stale index prints its reason on **stderr**
    before exiting 1 (was a silent CI-gate failure).
  - Search snippets no longer round-trip through HTML: `&&` and quotes render
    as plain text (not `&amp;&amp;` / `&quot;`), raw `\x1b` literals are gone
    from the engine, and hybrid `search --json` `content` is plain (no
    escapes or entities). Human search still applies ungated `owo_colors`
    emphasis like its neighbours — **piped colour gating is a separate track**
    (spec §2.4; `if_supports_color` remains unused repo-wide).
  - `endpoints` Auth column parses `Option<Vec<String>>` and shows human text
    (e.g. `secured`) instead of raw JSON like `["secured"]`.
- **SCIP exclusive call sites + always re-apply (0095 review):** with
  `--analyze-graph`, SCIP runs only inside `run_graph_analysis` (not also in
  `execute_main_mode`). Requested augment always re-applies edges (idempotent);
  hash is audit-only, not a skip gate. Precedence matches `(caller, callee)`
  regardless of `call_kind` so native `METHOD_CALL` edges upgrade to
  `evidence=scip:ref` without duplicates.
- **SCIP no longer writes `project_symbols` (0095, user-visible):** the old
  ingest path wrote external/stdlib symbols into local files, used 0-based
  lines against 1-based native rows, and kept the last occurrence's range.
  SCIP now only contributes `structural_edges` via a definition→native
  resolver. `scip_indices` is cleared with other project tables so staleness
  cannot outlive wiped rows. Fresh-clone `--auto-scip` produces a complete
  native index (native floor first).
- **Semantic search honesty (0096, user-visible):** with no embedding backend
  configured, `index --semantic` **refuses** instead of fabricating and storing
  all-zero vectors. `vector_store.index_chunks` rejects zero-length and
  all-zero embeddings. `search --semantic` distinguishes not-configured /
  unreachable / ready+empty (and never recommends `index --semantic` when
  unconfigured). The broken interactive “run index --semantic?” prompt (which
  ran non-semantic incremental) is removed in favour of explicit warnings.
  `doctor` no longer reports a healthy backend for partial config (model name
  set, URL empty). Pre-existing zero-vector rows are detected and reported,
  never auto-deleted; query paths exclude zero-magnitude stored vectors.
  See `docs/Semantic-Search.md`.
- **Legacy migration completion (0094):** state-dir rename now also ensures
  `.ledgerful/` is gitignored (anchoring-aware equivalence so `/.ledgerful/`
  already counts), emits a one-line migration record, and no longer leaves
  state un-ignored. `hook_repair` normalizes legacy gate markers, covers
  `scan` invocations, two-tier de-duplicates dual-marker hooks, and never
  reports a hook as repaired while a retired-binary invocation remains.
  Hook discovery honours `core.hooksPath` and linked-worktree `commondir`,
  refuses outside-repo rewrites, and re-detects husky on the resolved path.
  Config load warns on parse failure (no silent defaults); unknown keys are
  reported via `serde_ignored` through `doctor` (no `deny_unknown_fields`).
  `doctor` reports all four residue surfaces as WARNINGs with remediation
  (`ledgerful update --repair-hooks`). See `docs/installation.md`
  ("Migrating from ChangeGuard").

### Added

- **Module + import binding resolution (0092 Part 1):** per-file `file_bindings`
  table (m54) stores bound names from Rust `use`/`mod`, TypeScript imports, and
  Python imports (aliases and list forms expanded; wildcards non-enumerable).
  Module paths are derived from source layout (`src/platform/urn.rs` →
  `crate::platform::urn`). Shared `resolve_callee` gains a higher-precedence arm
  for `crate::`/`self::`/`super::` and first-segment-local callees **only when an
  enumerable binding proves locality** — so `pub mod fs;` + `fs::write` may
  resolve locally while `use std::fs;` + `fs::write` stays `UNRESOLVED`. Full and
  incremental index paths share the arm (DoD-6). Package-root manifests (Part 2)
  declined by default (single-crate repo, no multi-package fixture). See
  `docs/Call-Resolution.md`. **Measured on this repo (clean full reindex):**
  `crate`/`self`/`super`-rooted UNRESOLVED **840→226 (−614)**; third-party bare
  names (`unwrap`/`join`/`to_string`/`clone`/`expect`) stay at **0 RESOLVED**;
  all observed `fs.*` edges stay UNRESOLVED. Net RESOLVED count can fall when
  DoD-4 demotes false name-only matches — that is correct, not a quality score.
  **Behaviour change:** path-qualified local edges and external-proven first
  segments both move `callee_symbol_id` / status, so **dead-code, centrality, and
  coupling outputs can move**.

- **TypeScript + Python function signature extraction (0091 Part B):** extractors
  write `metadata.signature` / `metadata.signatureShape` for `.ts`/`.tsx`/`.js`/
  `.jsx`/`.py`, so `SignatureDeltaProvider` no longer silently no-ops on those
  languages. Python covers the full parameter grammar (typed/default/variadic/
  `/`/`*` separators as modifiers, binding-decorator allowlist). TypeScript
  covers existing forms plus query widening: interface/abstract
  `method_signature`, `function_signature`, and **named** arrows only
  (`variable_declarator`, class field, `export default` → path-qualified
  `{path.dots}.default`, e.g. `src.foo.index.default`). Anonymous arrows are
  skipped. `.tsx`/`.jsx` symbol parse uses `LANGUAGE_TSX`. See
  `docs/Signature-Diff.md`.

### Changed

- **TypeScript symbol population (0091 behaviour change):** query widening adds
  interface methods, declare-function signatures, and named arrows to
  `project_symbols`. **Dead-code, centrality, and coupling outputs can move**
  for TypeScript/JavaScript trees. Python is metadata-only (no new symbols).

- **Call-graph resolution precision (0089 Parts A+B):** shared `resolve_callee`
  for full and incremental index paths. Candidates restricted to callable kinds
  (`Function`, `Method`); same-file preference on bare-name collisions; higher-
  precedence `qualified_name` match (`Foo::new` / `Foo.new` → `Foo.new`).
  Python/TypeScript methods emit `Class.method` QNs; member calls store dotted
  `receiver.field` so external forms like `json.loads` / `axios.get` no longer
  false-resolve to a unique local bare name. Package-root import mapping
  (Part C) is deferred to track 0092. See `docs/Call-Resolution.md`.
  **Behaviour change:** more (or fewer) edges get a non-null `callee_symbol_id`,
  so **dead-code, centrality, and coupling outputs move** — ambiguous edges that
  previously dropped out of those analyses may now resolve, and fabricated
  external→local edges are removed.

### Added

- **Function signature extraction + signature-changed impact risk (0088 Part A):**
  tree-sitter extractors for Rust and Go write `metadata.signature` /
  `metadata.signatureShape` (arity, ordered types, return, behavioural modifiers;
  names excluded from the shape). `signature_hash` is derived from the shape via
  blake3 in `symbol_to_project_symbol`. Coverage widened to Rust trait method
  declarations (`function_signature_item`) and Go interface methods
  (`method_elem` in pinned tree-sitter-go 0.25). New `SignatureDeltaProvider`
  compares working tree vs HEAD via **gix** (no raw `git` subprocess) and emits
  `signatureDeltas` on the impact packet. Shape changes raise a distinct risk
  reason (`Signature changed: …`); renames are cosmetic (recorded, not scored).
  TypeScript/Python extractors deferred to Part B. See `docs/Signature-Diff.md`.

## [0.2.1] - 2026-07-26

### Added

- **PR scan schema v2 + index-free history signals (0086):** `scan --pr`
  reports now emit `schemaVersion: 2` with per-change `churn`, optional
  `lastCommitAt`, and `isSensitive`, plus report-level `historyWindowCommits`
  / `historyTruncated` from a bounded first-parent walk (no index, no network,
  no author names). Optional `headHash` / `branchName` omit when unknown
  (never serialize as JSON `null`) so detached-HEAD CI checkouts validate
  cleanly. `analysisWarnings` is documented as reserved (still always `[]`).
- **Authenticated SSE push channel (0085 engine):** `GET /api/events` streams
  narrow `DaemonEvent` snapshots (`pendingTransactions`, `unauditedDrift`,
  `indexReady`, `graphReady`) over Server-Sent Events with Bearer auth (no
  query token). A change detector polls SQLite `PRAGMA data_version` every
  500 ms in autocommit and publishes only on cross-process ledger commits;
  streams terminate on graceful shutdown so Ctrl+C does not hang with a live
  dashboard tab. See `coordination.md` §3.2.
- **Embedded dashboard refresh:** release embeds `ledgerful-frontend` at
  `91dd039` (includes 0085 SSE client + SPA session/routing fixes from FE
  PRs #29/#30).

### Fixed

- **SPA `--spa-dir` static assets (PR #67):** missing `/_next/*` under a custom
  SPA directory no longer 404 incorrectly when serving an external export.

## [0.2.0] - 2026-07-25

### Added

- **Go structural language support (0084):** `Language::Go` reaches Python-equivalent
  structural-indexing depth — symbols (funcs, receiver-qualified methods, structs,
  interfaces), call graph (same-package resolved, cross-package `Unresolved`),
  complexity/hotspots scoring (including anonymous `func_literal` closures),
  `net/http`/Gin route detection, `json`-tagged struct data models, and
  `log/slog`/`errors.Is`/`errors.As` observability detection. Receiver methods
  carry a qualified `TypeName.MethodName` symbol name.
- **Crypto v2 provenance signing basis + trusted-key pin (0072):** new commits
  sign a frozen v2 payload binding full provenance (entity/author/risk/origin/
  change_type/entry_type/is_breaking/related_tickets, plus v1 fields).
  Dual-verify by stored `sig_version` (schema m53). Trusted-key pin,
  `min_sig_version`, `--strict-signatures`, new `doctor` checks, and
  `enforce-init --require-signing` auto-pin for existing installs. Distinct
  verify exit code `UNSIGNED=3`.
- **Daemon auth fail-closed + rate limiting (0078):** fail-closed token
  resolution/comparison, `--spa-dir` containment, peer allowlist, bounded
  per-peer rate limiting on `ConnectInfo`, reduced token exposure
  (`--print-token=false` file path). Auth failure frozen at `403`.
- **Default-strict process policy (0079):** `ProcessPolicy` now defaults to
  `strict: true` with a populated built-in toolchain allowlist (was
  permissive-by-default); config allowlist entries extend rather than replace
  the built-in set; `allow_shell_steps` gate scoped to config-declared steps
  only, with shell-chain inner-command inspection (not just the `cmd`/`sh`
  wrapper); shared `exec::grouped` process-group kill; `shlex`-based schedule
  quoting; `GIT_BINARY` absolute-path validation + git subprocess env
  hardening (`GIT_EXEC_PATH`/`GIT_CONFIG_*`/`GIT_SSH_COMMAND` stripped).
- **Daemon SPA security headers + hash CSP (0081 engine slice):** the local
  web daemon now serves a full security header set (hash-based CSP,
  `X-Content-Type-Options`, frame/referrer/permissions policy) on SPA
  document paths, mirroring the frontend's static-host headers; vendored
  script-hash manifest for the shipped SPA, optional `--spa-dir` sidecar
  manifest with a logged, testable `fallback_reason` when hashes are absent.
- **Telemetry ingest token header (0077):** usage-flush POSTs now carry
  `X-Ledgerful-Telemetry-Token` so the ingest edge function can stage
  optional→required auth without silently dropping telemetry from older
  clients. Default token is public/bar-raising (open CLI); override via
  `LEDGERFUL_USAGE_TOKEN`. Silent-fail and opt-out-sends-nothing preserved.
- **Golden-path demo cryptographic proof (0070):** the automated `demo` path
  now runs real signature+chain and against-export verification so a
  first-run skeptic sees `CRYPTO VALID`, not test-suite noise; `verify
  --scope fast` demoted to quiet optional checks; new
  [docs/golden-path.md](docs/golden-path.md) single-source narration.
- Local self-timing facility: `ledgerful timings` surfaces which of *your*
  commands is slow (outer summaries, inner spans, collapsed flame stacks,
  `--explain`), with default-on capture, opt-out via `timings --opt-out`, and
  strict privacy (no paths/argv values/network). See
  [docs/self-timing.md](docs/self-timing.md).
- **Enforce lifecycle integrity (0074):** promote failure under enforce retains
  PENDING+sidecar (`promote_failed`); shared GC policy never deletes promote-fail
  / HEAD-matching orphans; `ledger recover-orphan --promote|--abandon`; doctor
  CRITICAL codes `PROMOTE_ORPHAN`, `HEAD_UNCOVERED`, `INTENT_NEVER_UNDER_ENFORCE`;
  `ledger status --exit-code` HEAD-uncovered / promote-orphan signals with
  observe opt-in `--strict-observe-signal` (exit 2). See
  [docs/lifecycle-integrity.md](docs/lifecycle-integrity.md).
- **MCP cloud-egress hard-fail (0073):** `CloudPolicy::Forbidden` propagates via
  spawn env `LEDGERFUL_CLOUD_POLICY=forbidden` on every MCP tool child (unless
  host `LEDGERFUL_MCP_ALLOW_CLOUD_EGRESS=1|true`) plus `LEDGERFUL_NON_INTERACTIVE=1`.
  Under Forbidden: provider chain truncates to Local-only, `complete*` skips all
  cloud fallbacks, direct Gemini is blocked, structured error
  `cloud_policy_forbidden` names the opt-in. Universal `sanitize_for_egress`,
  DATA-fence for retrieved chunks, bridge `provider_command` allowlist
  (`ai-brains` only), MCP `search` `--` separator (RT-A4).

### Changed

- Post-commit promote no longer sets `Verified`/`ManualInspection` (phantom
  green). Non-TRIVIAL promote → `Unverified`; only bound `verify --tx-id` sets
  `Verified`. Export `Verified→PASS` mapping unchanged but no longer fed by
  promote phantoms.
- **Honesty correction (0031 residual):** Track 0031 claimed MCP `ask`
  `--backend local` made cloud egress "explicit/opt-in on every path including
  MCP." That was incomplete — `--backend local` only reordered the provider
  chain; cloud fallbacks inside local completion and priority tails still
  egressed. **0073** closes that gap with process-level Forbidden policy.
  Interactive CLI `ask --backend local` remains **Allowed-with-fallback**
  (human operator path); only MCP spawn / explicit Forbidden forces zero-cloud.
- MCP `ask` tool blurb documents Forbidden + host opt-in (not "forces local"
  alone).
- **Install docs truth (0068):** Homebrew/Scoop install docs and PATH FAQ
  corrected to match actual installer behavior; new `install_docs_truth`
  guard catches future drift. Engine's dogfood PR-scan workflow SHA-pinned
  to `ledgerful-action@2c8dacbc`.

### Security

- **Public ledger verifier XSS fix (0075):** the export-public verifier
  template's row/status rendering replaced `innerHTML` sinks with
  `createElement`/`textContent`, closing a DOM-XSS path via malicious
  free-text ledger fields. Signature verification basis (`VERIFY-ON-RAW`)
  is unaffected — this is a rendering fix, not a crypto change.
- **Offline network honesty + gitleaks pin + PAT-out-of-URL (0082 engine
  slice):** `LEDGERFUL_NO_NETWORK` is now honored *before* AI-reachability
  probes run (previously only gated the request itself); CI's `gitleaks`
  step digest-pinned to match the frontend's pin (`v8.30.1@sha256:...`);
  release automation's package-manager-manifest push now authenticates via
  `gh auth setup-git` instead of embedding `MANIFEST_PUSH_TOKEN` directly in
  a git remote URL.
- **0073 residuals (not closed here):** RT-A5 tool *results* are not
  secret-redacted (MCP can still leak repo secrets to the agent); RT-A7 full
  semantic-extract cloud closure beyond Forbidden-env paths; RT-A8 tool DoS /
  limit clamps; Forbidden blocks known cloud providers, not arbitrary
  non-loopback HTTP to a misconfigured local `base_url`.

## [0.1.8] - 2026-07-12

### Added

- `ledger re-sign` command: audited key-repair for invalid ledger signatures
  (`--dry-run`, `--yes`, `--tx`, `--all-invalid`), WAL-safe backup with
  integrity check, batch MAINTENANCE ledger entry.
- `export evidence --profile soc2` CLI command: SOC2 evidence ZIP export
  outside the `web` feature (new `export` cargo feature).
- `demo` command: synthetic repo driven through the real hook flow with
  ephemeral demo-local keypair, DEMO-marked on every surface.
- Ledger chain hash: additive `prev_hash` linkage + signed `chain_head` table.
  `verify --signatures --chain` validates end-to-end, fails-closed on
  downgrade. `verify --against-export <path>` detects rollback/tail-truncation.
  SOC2 export includes `chain_head.json`.
- Observe/enforce gate mode: `gate.mode = observe | enforce` in config
  (default observe). `init` → observe, `init --enforce` → enforce, `gate mode`
  transitions write signed MAINTENANCE entry. `observed` metadata marker on
  entries with warned conditions.
- `GET /api/trends?days=N` endpoint: cached daily rollup of hotspot scores
  (`project_trend_days` table, migration m49), populated incrementally by
  post-commit hook.
- Per-file diff stats: `changed_files.additions`/`deletions` populated at
  commit time via `git show --numstat` (rename-aware, committed-diff basis).
  `is_binary` flag for binary files. `ChangedFile` wire type now nullable.
- OpenAPI contract gap closure: `/api/sync/status` in schema (unconditional,
  501 no-sync fallback), `snapshot.recent_changes` typed as `Vec<ChangeResponse>`,
  `snapshot.top_hotspots` typed as full `HotspotResponse`.
- Supply-chain attestation pipeline: CycloneDX SBOM (engine + MCP npm),
  cosign keyless signing, SLSA build-provenance via `actions/attest`, SBOM
  attestation via `actions/attest-sbom`, `cargo auditable` embedded deps.
  Phase 3 attestations gated on public/Enterprise repo.
- `--tx-id` flag on `verify`: auto-bind via `COMMIT_EDITMSG` when inside a
  live commit hook. `/api/ledger/:txId` now returns real `tests_run`/`flakes`
  from bound verification runs.
- Hotspot DTO enrichment: `lastTouchedAt`, `contributor`, `changeCount`,
  `rank` via `project_files` (migration m47).
- Entity fallback: `"(uncategorized)"` substitution at JSON-serialization
  for federated/sibling entries with empty `entity`.
- `validation_warnings` on `/api/projects` for stale siblings.
- Unexposed commands wired: `ledger resume`, `ledger export-provenance`,
  `ledger hook-repair`, `ledgerful openapi` (CLI dev-tooling).
- CLI ergonomics: quiet-by-default commit path via `tracing` target routing
  (`cli_summary`), proactive sidecar GC, softer `ledger status` UI.
- Scan reliability config: `federation.scan_exclusions`, `sync_timeout_secs`,
  `scan_file_budget`, `scan_timeout_secs` (all serde-defaulted).
- AI/agent boundary security: MCP `ask` forces `--backend local` unless
  `LEDGERFUL_MCP_ALLOW_CLOUD_EGRESS=1`; `--` separator prevents flag injection;
  LLM JSON parsing verify-before-trust with bounds.
- God-file refactoring: 6 HIGH-severity files split into focused submodules
  (web/types, server/, api/, ask/, index/, config/, storage/).

### Changed

- `impact` graceful degradation: first-byte timeout (15s), bounded retries,
  deterministic output + `analysis_warnings` when model unavailable.
- `federate export` gets per-sibling timeout (30s) + process-group kill;
  `scan_dependency_dir` gets file-count budget (5000).
- `fetch_changed_files` now uses shared per-file numstat parser
  (`src/git/numstat.rs`), rename-aware, committed-diff basis.
- Hotspot risk thresholds use log scale (4.0/3.0/2.0), not 0–100.

### Fixed

- `cozodb_integrity` test serialized with `#[serial(test)]` (resource
  contention, not a concurrency bug).
- `impact` no longer stalls ~10 min when completion model is unreachable.
- Ed25519 private key file renamed from `private.pem` to `private.key`
  (active one-time migrate).
- `memmap2 0.9.10` → `0.9.11` patched (tantivy/gix path).
- `crossbeam-epoch 0.9.18` → `0.9.20` (RUSTSEC-2026-0204).

### Security

- Daemon hardening: host-header validation (DNS-rebinding defense), CORS
  tightened to exact loopback origin, token moved to `Authorization` header,
  CSP header added, rate-limit on auth-failure paths.
- Crypto adversarial review: XChaCha20-Poly1305 upgrade, AAD binding, token
  leak fix, shell-exec opt-in, symlink-aware path containment,
  verify-before-deserialize, input size caps, proptest path fuzz.
- `SECURITY.md` with responsible disclosure policy, supported versions,
  response timelines, scoped safe-harbor.
- `responsible disclosure` channels (email + GitHub private vuln reporting).
- Supply-chain posture section in `SECURITY.md` with cosign/attestation
  verify commands and honest gaps.

## [0.1.6] - 2026-06-28

### First release

Ledgerful v0.1.6 is the first tagged release. It is the first build under the
Ledgerful name (renamed and relicensed from the prior internal project).

### Added

- CLI binary `ledgerful` (with `ldg` alias) for local-first change intelligence
  and transactional provenance.
- Core command surface: `init`, `setup`, `doctor`, `status`, `config`, `scan`,
  `watch`, `index`, `search`, `ask`, `impact`, `verify`, `hotspots`, `audit`,
  `dead-code`, `endpoints`, `data-models`, `services`, `dependencies`,
  `observability`, `security`, `federate`, `bridge`, `ledger`, `viz`, `intent`,
  `schedule`, `reset`, `update`, and `tests`.
- Ledger subsystem for transactional architectural memory: `start`, `commit`,
  `rollback`, `atomic`, `status`, `register`, `stack`, `search`, `audit`, `adr`,
  `reconcile`, and `graph`.
- Deterministic impact packets and risk summaries via `impact`, including
  symbols, imports, runtime usage, complexity, temporal coupling, hotspots, CI
  predictions, and federated impact.
- Predictive verification via `verify` with Bayesian failure probability
  ordering, structural impact, temporal coupling, and CI predictions.
- Sub-millisecond regex codebase search via Tantivy trigrams and ranked BM25
  queries (`search`), plus optional semantic search through `index --semantic`.
- `ask` command for Gemini or local-LLM-assisted analysis, suggestions, patch
  review, and narrative reporting.
- Optional LSP daemon (`ledgerful daemon`) behind the `daemon` Cargo feature.
- Optional knowledge graph visualization server (`ledgerful viz-server`) behind
  the `viz-server` feature.
- Optional embedded local web dashboard (`ledgerful web`) behind the `web`
  feature, with token-authenticated access and background serving on Unix and
  Windows.
- MCP stdio server (`ledgerful mcp`) behind the `mcp` feature, plus the
  `@ledgerful/mcp-server` npm wrapper for AI-agent integration.
- Optional sync subsystem (`ledgerful sync`) behind the `sync` feature.
- Optional usage metrics collection (`ledgerful usage`) behind the
  `usage-metrics` feature.
- `.ledgerful/` local state layout with config, rules, reports, and SQLite/Cozo
  knowledge graph state.
- Multi-OS release pipeline building Linux x86_64, macOS Intel, macOS ARM64, and
  Windows x86_64 archives with SHA256 checksums, plus the MCP npm package.

### Known limitations

- The repository is currently private; public download paths will be proven in a
  follow-up track.
- The embedded web SPA is produced by a separate private repository and bundled
  at release build time.
- The MCP npm wrapper downloads its matching release binary from GitHub on first
  install.
