# Breaking And Compatibility Notes

This document tracks dependency and project-level compatibility concerns for the current Ledgerful implementation.

## Summary Table

| Dependency / Area | Current Version / Status | Compatibility Notes | Impact |
| :--- | :--- | :--- | :--- |
| **thiserror** | 2.0.x | v2 removed some raw-identifier formatting behavior. | Low |
| **rusqlite** | 0.40.2 | Tight statement validation; unsigned integer SQL conversions are not default. | Moderate |
| **clap** | 4.6.1 | v4 stable; v5 remains future work. | Low |
| **miette** | 7.6.0 | v7 stable. | Low |
| **tree-sitter** | 0.26.8 | Parser family must be upgraded together. | Moderate |
| **gix** | 0.84.0 | High-churn pre-1.0 API. | Moderate |
| **notify-debouncer-full** | 0.7.0 | Watch behavior is platform-sensitive. | Low |
| **tower-lsp-server** | 0.23.0 | Optional daemon feature; uses `ls-types` and native async trait methods. | Moderate |
| **Ledgerful state** | Phase 2 schema | Adds symbol complexity, federated links, federated dependencies, and richer reports. | Moderate |

## Project-Level Changes

### Calls behind a typed field of TypeScript are linked (0912)

In TypeScript, a method called on what a field holds, as `ctx.location.child()` or after
`({ location }: Ctx)`, is now linked to the class or interface that the written type of the field
names.

- A changed method can have more callers, and so larger `riskReasons`, blast radius and more
  chosen tests. `dead-code` can take such a method as used.
- A link that was there before stays as it was.
- The index has new rows (`#field:`, `#fieldas:`) for the types of a file.
- The next `ledgerful index --incremental` reads the script and Python files again and builds
  the call graph anew. A call graph built by an older release reads as `incomplete` until it is
  built again. No migration and no `schemaVersion` change.

What is linked and what is not: `docs/Call-Resolution.md`, "A method called on what a field
holds in TypeScript".

### Calls on an imported object are linked (0911)

A method called on an object that another module of the project makes once, as
`from log import logger` then `logger.info(..)`, is now linked to the method of its class, in
Python, TypeScript and JavaScript.

- A changed method can have more callers, and so larger `riskReasons`, blast radius and more
  chosen tests. `dead-code` can take such a method as used.
- A link that was there before stays as it was.
- The next `ledgerful index --incremental` reads the script and Python files again and builds
  the call graph anew. A call graph built by an older release reads as `incomplete` until it is
  built again. No migration and no `schemaVersion` change.

What is linked and what is not: `docs/Call-Resolution.md`, "A method called on an imported
object".

### TypeScript return types and typed variables say the class (0907)

In TypeScript, a method called on what a function returns is now linked to the class or interface that the written return type names, through rows of calls and `this`, and a variable with a written type is that type also when it is assigned again. In TypeScript and JavaScript, a method called on a construction, a call or a literal is no longer linked to the only method of the project with the name.

- **Links can go away.** The old link was a guess by the name, and was wrong where the object came from elsewhere, such as `new Foreign().run()` or `new this.ctor()`. A true link is gone too where the code does not say the class: a function without a written return type, which includes every function of JavaScript, and behind the fifth call of a longer row. Such a method can have fewer callers, and smaller `riskReasons`, blast radius and chosen tests.
- A changed method can name more callers where a return type or a variable type now says its class.
- `dead-code` does not list a method that only such a link kept in use while the call stands in the code, as the call has no known target.
- The next `ledgerful index --incremental` reads the script and Python files again and builds the call graph anew. A call graph built by an older release reads as `incomplete` until it is built again. No migration and no `schemaVersion` change.

What is linked and what is not: `docs/Call-Resolution.md`, "Written types in TypeScript".

### A Python method called on a call or a literal goes by its class only (0908)

In Python, a row of calls such as `Search().rank(1).where(2)` or `self.querybuilder().from_(t)` is now followed call by call, through constructions and written return types. A method called on a call, a construction or a literal is no longer linked to the only method of the project with the name.

- **Links can go away.** The old link was a guess by the name, and was wrong where the object came from outside the project, such as `Query().where(1)` of a package. A true link is gone too where the code does not say the class: a function without a return type, `cls()`, `type(self)()`, a decorated class, a row that starts at `super()`; and behind the fifth call of a longer row. Such a method can have fewer callers, and smaller `riskReasons`, blast radius and chosen tests.
- `dead-code` no longer counts a use for a method that only such a link kept in use. It is not listed while the call stands in the code, as the call has no known target (0909).
- `self.run()` is no longer linked to a method above an imported base class that gives the name another value, such as `run = None`.
- A row that is followed can add callers, and replaces `AMBIGUOUS` or `UNRESOLVED` rows.
- The next `ledgerful index --incremental` reads the script and Python files again and builds the call graph anew. A call graph built by an older release reads as `incomplete` until it is built again. No migration and no `schemaVersion` change.

What is linked and what is not: `docs/Call-Resolution.md`, "A row of calls in Python".

### Python classes with several bases ask all of them in Python's order (0906)

In Python, `self.name()` and `cls.name()` in a method, and a call on an object of a class or on the class, now find a method through all bases in the order that Python computes (C3), also imported ones and those above them, and through a base written as `lib.Base`. Before, only the first of several bases was asked, and a base with a dot not at all.

- A changed method can name more callers. `riskReasons`, the blast radius and the chosen tests can grow.
- A link that a call already had stays. The new order is asked only where there was no target.
- The next `ledgerful index --incremental` reads the script and Python files again and builds the call graph anew. A call graph built by an older release reads as `incomplete` until it is built again. No migration and no `schemaVersion` change.

What is linked and what is not: `docs/Call-Resolution.md`, "Python classes with several bases".

### A Python variable that is bound again is followed (0905)

In Python, a method called on a variable with several bindings now has a target when each binding leads to the same method, as `coll = client.create_collection("a")`, later `coll = client.get_collection("a")`, or `kit = None` then `if x: kit = Kit()`. A class with `@runtime_checkable` or `metaclass=ABCMeta` is now read as one without. Before, these had none.

- A changed method or constructor can name more callers. `riskReasons`, the blast radius and the chosen tests can grow.
- A call that makes an object of a class with `metaclass=ABCMeta` or `@runtime_checkable`, or of a class below one, is linked by the rules of any class, to its constructor or to the class. `Sub()` of a class below one could have the class as its target and can now have the constructor that it inherits.
- The next `ledgerful index --incremental` reads the script and Python files again and builds the call graph anew. A call graph built by an older release reads as `incomplete` until it is built again. No migration and no `schemaVersion` change.

What is linked and what is not: `docs/Call-Resolution.md`, "A Python variable with several bindings".

### A Python class named through its module is followed (0904)

In Python, `kit = lib.Kit()` then `kit.run()`, `lib.Kit().run()`, and a written type such as `lib.Kit` (also in quotes, `| None`, `Optional[..]`, `lib.Kit[T]`, and as a return type) now have `Kit.run` as their target when `lib` is a module that the file imports. Before, these had none.

- A changed method can name more callers. `riskReasons`, the blast radius and the chosen tests can grow.
- A call that had a target can have another one in two cases, both by the rules of a plain name. `kit: Base = lib.Kit()` now goes to `Kit.run`, not to `Base.run`. `kit: lib.Base = source.get()` now goes to `Base.run` of the written type, not to the class of the return type of `get`.
- The next `ledgerful index --incremental` reads the Python files again and builds the call graph anew. A call graph built by an older release reads as `incomplete` until it is built again. No migration and no `schemaVersion` change.

What is linked and what is not: `docs/Call-Resolution.md`, "A class behind its module".

### What a Python function returns is followed (0903)

In Python, `coll = client.create_collection("a")` then `coll.add(..)` now has `Collection.add` as its target when `create_collection` is written `-> Collection`. Before, it had none. This holds for functions and methods of the project, also with `await`, `Self` and up to five calls in a row.

- A changed method can name more callers. `riskReasons`, the blast radius and the chosen tests can grow.
- No call that had a target has another one.
- A decorator other than `property`, `cached_property`, `contextmanager` and `asynccontextmanager` is taken to keep the written return type.
- The next `ledgerful index --incremental` reads the Python files again and builds the call graph anew. A call graph built by an older release reads as `incomplete` until it is built again. No migration and no `schemaVersion` change.

What is linked and what is not: `docs/Call-Resolution.md`, "A method called on what a function returns".

### More Python constructors are linked (0902)

A call that makes an object of a Python class now reaches the constructor that Python runs in more cases. Before, most of these had no target.

- `Kit()` of a class with `__new__` and no `__init__` has `__new__` as its target, and so has a class below it in the calling file. With both in one class it stays `__init__`. An imported class that declares neither keeps the class as its target.
- `Kit()` of a `dataclass`, `total_ordering` or `final` class with a written `__init__` has that `__init__` as its target.
- A call of an enum, a class with a base whose name ends with `Enum` or is `Flag` or `IntFlag`, or a class below one in the same file, no longer has its `__init__` as its target.
- A removed class with a `__new__` is told once, as `make makes Order`.
- The honesty note that no call of a removed name was found now says "a removed function or class".
- `riskReasons` and the blast radius can name more callers, or fewer.
- The next `ledgerful index --incremental` reads the Python files again and builds the call graph anew. A call graph built by an older release reads as `incomplete` until it is built again. No migration and no `schemaVersion` change.

What is linked and what is not: `docs/Call-Resolution.md`, "Constructors".

### Who makes a removed class is named (0901)

In Python, TypeScript and JavaScript, when a change removes a class, or moves it to another changed file, `change-context`, `impact` and `scan --impact` now list the functions that still make an object of it: `Order()`, `models.Order()`, `new Order()`, `new m.Order()`. Before, only the files that import it by name were told.

- A reason reads `make makes Order`. Where the class had a constructor, it read `make calls __init__` or `make calls constructor` with an index from before the edit.
- The target of such an edge in the blast radius is the class, not its constructor. A moved class with a constructor keeps the constructor as target with an index from before the edit.
- The honesty note about these edges now says "a removed function or class".
- No command has to be run.

### Names behind `export * as` and a namespace are linked (0900)

In TypeScript and JavaScript, after `export * as util from "./util"`, `util.clean()` of a file that imports `util` now has the function `clean` as its target. `errors.make()` now has the function that the namespace `errors` exports as its target, in the same file or through an import. Before, they had none. A name that a file writes to the prototype of its class, or a field of that name, is no longer linked to a method of a class above it.

- A changed function of such a module or namespace can name more callers.
- After `Kit.prototype.run = other`, `new Kit().run()` and `this.run()` no longer go to the `run` of the base class.
- The next `ledgerful index --incremental` reads the scripts again and builds the call graph anew.

### Who makes an object of a class without a constructor is linked (0899)

`Order(3)` in Python and `new Order()` in TypeScript and JavaScript now have the class `Order` as their target when it declares no constructor, such as a dataclass or an exception. Before, they had none. A call target can therefore be a symbol of the kind `Class`.

- A changed field, base or decorator of such a class names who makes one: `Structurally coupled: make makes Order`. An edit of a method in the class does not.
- A call on an expression in Python, such as `Value().size()`, no longer goes to a plain function `size`.
- `ask`, the graph, the baseline and the dependencies between files and services hold these calls too, so their counts grow once.
- The next `ledgerful index --incremental` reads the scripts and Python files again and builds the call graph anew.

### A method that an imported class inherits is linked (0898)

`kit.run()` in Python, TypeScript and JavaScript is now linked also when the class of `kit` is imported and gets `run` from a class above it, in the same file as the class or in a further one. The same holds for `self.run()`, `this.run()` and `super().run()` in a class with an imported base. Before, these calls had no sure target, so a change of a base method could miss its callers.

- A changed method can name more callers, so `riskLevel` of `scan --impact` and `change-context` can be higher, and `dead-code` can name fewer methods.
- A few calls get another target or lose one. `new Kit().run()` went to the only other `run` of the file, of any class, and now goes to the one that `Kit` inherits. In Python a base that is imported in two ways (`try` and `except`) gives no target when the two lead to different methods.
- A written type with arguments, `Repo[User]` or `Repo<User>`, now names its class.
- `ABC`, `Generic[T]` and `Protocol`, imported from `abc`, `typing` or `typing_extensions`, no longer count as a further base. So the classes above the other base are asked too, and `Kit()` of a `class Kit(Base, ABC)` without a constructor is linked to `Base.__init__`.
- `ledgerful index --incremental` reads the script and Python files of an older index once more (`SCRIPT_FACTS`). A call graph built by an older release reads as `incomplete` until it is built again. No migration and no `schemaVersion` change.

What is linked and what is not: `docs/Call-Resolution.md`, "A method from a class above an imported one".

### An Axum route shows the prefix that another file mounts it under (0896)

For Axum, `mountPrefix` and `mountedPath` now hold the prefix of a mount in another file, such as `.nest("/api", handlers::router())` in `main.rs`. So `endpoints`, `security`, the route keys and the `Public API` risk reasons can differ from before, and `isDynamic` follows the whole path, also a prefix of the same file. Run `ledgerful index --incremental` once after the update; it reads the Rust files again. The route `/` below a prefix now has the `mountedPath` `/users`, not `/users/`, also when the same file mounts it: Axum answers only there. No migration and no `schemaVersion` change. A library caller that builds `RouteChange` by literal must add `framework`. What is followed is under "Which Axum routes are read" in `docs/Features.md`.

### A call graph of another commit (0893)

- When the commit of the index and the examined commit differ in a code file, or git cannot compare them, `blastRadius`, `readSet`, `agentSummary.mustTouchSample` and the `Structurally coupled:` risk reasons leave out callers in files that do not exist. These lists can be shorter than before.
- `analysisWarnings` of `change-context`, `impact`, `scan --impact` and `scan --pr`, and `blast.honestyNotes` of `review`, then hold one entry that names the commit of the call graph and the command `ledgerful index --incremental`. `analysisWarnings` of `scan --pr` was always `[]` before. Human output of `change-context`, `impact` and `scan --impact` prints it on standard error.
- `change-context` `freshness[]` has a new row `calls` when the index holds calls.
- Risk level rules, `completeness`, exit codes and `schemaVersion` are unchanged. A level can differ when a left out caller was the only ground for it.
- A library caller that builds `ChangeBasis` by literal must add `call_graph` and `callers_left_out`.

### Routes of a range, failure output and text fixes (0888)

- `scan --pr` and `review` read the symbols and callers of the range. With an index, `affectedFlows` (in `review`: `contracts`) can list routes where it listed none. With an index, the status is `incomplete` when the call graph or the symbols of a changed file cannot be read, also when a changed code file on disk is not as the head of the range holds it. The risk level of `scan --pr` is unchanged, and so is `schemaVersion`. The GitHub Action before the version that reads `matchKind` `inline_handler` refuses a report with such a row: update `ledgerful-action` before you pin this engine in it. It matters only in a workflow that keeps an index.
- `stdout_summary` and `stderr_summary` of a verify result hold the whole stream up to 4,000 characters. A longer one keeps its first lines, its end and the first line that reports a failure with what follows, about 4,600 characters at most; `... N lines left out ...` marks each cut. In a cut output, a line longer than 600 characters keeps its start and its end.
- `failureDetail` (text and `verify --json`) holds `stderr:` and `stdout:` sections when both streams have text, and can have many lines. Before, it was stderr alone when stderr had text.
- `verify --signatures --chain` and `--against-export --signatures` print the `Signature verification summary` line. `--against-export` adds a line `Compared with export ...`.
- `hotspots explain` lists one coupling for each other file, also in `--json` (`couplings`, `couplingsAudit`).
- The hotspots line of `session` reads `N files changed in the last 30 days (newest 50 commits at most, tests excluded, top 5)`; the number of commits is lower when `hotspots.max_commits` is.
- `ledger search`, `ledger status` and `audit` print `+`, `~`, `-`, `*`, `!` or no icon in the UTF-8 table style, where they printed characters of a "Nerd Font". Set `LEDGERFUL_NERD_FONT=1` for those characters. The ASCII style is unchanged.
- Change evidence and `attest-baseline` accept a repository whose own `.git/config` sets `user.name`, `user.email`, `user.signingkey`, `user.useConfigOnly` or `commit.gpgsign`. Before, it answered `scope-unavailable`.
- `architecture check` as text names the first ten violations below `Violations N`.

### A route shows the prefix that another file mounts it under (0889)

For Express, Fastify, FastAPI and Flask, `mountPrefix` and `mountedPath` now hold the prefix of a mount in another file, such as `app.use("/orders", ordersRouter)` in `app.js`. So `endpoints`, `security` and the route keys can differ from before, and `isDynamic` follows the whole path. A row of `affectedFlows.flows` (and of `contracts` in `review`) has the new field `mountPrefix` when the prefix is known; `pathPattern` is unchanged. The risk reasons `Public API route change`, `removal` and `route added` name the whole address, so their text differs from before for every route with a prefix. A mount in another file is taken from the indexed routes of the same router: a route of a router that has none yet shows only the prefix of its own file until the next index. A migration adds two columns and the table `route_mounts`: the first command of the new release upgrades `ledger.db` from schema 65 to 66, no command undoes it, and an older release can then not write to the project (the note on schema 65 below says what stops in that case). Run `ledgerful index --incremental` once after the update; it reads the script and Python files again. No `schemaVersion` change. What is followed is under "Which Express and Fastify routes are read" and "Which Flask and FastAPI routes are read" in `docs/Features.md`.

### Health score and hotspot level of the dashboard API (0890)

- `health_score` of `/api/projects` reads the working tree. Clean: the impact report does not count. With changes: the report counts when it was made for the current HEAD and analyzed exactly the files that are changed now (a further edit of the same files does not show); otherwise the risk is unknown and costs 40 points. Without a git repository, or when git cannot be read, the score is as before. So a `status` can change in both directions. Each request now reads the git status of the project.
- `riskLevel` of `/api/hotspots` and of the hotspots in `/api/snapshot` is at most `MEDIUM` for a file of complexity below 10 and at most `HIGH` below 20. `riskScore`, `displayScore` and `rank` are unchanged.

No migration and no `schemaVersion` change.

### Gin and `net/http` routes are read from the syntax (0883)

The handler of a Gin route is the last argument: in `r.POST("/x", auth, pay)` it is `pay`, not `auth`. `r.Handle("GET", "/x", h)` is a `gin` route `GET /x`, not a `nethttp` route with path `GET`. Routes on `Group` objects, on parameters and fields of a Gin type and from `Match` are now listed, with the prefix of the groups in `mountPrefix` and `mountedPath` and `mountProvenance` `nest`; the path of such a route can be empty. A handler that is a call is `<unknown>`, not the last word of its text. `Handle` and `HandleFunc` on an object that is not a `ServeMux` are listed only under the rules below, so `bus.Handle("created", f)` is no route. So a change can have other route reasons and another risk level. Run `ledgerful index --incremental` once after the update; it reads the Go files again. No migration and no `schemaVersion` change. The forms that are read are under "Which Gin and `net/http` routes are read" in `docs/Features.md`.

### Express and Fastify routes are read from the syntax (0884)

`endpoints`, `affectedFlows` and the route reasons of a report change for JavaScript and TypeScript. `docs/Features.md`, "Which Express and Fastify routes are read", lists the forms.

- More rows: chains of `route(path)`, `all` (`ANY`), `head`, `options`, routers under any name, Fastify `route({..})`, and arrays of paths.
- A `mountPrefix` from `use` and `register` of the same file.
- Fewer rows: an object that comes from another package (`hono`, `koa`, `axios`, `supertest`) or is something else, a path that is a name, a sum, a regular expression, a template with `${..}` or a text with a `\` escape or without a leading `/`, an object that is an attribute (`this.app.get`), and an object named `Router` that the file does not explain.
- A file that only mentions "fastify" no longer makes `app` a Fastify app.
- The handler of `users.list` is `list`. The handler of a Fastify `get(path, { handler: list })` is `list`.
- `isDynamic` now says that the path or prefix has `:` or `*`, as in the other languages. It no longer says that the handler is written in place.

Run `ledgerful index --incremental` once after the update. No migration and no `schemaVersion` change.

### Axum routes are read from the syntax (0881)

Before, the extractor searched the source text of `.route(..)`, so rows could be wrong. Now:

- A chain such as `get(list).post(create).delete(remove)` is one route per method, each with its own handler. Rows that were invented (a DELETE for `post(handlers::delete_user)`) are gone, and missing ones appear.
- `any`, `*_service`, `on(MethodFilter::..)`, `.with_state(..)` and `.layer(..)` forms give the rows that `docs/Features.md` lists, "Which Axum routes are read".
- A router written inside `nest`, or returned by a function of the same file that is only called by its plain name, has its mount prefix. A variable that is nested under two different prefixes, or merged at the root and also nested, no longer gets one.
- A method router that does not start with a routing function, and a path that is not a string literal, give no row.
- Actix builder routes are listed as `Actix`. Without a `nest`, their `mountProvenance` is `unknown`, as for Actix attributes.

The next `ledgerful index --incremental` reads all Rust files again. `endpoints`, `security boundaries`, `affectedFlows`, `Public API route change` reasons and `dead-code` can change.

### Flask and FastAPI routes are read from the syntax (0882)

Routes that were missing are now listed: a path in single quotes, a decorator over several lines, `path=` or `rule=`, `api_route`, and objects such as a `Blueprint` called `pay` or `api = FastAPI()`. A `methods=` list gives one row for each method, not the first only. `app.get` of a Flask app is `flask`, not `fastapi`. Blueprint and router prefixes of the same file are in `mountPrefix` and `mountedPath`, with `mountProvenance` `nest`. Paths with `{..}` or `<..>` are marked dynamic. In every language, two routers of one file that both have `/` are two routes in `endpoints` and `affectedFlows` when their prefixes differ; before, only one was listed. A route whose method, path or object cannot be told (an f-string, `methods=METHODS`) is no longer listed. So a change can have other route reasons and another risk level. Run `ledgerful index --incremental` once after the update; it reads all script and Python files again. No migration and no `schemaVersion` change. The forms that are read are under "Which Flask and FastAPI routes are read" in `docs/Features.md`.

### A Go function written once for each system is linked (0880)

- A call of a function that is written in several files of one package, such as `Open` in `open_unix.go` and `open_windows.go`, is now stored as `RESOLVED` with a row for each of them. Before, it was one `AMBIGUOUS` row without a target. So a change of either names its callers, `ask "who calls"` finds them, and dead code, hotspots and counts of links can change. `riskLevel` can be higher.
- A function of another package in the same folder, such as a generator with `package main`, no longer makes a call `AMBIGUOUS`. A file whose name begins with `_`, which Go never builds, is no target of a call from another file.
- The next `ledgerful index`, incremental or not, rebuilds the call graph. No migration and no `schemaVersion` change.
- A library caller that builds `ResolveResult` by literal must add `also`.

### Go aliases and `var (..)` blocks have symbols (0879)

- A package-level alias `type A = B` now has a symbol of kind `Type`, and each name of a `var (..)` block one of kind `Variable`, as a single declaration has. `_` gets no symbol as a type, variable or constant; `var _ I = x` had one before. Symbol lists and counts of a Go project change.
- A change or removal of an exported one is named in `riskReasons`, such as `Public symbol removed: Store` for `type Store = Repo`, where before only `Code outside known symbols changed` could say so. `riskLevel` can differ.
- A method call on a value of an alias or of a variable of a block follows the type, so links can change or go.
- The next `ledgerful index`, incremental or not, reads the Go files of an index of an earlier release again. Nothing else needs to be done.

### Node tests in the full plan, and a full run without tests (0878)

- Without a `test:ci` script, the automatic full plan now runs `<manager> run test` when the `test` script is exactly `node --test`, `vitest run`, `jest` or `mocha` (`mocha` only without Mocha settings and without `MOCHA_OPTIONS`). It applies to every project with a root `package.json`, also a Rust, Deno or mixed one, and wherever that plan is built: `--scope full`, a plain `verify`, `--allow-full-fallback`, the shared-infrastructure route (so also the pre-push hook on such a change), `verify --health`, MCP `verify_plan` and `init`. Such a run takes longer and can now fail. The quick check plans are unchanged. To leave tests out, list your own `[[verify.steps]]` with `verify.mode = "explicit"`.
- A passing full run of the automatic plan that ran no test prints `Verification passed: <n> checks ran, none of them is known to run tests.` and one line with what to do, not `Verification passed`. A script that matches the whole line must also match this one. Where a full run that `--scope fast` started in a Deno, Python, Go or Node project keeps the quick check's wording, `None of these checks is known to run tests.` and the line with what to do follow it (only the latter after `Only whitespace checks ran and passed`). That line now names `test` too: `No Node scripts (lint, test:ci, test or build)`. Exit codes, `ok` and the JSON are unchanged.

### Health runner, newer database and added routes (0876)

- `verify --health` prints no `Runner:` line for a project without Rust, and `runner.selected` of `verify --health --json` is `none` there. Before, both named `cargo test` or nextest. A script that reads `selected` must accept `none`. `nextestAvailable` and `preferNextest` are unchanged.
- Where a ledger table is missing or cannot be read in a database that a newer Ledgerful upgraded, `ledger status`, `change-context` and the MCP tools `ledger_status` and `change_context` give the text for a newer database. Before, `ledger status` printed only `no such table`, and the others gave the advice for a damaged database. Exit codes are unchanged.
- A route that the previous version of the files did not have now reads `Public API route added: {method} {path}` in `riskReasons`, not `Public API route change: ...`. A script that matches the old line must also match the new one. The level is unchanged (low).

### Entry points, handlers and reasons in text (0875)

- `riskReasons` now holds `Entry point changed|removed|added: {name}` and `Handler changed|removed|added: {name}`. For a public or `pub(crate)` function the line takes the place of `Public symbol ...` or `Internal symbol ...` of the same function, at the same level. A script that matches `Public symbol modified: {name}` must also match the new kinds.
- `riskLevel` can be higher than before for the same change: an edited private `main` or route handler is now medium, where it could be low. A removed one is medium, or high when code outside the change still uses it. With ten or more production files such a medium reason makes the change high. An added one is low; so adding a private `main` to a file with public symbols now reads `Entry point added` (low) in place of `Private code changed` (medium). One in test code is low when changed or added; a removed one follows the rule for removed test code (0824).
- `changes[].symbols[].entrypointKind` is `ENTRYPOINT` or `HANDLER` for such a function; before, it was always `null`. `change-context` can put a file with one higher among its suggested tests, and `changeHints.surfaceTags` holds `new_entrypoint` when an added file has one. The names and types of fields and `schemaVersion` are unchanged.
- `scan --impact` and `impact` print `Risk reasons:` below the risk level.
- `flowCapped` of `change-context` is `true` when its sample of `affectedFlows` is cut. When the report itself holds only 20 routes, the text of `scan --impact` no longer calls the JSON the full list.

### A change the fast check cannot judge, and the ledger gate hook (0874)

- In a project without a fast planner, `ledgerful verify --scope fast` refuses (exit 1) every uncommitted change that is no document, image or `.gitignore`, also an untracked, deleted or renamed file. Before, a change such as `app.rb` or `index.php` exited 0. The pre-push hook runs this check, so such a push is stopped while the change is uncommitted. To go on, set `verify.mode = "explicit"` with `[[verify.steps]]`, as the refusal prints. A project with a planner does not begin to fail; a project without a change still exits 0.
- A document or an image is a `.md`, `.mdx`, `.txt`, `.rst`, `.adoc`, `.pdf`, `.png`, `.jpg`, `.jpeg`, `.gif`, `.svg`, `.webp`, `.ico`, `.bmp`, `.avif`, `.tif` or `.tiff` file, or a project document without an extension: README, CHANGELOG, CHANGES, HISTORY, NEWS, AUTHORS, CONTRIBUTORS, CONTRIBUTING, CODE_OF_CONDUCT, SECURITY, LICENSE, COPYING or NOTICE. A `.txt` that lists requirements or constraints, and `CMakeLists.txt`, are none. A file below `docs/` with another extension, such as `docs/conf.yml`, is no document either. Packaging templates and the bump scripts keep their own step, and a change of shared infrastructure, such as a workflow below `.github/`, still runs the full plan. A change set of only documents and images now always passes here; before, some were refused, such as `README.md` with a new `logo.png` where Python and Node are together.
- The ledger gate block is now `ledger-gate:v4`. It sets `LEDGERFUL_LEDGER_GATE=1` and prints the steps for open transactions and drift only after exit 1 or 2. With that variable set, `ledger status --exit-code` ends with 3 when it fails for another reason; without it the exit codes are unchanged. A `ledgerful` that is older than the hook ignores the variable, so the hook prints the steps after every failure, as before. An older hook does not set the variable and works as before.

### `ledger adr` takes only decisions (0873)

`ledger adr update-status`, `link` and `review` accept only the entries that `ledger adr list` shows: those of the type `ARCHITECTURE` and those marked breaking. Both IDs of `link` must be one. Anything else exits with an error and changes nothing. The `ID` column of the list is the first 8 characters of the transaction ID, not the row number. A script that passed the row number, also `items[].id` of `--json`, must pass `items[].txId`. An argument of fewer than 8 characters that is all digits is refused as a row number.

The list also shows decisions of linked projects and synced devices, and the commands take them too. They write a status, link or review of this project beside such an entry and do not change the entry.

An earlier version could write decision metadata to an entry that is no decision. The metadata stays in the database; `list`, `export` and the SOC 2 export do not show that entry. Where such a command also changed a decision, set the decision again: `ledger adr update-status <ID> <status>` for its status, and `ledger adr link <ID> --supersedes <ID>` with the right decisions for a wrong link. A wrong "superseded by" cannot be cleared, only replaced by the right link. A graph that already has an ADR node for such an entry keeps that node.

### `reset --include-ledger` removes the graph store (0873)

It removes `ledger.cozo` and every file beside it whose name starts with `ledger.cozo`, and `--dry-run` lists them. The graph holds copies of ledger records. Run `ledgerful index --analyze-graph` to build a new one. Without the option the store is preserved. Backups of the database (`ledger.db.*.bak`) stay in both cases and hold the old history: delete them by hand.

### `go.mod` requirements are named (0872)

For a changed `go.mod`, `riskReasons` names each `require` that is added, changed or removed, and says when the file is new or deleted. Before, such a change could read `Minimal changes detected`. These reasons add the same weight as those of `Cargo.toml` and `package.json` (0769), so `riskLevel` can be higher than before for the same change. No `schemaVersion` change.

### Unknown open transactions are `null` (0871)

`ledger.pendingCount` of `change-context --json` and `session --json` is `null` when the open transactions could not be read. For `change-context` that includes a database that does not open; `session` fails then, as before. Before, it was `0`, which reads as none open. A reader that expects a number must handle `null` and treat it as unknown. The same holds for `ledger.unauditedDrift` of `session --json` and for `pending`, `unaudited_drift` and `unaudited_file_count` of the MCP tool `ledger_status`.

With it:

- `change-context` on a clean tree is `not_ready` then, not `empty`.
- `doctor.readyForPublish` is `false` then, and a saved `doctor.status` of `ok` is `stale`. The same holds when another ledger table is missing or its first row cannot be read.
- `doctor` blocks with `ledger-unreadable` when a ledger table is missing or cannot be read.
- A `ledger.db` that was removed from a used project is made again as before, now with one notice on standard error.

### Go method calls follow the written type (0877)

`r.Fetch()` is now a call of `Fetch` of the type that `r` has: by a parameter, a variable, a field, a result or an element, also through embedded types. Before, a method call was matched by the name alone, and was `AMBIGUOUS` when two types had the name.

Links can change or go:

- A call on a type from outside the project, such as `f.Close()` on an `*os.File`, is no longer linked.
- A call that was linked to a method of another type now goes to the method of its receiver, or nowhere.
- A method that an embedded type from outside can give too is not linked.
- Where the type is not known, the name still decides, but a method of an interface is not counted beside a method of another type.

Each name of a constant line such as `const A, B = 1, 2` has a symbol; before, only the first had one.

A changed function can name other callers, so `riskLevel` of `scan --impact` and `change-context` can differ, and `dead-code` can list more or less. The next `ledgerful index` reads the Go files of an older index again. The new `RESOLVE_RULES` marks the call graph `incomplete` until it is built again with `ledgerful index --analyze-graph`. Details in `docs/Call-Resolution.md`.

### Java calls follow the written type (0870)

`cart.total()`, `Money.of()`, `new Order()` and inherited methods are now calls of the method of that type, also in another file. Before, a call into another file was followed only where it named the class in full.

Links can change or go:

- A plain call `name()` no longer reaches a method of another type of the same file that is not around it or a supertype of it.
- A call of an inherited method, or one on a variable, was `UNRESOLVED` and can now be `RESOLVED` or `AMBIGUOUS`.
- `new X()` reaches the constructor of `X` also when `X` has several, and an anonymous `new X() {}` reaches it too.

A changed function can name more callers, so `riskLevel` of `scan --impact` and `change-context` can be higher, and `dead-code` can list less. The next `ledgerful index` reads the Java files of an older index again. The new `RESOLVE_RULES` marks the call graph `incomplete` until it is built again with `ledgerful index --analyze-graph`. Details in `docs/Call-Resolution.md`.

### Calls in C and C++ go to the definition (0868)

A function that a header declares and a source file defines has two rows. A call now goes to the definition. Before, it was `AMBIGUOUS`, or it went to a prototype in the calling file.

- A `static` function, or one in an unnamed namespace, is no longer the target of a call from another file, unless it is in a header or the calling file includes its file.
- A change of a declaration alone names the callers of its definition.
- `list.push_back()` on an object of unknown type is no longer linked when the C++ standard library has a method of that name, or when several methods have it: it is `AMBIGUOUS`. `std::move()` is never linked. Some of these calls had a wrong target.
- `Status::Bad()` goes to the `Bad` of `Status` when there is one. `::close()` goes only to a function outside every namespace.
- A function with a parameter such as `std::string` was stored as a method named `std.string`. It now has its own name, and the kind `Function` outside a class.

A changed function can name more callers, so `riskLevel` of `scan --impact` and `change-context` can be higher. The next `ledgerful index` reads the C and C++ files of an older index again. The new `RESOLVE_RULES` marks the call graph `incomplete` until it is built again with `ledgerful index --analyze-graph`. Details in `docs/Call-Resolution.md`.

### Go calls follow the import to their package (0863)

`cart.New()` is now a call of the function `New` of the package that `cart` is, by `go.mod` and the `package` line. Before, a call into another package was almost never linked.

Links that Go does not have are gone:

- A plain call `name()` no longer reaches a method or a function of another folder (except through a dot import), so `len()` or `close()` no longer name a method.
- A method call `value.name()` no longer reaches a plain function, and a small first letter only reaches the same folder.
- A call of a parameter or local variable is stored as a call of a value (`DYNAMIC`).

A changed function can name more callers, so `riskLevel` of `scan --impact` and `change-context` can be higher; where a wrong link is gone it can be lower, and `dead-code` can name more. The new `RESOLVE_RULES` marks a call graph of an older release `incomplete` until it is built again with `ledgerful index --analyze-graph`. No stored file facts change.

What is linked and what is not: `docs/Call-Resolution.md`, "Go calls".

### A method called on a class in Python names it (0850)

`Kit.create()`, `Kit.make()` and `Kit.setup(self)` on a class of the project are now linked to the method of `Kit`, also for an imported class and as `kit.Kit.create()` after `from pkg import kit`. Before, an imported class gave no target, and a class name that two files share gave `AMBIGUOUS`.

- A changed method can name more callers, so `riskLevel` of `scan --impact` and `change-context` can be higher, and `dead-code` can name fewer methods.
- Only a call that was `UNRESOLVED` or `AMBIGUOUS` changes.
- The new `RESOLVE_RULES` marks a call graph of an older release `incomplete` until it is built again with `ledgerful index --analyze-graph`. No stored file facts change.

What is linked and what is not: `docs/Call-Resolution.md`, "A method called on a class in Python".

### A folder `spec` alone does not make a test (0846)

Before, every file below any folder `spec` was a test. So product code such as `spec/pricing.js` read `low`, was suggested as a test to run and could not be linked from code outside tests. Now a file below `spec` is a test only by its name or by a folder of test helpers, and for Rust, Go, Python, C and C++ files the folder says nothing. The rule is in `docs/Features.md`, "A `spec` folder".

- **Known loss:** a test such as `spec/foo.js`, whose name does not say that it is one, is product code now. Its changes are judged as product code, it is no test to run, and its calls no longer count as those of a test. Name it `foo.spec.js` or `fooSpec.js`.
- `ledgerful index --incremental` makes the stored rows of an older index again. The new `RESOLVE_RULES` marks its call graph `incomplete` until then, and the links to tests are built again by every such run.

### `X.name = Y` links the calls of `X.name` to `Y` (0846)

In JavaScript and TypeScript, after `Card.Header = Header;` a `<Card.Header />`, `Card.Header()` or `new Card.Header()` that had no target is now a call of `Header`. A changed `Header` names more users, so `riskLevel` can be higher and `dead-code` can name fewer functions. `ledgerful index --incremental` reads the script and Python files of an older index once more (`SCRIPT_FACTS`). No migration and no `schemaVersion` change. What is linked and what is not: `docs/Call-Resolution.md`, "A name written on a function or class".

### A method called on a field or a typed parameter names its class (0847)

In Python, `self.db.fetch()` after `self.db = Database()` is now linked to `Database.fetch`. So is `this.repo.save()` in TypeScript and JavaScript after `private repo: Repo` or `this.repo = new Repo()`, and `client.get()` on a parameter or variable with a written type in Python and TypeScript. Before, these calls had no sure target, so a changed method could miss these callers.

- A changed method can name more callers, so `riskLevel` of `scan --impact` and `change-context` can be higher, and `dead-code` can name fewer methods.
- A written type of an interface, a `Protocol` or an abstract class links to the method of that type, not to the methods of the classes that implement it.
- A call that is stored with its object, such as `this.repo.save`, changes only when it was `UNRESOLVED`. `this.#repo.save()`, `this.repo?.save()`, `this.repo!.save()` and `client!.get()` are stored by the method name alone. With a sure class they now go to its method, also when they were linked by name to another method or were `AMBIGUOUS`. So another method can lose callers. Without a sure class they keep the answer by name.
- `import type` and `{ type Kit }` count for a written type only.
- `ledgerful index --incremental` reads the script and Python files of an older index once more (`SCRIPT_FACTS`). A call graph built by an older release reads as `incomplete` until it is built again. No migration and no `schemaVersion` change.

What is linked and what is not: `docs/Call-Resolution.md`, "A method called on a field or a typed name".

### A method called on a variable names its class (0845)

In TypeScript, JavaScript and Python, `kit.run()` after `kit = new Kit()` or `kit = Kit()` is now linked to `Kit.run`, and so is Python's `Kit().run()`. Before, `kit.run()` was stored as `kit.run` `UNRESOLVED`, and `Kit().run()` as `run`, linked by that name alone, so a change of `Kit.run` could miss its callers.

- A changed method can name more callers, so `riskLevel` of `scan --impact` and `change-context` can be higher, and `dead-code` can name fewer methods.
- A Python `Kit().run()` that was `AMBIGUOUS`, or linked to another `run`, now goes to the `run` of `Kit`.
- `ledgerful index --incremental` reads the script and Python files of an older index once more. A call graph built by an older release reads as `incomplete` until it is built again. No migration and no `schemaVersion` change.

What is linked and what is not: `docs/Call-Resolution.md`, "A method called on a variable".

### Version 0.2.26 cannot write after the update (schema 65)

The first command of the new release upgrades `ledger.db` from schema 64 (0.2.26) to 65. History, signatures and open transactions stay. No command undoes the upgrade. With 0.2.26, `ledger status`, `search`, `hotspots` and `change-context` still work, but `ledger status --exit-code --verify-signatures` (the form the Git hooks run), `ledger start`, `index`, `scan --impact` and `doctor` stop with `This project's database was upgraded by a newer Ledgerful (schema version 65; this one supports 64).` The Git hooks run the `ledgerful` that is first on `PATH`; if that is an older one, commits and pushes are refused with `Blocked by ledger state`. Update every copy that works on the project, including the ones used by an editor or an MCP client. To be able to return, copy the `.ledgerful` folder before the update; with that copy put back, the older release works again, without what was recorded since.

### `verify --signatures` checks entries that came by team sync (0841)

- A `PEER` entry whose stored values no longer match its signature now makes `verify --signatures` (also with `--chain` or `--json`) fail with exit code 1. Before, it was skipped and the command said that all signatures passed. This machine cannot sign the entry again; compare it with the entry on the device it came from.
- `ledger status --verify-signatures`, which the Git hooks that `init` installs run, names such an entry but does not fail on it and no longer says that all signatures passed. It still fails on a damaged local entry.
- In the summary line and in `--json`, a synced entry that verifies now counts as `valid`, not as `federated-skip` / `federatedSkip`. That number is now the entries that were not checked.
- When entries were not checked, a run that finds no damage no longer says `All signature validations passed successfully!`. It says how many and why.
- A ledger with local entries only gives the same output as before.

### A changed `.gitignore` no longer stops the fast check on Go, Python, Node and Deno projects (0840)

- `verify --scope fast` takes a `.gitignore` in any folder as a document, like `README.md`. Beside a changed source file it no longer stops the check, and the tests chosen are those of the source file.
- A lone `.gitignore` change now exits 0 and says `No checks ran: the changes the fast check examines are documents or images (.gitignore). It has no check for them.` Before, it exited 1. A script that read that exit code as "look at this" no longer gets it. No planned step checks the file itself. Deno reads it to leave files out, see `docs/verify-performance.md`.
- A `.gitignore` under `packaging/` is still refused, as every file there is. Rust projects and projects with no fast planner behave as before.

### Options beside `index --docs`, `--semantic` and `--check` are no longer dropped (0839)

- `--check` runs before `--docs` and `--semantic`. It writes nothing, gives the exit code and JSON that it gives alone, and names the options that did not run on stderr. A CI step with `--check --strict --docs` can now fail where it passed without a check.
- `--docs` or `--semantic` with `--contracts`, `--export-docs`, `--scip` or `--auto-scip` (for `--docs` also `--full` or `--incremental`) now runs those steps after it, so the command takes longer and writes more. A failed first part ends the run. `--docs --semantic` runs both.
- `index --docs --json` prints one JSON object with `kind: "indexDocs"` instead of a line of text.
- With `--json`, stdout holds only the document of the last step. What an earlier part reports, the `Doc:` lines of `--export-docs` and the skip line of `--contracts` go to stderr.

### More ways to read an environment variable are seen in Python and Rust (0838)

`change-context`, `scan --impact`, `config schema` and the runtime usage of a changed file can name variables that they did not name before (the forms are in `docs/agent-output-contract.md`). Some results also go or change:

- In Python, a bare `environ` or `getenv` counts only when the file imports it from `os` or has `environ = os.environ` (or `getenv = os.getenv`), and `request.environ.get("X")` no longer counts.
- `os.environ["X"] = "1"` and `del os.environ["X"]` are `WRITE`, not `READ`.
- `setdefault` is a read, a read with a default and a write; `pop` is a read and a write, and with a second argument also a read with a default.
- Library callers: the patterns `RUST_*ENV*` and `PY_ENV*` of `index::env_patterns` are gone; call `rust_env_vars` and `python_env_vars`. `ScriptEnvUse` is now `EnvUse`.

References that are already stored stay until the next `ledgerful index` (with or without `--incremental`). No migration is needed and `schemaVersion` is unchanged.

### A name in a comment or a text is no environment variable reference (0837)

A name that stands in a comment, a doc comment, a docstring, the text of a string or template, a regular expression or JSX text now gives no reference, in Rust, JavaScript, TypeScript and Python. So `envVarDeps`, the risk reasons, the runtime usage of a changed file and `config schema` can hold fewer names. Code inside a text still counts, as in `${process.env.X}`, in an f-string and in the arguments of a Rust macro. References that are already stored stay until the next `ledgerful index` (with or without `--incremental`); the commit hook rewrites only those of the files that it indexes. No migration is needed and `schemaVersion` is unchanged.

### Tests written as methods, and Go tests, count (0835)

A test file in Python, Go, Java, JavaScript, TypeScript, C or C++ also counts as a test of what a function or method in it calls or uses, when the index resolved that call, such as in a method of a `unittest` class or in a Go test of its own package. So the changes of `testCoverage`, `testGaps`, test hints, `tests`, `dead-code` and `index --check` that the entry for 0833 lists can now also come from such a file: the link has the kind `FILE_USE`, names no test, and leaves out `testSymbol`, `location.symbol` and `selector`. A call that the index did not resolve gives no link, and neither does a Rust file. The structural note of the test gaps now reads `test_mapping and FILE_USE links`. `verify` can predict such a test file and can add the commands of a rule that matches its path. It does not select tests by these links. `schemaVersion` is unchanged and no index rebuild is needed.

### A setting that is commented out in `.env.example` is declared (0834)

`# NAME=value` in `.env.example` is the usual way to list an optional setting. It now declares `NAME`, so `config schema` lists it, and a change that reads it is told that the name is declared, instead of `New environment variable dependency: NAME`. The name must be in capitals with `=` right behind it, and only `#`, blanks and `export` may stand before it. `config schema` shows the new names after the next index run. `ledger audit --limit 0` says `Not shown (--limit 0).` where it said `None.`, `No history yet.` or, for one file, `No exact committed entries found.`; its JSON is unchanged. In `testCoverage[].coveringTests` a test of two changed functions of one name in a file no longer gives two equal entries.

### Script tests count without a named function (0833)

A test file in JavaScript or TypeScript that uses a function, a method or another symbol outside any named function, such as in the callback of `test(..)`, is now a test of that symbol and of its file. So `mappedCount` and `fileMappedCount` of `testCoverage` and `testGaps` can be higher, `unmapped` shorter, and a status that was `empty_mapping` can be `available`. Such a link has the kind `FILE_USE` and names no test. In `blast.testHints` it is the bare file path, without `::`. In `testCoverage[].coveringTests` of the impact report `testSymbol` is left out. In `tests --json` its `test` is the file path, and `location.symbol` and `selector` are left out. A reader that needs these fields must allow for their absence. `verify` can predict such a test file and can add the commands of a rule that matches its path. It does not select tests by these links. `dead-code` and `index --check` count them too. The structural note of the test gaps names `FILE_USE`, so a tool that matches the whole note must be updated. A library caller finds `MappedTest.symbol` and `CoveringTest.test_symbol` as `Option<String>`. `schemaVersion` is unchanged and no index rebuild is needed.

### New environment variables are named without a fresh index (0831)

The names of a changed file now come from the file as it is, not from the last index, and `.env.example` counts as it is on disk. So uncommitted work, a new file and a repository that was never indexed now give `New environment variable dependency: {name}` and fill `envVarDeps` and `traceEnvVars`. `New environment variable references in {file} ({old} -> {new})` is no longer given when other lines name all the new variables; when it is, also for a file that has fewer names than before, it can end with `, declared: {names}` or `, not declared: {names}`. So a tool that matches the whole line must match its start. The new names in `Environment variable identities changed in {file} (added: [..], removed: [..])` no longer have a `New environment variable dependency` line beside it, and the line can end with `, declared: {names}`. When several files give the same line about a variable, each ends with ` in {path}`, also with `--paths`; `riskReasons` had the same text several times before. For a file with a path weight below 0.5 that has as many names as before or more, the line of a new variable is now low, as the count line was; with an index that knew the change it was medium before. A name in an inline Rust test module is still counted and gives no dependency line. Runs with `--paths` otherwise answer as before. A library caller that builds `ChangeBasis` by literal must add `env_dep_files` and `declared_env_vars`. `envVarDeps` and `runtimeUsageDelta` keep their shape and `schemaVersion` is unchanged.

### Reasons that read the same say which symbol they mean (0827)

When two or more reasons of one report, also those that a limit leaves out, read the same and are about symbols, each says which it means: ` in {path}` at its end when the files differ, and the qualified name in place of the name (`Kit.save`, `Sub.save`) when they are of one file. Both appear when both apply. A reason whose text is there only once stays as it was. It holds for the reasons about symbols, entry points, handlers, `Signature changed`, data models and, from 0831, one environment variable. The text of `Signature changed`, data model and environment variable reasons gets the path only, at the very end. Two lines that are still the same after that, such as an overload in one file, stay. The first line of `change-context` follows the same rule for its own words, with the file behind the name: `signature of load in src/a.rs changed`. The kind of a reason, the text before the first `: `, does not change. A reader that compares the whole text of a reason, such as `Public symbol modified: load`, must also accept `Public symbol modified: load in src/a.rs`, `Public symbol modified: Kit.load` and `Public symbol modified: Kit.load in src/a.rs`. No field or `schemaVersion` change. A library caller that builds a `RiskReason` literal must add `symbol`.

### Test code reads low (0824)

What a change edits in a test is low: read the diff and run the tests of the edited files. This holds for a test file, and for the test code of a Rust file where that can be told. It covers the reasons about symbols, entry points, handlers, code outside known symbols, private code, routes, data models, environment variables and configuration keys. A function that was removed, or whose signature changed shape, is high when a function outside the change that is no test still uses it, and medium when only tests outside the change still use it; the first line of `change-context` names such a user when this is its strongest reason. A removal or a new signature in test code is low only when nothing else can need it. That is so for a test that its runner calls by name: `test*` and `Test*` in Python, and `Test*`, `Benchmark*`, `Fuzz*` and `Example*` in a `_test.go`. It is also so for a function, not a method, when a complete call graph (`ledgerful index`) shows no user: a removed one in Rust and Python, and one with a new signature in Rust, Python, JavaScript and TypeScript. All else stays medium, because a user can be missed there: other functions, methods, types and constants, a function removed from a `conftest.py` (pytest uses a fixture by name), and every case where the graph is not complete or a limit may have cut the list of callers. Signatures of C, C++ and Java are not compared, so a function there with a new signature counts as edited. A call inside a macro of your own project is not seen. `Imports a file that is gone` and `Imports a name that is gone` keep their levels, also between tests. So do protected paths, dependencies, volume, temporal coupling and unread files. An environment variable that a production file also reads anew is judged by the production file. A test file lies in a `tests`, `test` or `__tests__` folder, or below `spec` by the rules of 0846 above, or is named like `test_a.py`, `a_test.py`, `tests.py`, `conftest.py`, `a.test.ts`, `a.spec.mjs`, `a_test.go`, `a_test.rs`, `tests.rs`, `a_test.cc` or `a_unittest.cpp`. Before, such an edit could read `medium`, so a gate on `riskLevel` stops fewer changes. `tests.py`, `conftest.py`, C and C++ files named `*_test` or `*_unittest`, and script and Python test names with an extension in capitals are now test files everywhere that rule is used: they no longer count for volume, `endpoints`, `data-models list` and the test gaps leave them out, and the index reads their functions as tests. The words of the reasons, the JSON field names and `schemaVersion` are unchanged. A literal of `ChangeBasis` must add `test_env_vars` and `callers_searched`.

### Hook blocks run under any POSIX shell (0828)

The ledger, verify, intent and post-commit blocks now use `>/dev/null 2>&1`, and their stamps are `ledger-gate:v3`, `verify-gate:v4`, `intent-gate:v3` and `post-commit-gate:v3`. `ledgerful init`, `doctor --apply-hook-refresh` and `update --repair-hooks` replace the older blocks; customised blocks are left alone. `doctor` does not report a block of the last release in a hook whose first line names bash, because it works there. In a hook with another first line, such as `#!/bin/sh`, or with none, it does. `ledgerful init` no longer appends a block to a hook that is not a sh, bash, dash or zsh script, or that cannot be read as text. It prints a warning with the block, and the list of installed hooks leaves that hook out.

### `--paths` refuses a path outside the repository (0829)

`change-context --paths`, `impact --paths`, `scan --impact --paths` and MCP `change_context` with `paths` now end with an error for a path that leads out of the repository, also a relative one such as `../x`. A URL such as `file:///..` is an error too. Before, such a path was read as a new file and the answer could say `low`. A full path to a file in the repository now means that file. An empty or too long list of paths is now also an error in `change-context`, not a `not_ready` answer. `prospectivePaths` gives the short path with `/`, spelled as on disk where the file system ignores letter case. A library caller of `parse_prospective_paths` now passes the repository root first.

### Lines of `init`, `doctor` and `ledger audit`, and `ledger` text options (0830)

For scripts that read these texts:

- `init` lists `Python (...)` and `Go (go.mod)` under `Detected Stack`. Without another stack it printed `None (Neutral)`.
- `doctor`, `Active Ask Backend`: the host is the one of the address, or `Local (no readable host in its address)`. It no longer falls back to `127.0.0.1`. A cloud service that may not be asked reads `(Cloud, not asked here: <cause>)`, a provider list reads `(cloud not asked here: <cause>)`, and a machine setting with a backup reads `(backup, cloud not asked here: <cause>)`.
- `doctor`, `Completion Model`: a cloud service that answers reads `<name> (Cloud, not probed)`. The finding `completion-not-configured` keeps its code. Its message is then `No local completion model configured`. It is not given where a local server is configured, also one that `ask` does not use. A server that only the project names does not count where this machine's setting replaces it.
- `ledger audit --limit 0` prints `Not shown (--limit 0).` for its lists. JSON is the same.
- A text option of a `ledger` command (`--message`, `--summary`, `--reason`, `--git-message`) takes the next word also when it begins with `-`. A word that is an option of the same command, or `--`, is still refused as a forgotten value, also when written as `--message=--force`. A single word such as `-cFEATURE`, a short option of the command with its value, is refused too. An unknown word such as `--mesage` is now taken as the text.

### `riskLevel` follows the strongest reason (0819)

`riskLevel` was a sum of weights: above 50 was high, above 20 medium. Now it is the level of the strongest reason, so many reasons of one level do not add up. Far fewer changes read `high`, and a gate on `riskLevel == "high"` stops fewer of them. A change is high only for one of the causes listed under "What the risk levels mean" in `docs/Features.md`. An added public symbol, ADR, SDK, CI and temporal coupling reasons alone are low. A runtime dependency change and an environment variable alone are medium. `riskReasons` lists the strongest reasons first, the note `(escalated due to N changed file(s))` is gone, and `agentSummary.riskOneLiner` names the strongest reason. A raised level from a service or observability signal now has its own reason in `riskReasons`. The settings `ci_changed_weight` and `ci_plus_source_weight` of `coverage.ci_self_awareness` still load but no longer change the level: a CI file is low, unless it is a protected path, which has a level of its own. Where the level drops, the web health score rises with it, and the Gemini model choice can move from the deep model to the fast one. JSON field names and types and `schemaVersion` are unchanged. `policy check` and `scan --pr-diff` are unchanged. A library caller of `RiskImpact` no longer has `weight`, and `reasons` holds `RiskReason` values; `apply_risk_impact` takes only the impact and `finalize_risk_level` nothing; a literal of `ImpactPacket`, `RouteChange` or `ModelChange` must add `reason_grades` or `added`, and one of `ChangeBasis` `callees` and `file_users`.

### Rust functions of one name in several inline modules (0806)

`mod small { pub fn add() }` and `mod large { pub fn add() }` in one file now give two entries in the index, `add` and `large::add`; before, only the last one was there. Calls written as a path into or out of an inline module, such as `super::load()` in `mod tests` or `crate::imp::small::add()`, now have their target. So functions have more callers: `blastRadius` and centrality can rise, and `dead-code` can name fewer functions, or a function that had no entry before. `ledgerful index --incremental` reads the Rust files again once and builds the graph again. No migration and no `schemaVersion` change.

### Every form of a script function is a function (0802)

In TypeScript and JavaScript, generators, function expressions (`const load = function () {}`) and `exports.name = ..` outside any function now have an entry in the index. So a change of one names it, `dead-code` can name it, and calls inside it have it as their caller instead of the function around it. Arrow functions had an entry before but no complexity. They have one now, as these forms do. `hotspots` takes the highest complexity of the functions in a file, so a file that has only such functions no longer counts as 0 and can move up a little. In every language, functions of one name in a file now each have their own complexity. Before, they all had that of one of them, so a file can also move up or down for that reason, and a declaration without a body, such as a method of a Rust trait, has none when several functions have its name. `ledgerful index --incremental` reads the script files again once on an index of an older release. Coming from 0.2.26 it reads the Python and Rust files again as well. Go, Java and C++ files have their new scores after an edit or after `ledgerful index --analyze-graph`. No migration and no `schemaVersion` change.

### A plain call needs the name in its file (0799)

In Python, TypeScript and JavaScript, `name()` and `new name()` are now stored without a target (`UNRESOLVED`) when the calling file neither defines the function nor imports it (`require` and `const { a } = m` of an imported `m` count, `f = make()` does not), and they never go to a method. A missing module or a package from outside gives no target either. For example, `clearTimeout(t)` is no longer linked to a `clearTimeout` of an unrelated package. Rust changes only for a file whose glob imports all lead to other crates. There are fewer callers, so `blastRadius`, centrality and test mapping list less and risk levels can fall; `dead-code` can name more functions. A name that a test setup or a build tool adds to every file is not seen. `ledgerful index --incremental` reads the JavaScript, TypeScript and Python files again once and builds the graph again. No migration and no `schemaVersion` change.

### What a file uses outside any function is a use (0798)

A call or a function name with no function around it (a constant, a test block, the last line of a script) is now stored in a new table `file_uses`, in Rust, TypeScript, JavaScript and Python. `dead-code` names fewer functions, and a change of such a function lists the file: the reason `Structurally coupled: <file> uses <function>`, an entry of `structuralCouplings` whose `callerSymbolName` is the path of the file and equal to `callerFilePath`, and the file in `blastRadius.mustTouchFiles` and in the read set. Risk levels can rise. A migration adds the table; an index from before has no rows in it until `ledgerful index --incremental` builds the call graph again. No `schemaVersion` change.

### A function handed over by name is a use of it (0797)

A name that stands as a value in a function, as in `.map_err(map_ureq)`, `xSync: Some(sync)`, `list.map(toEntry)` or `onClose={close}`, is now in the call graph, in Rust, TypeScript, JavaScript and Python: from the function around it to the function named. It is stored only with a sure target (the file declares or imports the name, or a Rust path names one function), and not when a call of the same function is there already. `blastRadius`, `structuralCouplings` and centrality list more of them, `dead-code` names fewer functions, and risk levels can rise. The reason reads `Structurally coupled: {caller} uses {callee}` when the caller does not call it, `ask` says `uses`, an edge has the evidence `value:<name>`, and `relationships` gives the provenance `nativeUse`. `ledgerful index --incremental` builds the graph again once. A baseline stored by an older release can then report a regression without a code change, also through the other changes of the graph below, so store a new one under a new name. No migration and no `schemaVersion` change.

### Functions of one name inside other functions are kept apart (0796)

When two functions of a file each hold a helper of the same name, both helpers are now in the index, with `qualifiedName` `one::help` and `two::help` (also in TypeScript, JavaScript and Python), and each call goes to its own. Before, only the later one was there and both calls led to it. All names without such a namesake stay. A call of such a name from a function that has no helper, with none outside any function and no import, is no longer linked. `ledgerful index --incremental` reads the Rust, JavaScript, TypeScript and Python files again once. No migration and no `schemaVersion` change.

### A Rust test no longer replaces the function of its name (0783)

When an item in the tests of a file has the name and kind of an item outside them, both are now in the index (methods, and a `#[cfg(test)]` twin in the same module, still share one row), and `qualifiedName` of the one in the tests is `tests::render`, with the inline modules around it. Before, only the later one was there, as `render`. All other names stay. `ledgerful index --incremental` reads the Rust files again once. No migration and no `schemaVersion` change.

### Calls in Rust macros are read (0793)

Calls in the arguments of `assert!`, `assert_eq!`, `format!`, `println!`, `vec!`, `matches!` and other macros whose arguments are expressions are now in the call graph. `blastRadius`, `structuralCouplings` and `hotspots` centrality count more callers, and `dead-code` can report fewer functions. A caller found so gives the reason `Structurally coupled`, so a risk level can rise. The next `ledgerful index --incremental` builds the graph again. No migration and no `schemaVersion` change.

### Routes and logging of JavaScript files (0792)

Routes, logging, error handling and telemetry of `.js`, `.jsx`, `.mjs` and `.cjs` files are read as those of `.ts` files are, but not of a script that a tool shortened, such as `.min.js`. `endpoints` and `affectedFlows` get entries for them, and a change of such a file can have the reasons `Public API route change` and `Public API removal`, so a risk level can rise. Fewer log lines, `catch` blocks or metrics are in `loggingCoverageDelta`, `errorHandlingDelta` and `telemetryCoverageDelta`. Run `ledgerful index --incremental` once after the update. Data models of these files are still not read (`notWired: javascript`). No migration and no `schemaVersion` change.

### Handlers of Express and Fastify routes (0791)

The handler of a route is the last argument of `app.get(path, ..)`, not the one after the path, which can be middleware. A function that a route in its own file names gets the kind `HANDLER`; before, no script function ever had it. It counts as an entry point for `ledgerful dead-code` and for how central a function is. Reports name the last argument as `handlerSymbolName`. `affectedFlows` lists the route when an imported handler was edited, and no longer when only imported middleware was; middleware in the file of the route still lists it. Run `ledgerful index --incremental` once after the update. No migration and no `schemaVersion` change.

### Calls in scripts are linked more strictly (0788)

`expression.name()` in a script is linked to a method only, not to a plain function of that name. The exception is a module loaded in the call, `require('./x').name()`. An imported function of a Node module, and a function of a test file that a file outside tests does not import, are no longer linked by name. Plain calls follow aliases such as `@/lib/x` and default imports. Files in a top-level `__tests__` folder count as tests, as in any other place (`spec` did too until 0846, see above). So `structuralCouplings`, `blastRadius` and the callers in a report lose wrong entries and gain some that were `AMBIGUOUS`. Run `ledgerful index --incremental` once after the update. No migration and no `schemaVersion` change.

### `.mjs`, `.cjs`, `.mts` and `.cts` files are indexed (0787)

`.mjs` and `.cjs` files are now read like `.js` files, `.mts` and `.cts` files like `.ts` files, so an index of a project that has them grows, and a change in them can show functions, callers and complexity. `ledgerful index --incremental` adds them. The unused-code report judges `.mjs`, `.cjs` and `.cts` files only with SCIP references, as `.js` files. A relative import now means one file: the first that exists of the path as written (from a TypeScript file its source first, `x.ts` or `x.tsx` for `./x.js`, `x.mts` for `./x.mjs`, `x.cts` for `./x.cjs`), the path with an extension, and the `index` file of the folder; before, a call was `AMBIGUOUS` when `x.ts` and `x.js` both had the function. `hotspots` leaves out `*.test.*` and `*.spec.*` files of every script extension; before, `*.test.js` files were listed. Which checks `verify` plans for these files does not change. A test is linked by name only to functions of its own language (JavaScript and TypeScript count as one); C and C++ tests and functions can be linked to any. And `verify --scope fast` takes test names for `cargo nextest` only from Rust tests. So `testCoverage` and `testGaps` no longer name a test of another language, and `verify --scope fast` can refuse a changed file whose only test link was such a name. No migration and no `schemaVersion` change.

### Environment variables of scripts have their whole names (0790)

`process.env.SystemRoot` was stored as `S` and is now `SystemRoot`, and every name of `const { A, B } = process.env` or `import.meta.env` is stored. So `envVarDeps`, the runtime usage of a file and the risk reasons can name variables that were missing, and no longer name cut ones. A comparison such as `process.env.A === "1"` is a read only, and `??` marks a default as `||` does. Run `ledgerful index --incremental` once after the update; until then unchanged files keep the old names. Library callers: the patterns `TS_*` of `index::env_patterns` are gone; call `script_env_vars`. No migration and no `schemaVersion` change.

### Files with JSX are read with JSX by every reader (0786)

Complexity, entry points, imports, exports and semantic chunks of `.tsx`, `.jsx` and `.js` files, and routes, data models, logging, error handling and telemetry of `.tsx` files, now come from the grammar for JSX. React components can get a complexity and appear in `hotspots`, and `riskReasons` names only the routes and models of a `.tsx` file with JSX that the change touches; before, it named every one that was found. Routes, data models, logging, error handling and telemetry of `.js` and `.jsx` files are still not read. `ledgerful index --incremental` reads all `.tsx`, `.jsx` and `.js` files again once on an index of an older release; the semantic passages of a file that did not change stay as they were until it changes. Library callers: the TypeScript functions `extract_routes`, `extract_data_models`, `extract_logging_patterns`, `extract_error_handling` and `extract_telemetry_patterns` in `index::languages::typescript` take the path of the file first. No migration and no `schemaVersion` change.

### Calls of React and JavaScript files and in handlers are read (0785)

The call graph now holds the calls of `.js` and `.jsx` files and of `.tsx` files with JSX, `<Row />` as a call of the function `Row` that the file declares or imports (evidence `jsx:Row`), and the calls in handlers, function literals and lambdas that have no row of their own, for the function around them. A minified script gives no calls (`.min.js`, or a `.js` file of more than 10,000 bytes with more than 110 bytes to a line, not counting what stands in strings when the file has up to 1,000,000 bytes), and no call is linked to a function of a `.min.js` file. Changes in such projects can show callers, and a higher `riskLevel`, where nothing was told before. The unused-code report still says nothing about `.js` and `.jsx` functions without edges from SCIP, because `module.exports` and `require` are not followed. Functions in `.js` files are read with JSX as well, so a component that had no entry can get one. A call graph built by an older release reads as `incomplete` until `ledgerful index --incremental` runs once; that run reads all `.js`, `.jsx` and `.tsx` files again. A library caller that builds `FileFact` by literal must add `minified`. No migration and no `schemaVersion` change.

### A call belongs to the function it stands in (0784)

When several functions of a file had one name, such as `new` of two types, the call graph gave all their calls to the last one. Each call now belongs to the function around it. Callers in `blastRadius`, `structuralCouplings`, risk reasons, affected flows, suggested tests, dead code and the graph can change. Functions that share a qualified name, such as the `from` of two `impl From<..> for T`, still count as one. A call graph built by an older release reads as `incomplete` until `ledgerful index --incremental` runs once. A library caller that builds `CallEdge` by literal must add `at`. No migration and no `schemaVersion` change.

### `StructuralCoupling` has one more field (0782)

A library caller that builds `StructuralCoupling` by literal must add `caller_is_test`. The field is not written to any output.

### An environment variable that a change leaves alone is no longer a risk reason (0779)

An undeclared variable gives no reason and no weight when the previous version of the changed file referred to it and every line that refers to it now stood there already (in Python with the same indentation), so `riskLevel` can be lower than before (15 for each variable and file). A new reference still reads `New environment variable dependency: {name}`. `Undeclared environment variable in a changed file: {name}` remains when the change adds or edits a line that refers to the variable (a comment that becomes code, a default that is removed on that line) and when the previous version is not known. Runs with `--paths` are unchanged, as are `envVarDeps`, `traceEnvVars` and the predictions of `verify`. Not told: a reference that starts to act because only other lines change, such as the ends of a block comment around it, a default that is removed on a following line, and a declaration that is removed while the file that reads the variable changes too. A library caller that builds `ChangeBasis` by literal must add `kept_env_vars`. `schemaVersion` is unchanged.

### `pub(crate)` items are no longer called public (0778)

A Rust item with `pub(crate)`, `pub(super)`, `pub(self)` or `pub(in ..)` now reads `Internal symbol ...` (for `--paths`, `Internal API present (prospective)` when the file has no plain `pub` item) instead of `Public symbol ...`, in risk reasons and editor notes. Since 0819 it has the level of the same change of a public symbol. An item that stops being `pub` is still a change of a public symbol. A library caller that builds `SymbolComparison` by literal must add `narrowed_internal`. No `schemaVersion` change.

A Rust `pub use` declaration now gives one symbol for each name in `symbols` of a changed file and in the risk reasons, no longer one with the last name; `pub use a::*` is called `a::*`, no longer `a`, and `pub use super::*` is told by that name, no longer as code outside known symbols. `riskLevel` can be higher when a whole list changes and lower when one name is added. With `--paths`, the number of public symbols counts each name too. `federate export` still lists at most one name for each declaration, the one that the index has, and no longer the module of a glob, such as `a` for `pub use a::*`. A private edit in a file whose only public item is `pub use super::*` is now told as `Private code changed`. A name that the index has no row for has `notIndexed` in its `metadata`. The index and `ledgerful symbols` do not change.

### A provider list asks only the services it names (0773)

Each entry of a project's `[ask.providers]` list is answered by the service it names, or skipped. Before, without a local server, an entry could be answered by any cloud service whose key was set: a list of only `local` could send a question to the cloud, and an `openrouter` entry could be answered by Gemini. If a list worked only because of that, name the service that has the key. `config verify --json` gives new values in the row `type`: `None`, `Off`, `OpenRouter`, `OllamaCloud`, `Local, not set up`, or the listed services in order. No `schemaVersion` change.

### An older release cannot write after the update (schema 64)

The first command of the new release upgrades `ledger.db` from schema 63 (0.2.25) to 64. History, signatures and open transactions stay. No command undoes the upgrade. With an older `ledgerful`, reading commands such as `ledger status`, `search` and `hotspots` still work, but `ledger start`, `index`, `scan --impact` and `doctor` stop with `Attempt to migrate a database with a migration number that is too high`. The Git hooks run the `ledgerful` that is first on `PATH`; if that is an older one, commits and pushes are refused with `Blocked by ledger state`. Update every copy that works on the project, including the ones used by an editor or an MCP client. To be able to return, copy the `.ledgerful` folder before the update; with that copy put back, the older release works again, without what was recorded since.

### Changed manifests name their dependencies (0769)

For a changed `Cargo.toml` or `package.json`, `riskReasons` now names each declared dependency that is added, changed or removed, and says when a manifest is new or deleted. Before, such a change could read `Minimal changes detected`. Added, changed, removed and moved normal and build dependencies now add weight (15 each, times the path weight, at most 30 in total), so `riskLevel` can be higher than an older release gave for the same change. No `schemaVersion` change.

### Only edited functions are coupling reasons (0768)

`Structurally coupled` was a risk reason with weight for callers of every function in a changed file, edited or not. It is now given only for a function that was edited, added or removed, or that could not be compared. An edit of only the `#[cfg(test)]` items of a Rust file gives no reason for the file. The `structuralCouplings` list holds the same calls as the reasons, so it is shorter too. `riskLevel` can be lower than before for the same change. The call lists of `blastRadius` are the same. A library caller that builds `BlastEdge` by literal must add `callee_id`, and `derive_structural_couplings` takes the seeds and the packet as well.

### Calls that Rust would refuse are no longer linked (0762)

A Rust function or method is not the target of a call that cannot see it, or that has another number of arguments than it has parameters (`docs/Call-Resolution.md`). A Rust method call named `build`, `close`, `finalize` or `query` on a value of unknown type is `AMBIGUOUS` instead of linked by its name alone. Callers, impact, affected flows, coupling, centrality and dead-code results change. A call graph built by an older release reads as `incomplete`: run `ledgerful index --incremental`, which also reads every Rust file again, once. The post-commit hook does the same when the work fits its time budget. A baseline stored by an older release holds the old links; build the call graph again and store a new one. A library caller that builds `ResolveInput` or `CallEdge` by literal must add `reach` and `args`. No migration and no `schemaVersion` change.

### Plain calls follow their import (0760)

A call of an imported function (`use crate::a::load; load()`, relative TypeScript and JavaScript imports, and Python `from` imports) is linked to the function that the import names, also when other files have one of that name. A name imported from another crate, a parameter and a local variable are no longer linked to a project function of the same name. Callers, blast radius, suggested tests, dead code and the dashboard can change. The call graph of an older index reads as incomplete until `ledgerful index` runs once.

### Only functions count as untested (0755)

`testGaps` of `impact` and `scan --impact`, and `testCoverage` of `change-context`, hold only symbols that the test mapping can link (functions, and methods of Rust `impl` blocks). Types, constants, modules and other kinds are gone from it, so the list is shorter and its counts are lower for the same change. `scan --pr` counts files and does not change.

### Symbol and test ids of the code graph changed (0759)

Ids were `urn:ledgerful:symbol:<qualified name>` and `urn:ledgerful:test:<qualified name>`. They are now `urn:ledgerful:symbol:<file>::<qualified name>` and `urn:ledgerful:test:<file>::<qualified name>`, with the file path relative to the repository. Run once per repository:

```bash
ledgerful index --incremental --analyze-graph
```

Until then `graph path`, `graph export`, `viz`, `ledger graph` and the `notice` of `/api/knowledge-graph` say that the graph must be refreshed. An older release can still open the store, but if it writes to it, the newer release asks for a refresh again.

- A script that holds an old id can pass it to `graph path`, `graph export --entity` or `viz --entity`: it counts as its name. If several symbols have the name, the command lists them.
- Read a node's `file_path` and `qualified_name` metadata instead of taking its id apart.
- Calls that could not be resolved are no longer edges.
- A graph build removes the symbol and test nodes and their build and `watch` edges before it writes, and any other edge to a symbol that is gone.
- `ConfidenceScorer::new` of the library no longer takes a graph store.

### The environment now wins over project model values (0747)

A value in `.ledgerful/config.toml` used to win over `LEDGERFUL_LOCAL_MODEL_URL` and the other model variables, so they had no effect after `init`. Now a model variable that is set wins, key by key: `LEDGERFUL_LOCAL_MODEL_URL`, `LEDGERFUL_LOCAL_EMBEDDING_URL`, `LEDGERFUL_LOCAL_GENERATION_URL`, `LEDGERFUL_EMBEDDING_MODEL`, `LEDGERFUL_GENERATION_MODEL`, `LEDGERFUL_RERANK_MODEL`, `LEDGERFUL_EMBEDDING_DIMENSIONS`, `LEDGERFUL_DISABLE_HNSW`, `LEDGERFUL_LOCAL_CONTEXT_WINDOW`, `OLLAMA_CLOUD_URL` and `OLLAMA_CLOUD_MODEL`. Check for leftover variables, `LEDGERFUL_EMBEDDING_DIMENSIONS` above all: with another width than the stored one, the next `ledgerful index --semantic` builds the semantic index again. Provider keys are unchanged: a key in the config still comes first.

`init` no longer writes model server addresses, so a new project has none until you choose one. The two addresses that earlier templates wrote still work, but count as not chosen: a machine choice and `LEDGERFUL_LOCAL_MODEL_URL` win over them.

`ledgerful config models` writes `machine.toml` in the user config directory. It stands above project values, for existing projects too. See [installation](installation.md#models-on-this-machine). With a choice made, `local_model.base_url` is empty in the effective config and the address is in `generation_url` or `embedding_url`. An unusable or empty file turns both sides off, and a choice on either side means that no rerank model is used. A library caller that matches on `ForbiddenCause` or `RowOrigin` has a new `Machine` variant to handle.

### A failed local model no longer goes to the cloud (0747)

Before, when a local model was configured and did not answer, failed or was refused, Ledgerful sent the request to a configured cloud provider. Now it stops, says what failed and sends nothing. `ask` still shows the retrieved context where it did without a cloud provider, and exit codes are those of a failed local model. If you rely on the switch, choose the cloud once for the computer, with your provider (`openrouter`, `ollama_cloud` or `gemini`):

```bash
ledgerful config models --answers cloud --provider openrouter
```

For one question, name it instead: `ledgerful ask --backend open-router "..."` (or `ollama-cloud`, `gemini`).

Also changed:

- A cloud `--backend` goes to the named provider at once, and to no other. Before, a local server that answered was used for `ollama-cloud` and `open-router`, and without one Ollama Cloud was tried first. Without a key for `ollama-cloud` or `open-router` the command now stops and says so.
- With a local model configured, the cloud entries of an `[ask.providers]` list are not used unless `--backend` names one, and then only that one. A repository can carry this list, so it is not your choice.
- The interactive "Try with Gemini instead?" question now defaults to no.
- Without a local model and without `--backend`, configured cloud providers work as before.

### Exported documents that no longer exist (0738)

`ledgerful index --export-docs` no longer writes `adr_staleness`, `call_graph_detail`, `change_hotspots`, `coverage_gaps`, `data_flow_diagram`, `dependency_health`, `federation_summary`, `observability_signals`, `semantic_neighbors`, `service_boundary`, `symbol_table` or `token_provenance`: they were empty, held one sentence or listed internal ids. `--export-docs --doc-type` now refuses these and other unknown names, and `--doc-type` alone, which did nothing, is an error. Files that an older release wrote stay in `.ledgerful/docs`; delete them if you do not want them. The Rust items `ledgerful::docs::generator`, `docs::templates` and `docs::types` are replaced by `ledgerful::docs::export`.

### Exact semantic search and one index rebuild (0743)

`ledger.cozo` keeps its format, and an older Ledgerful can still open it. The first `ledgerful index --semantic` builds the vector index of an existing store again, once, because row changes by older versions left wrong link counts in it, and removes the text index `snippet_embedding:fts_idx`, which no query read. Embeddings are kept. Results can change, because a query now compares with every vector in stores of up to about 50,000 snippets, where the index used to miss some near ones.

The graph file is now read through a memory map. If the disk or a network share that holds `.ledgerful/state` fails during a read, the operating system can end the process instead of reporting an error. On Windows, another program cannot shorten or replace `ledger.cozo` while Ledgerful has it open.

### Links that the language does not allow are gone (0753)

A call was linked by name even when the language rules that out. Now a symbol of another language is never the target (JavaScript with TypeScript, and C with C++, count as one), a plain Rust call `name()` never reaches a method, nor a function of another file that the calling file does not import, and a Rust method call or plain call in product code does not reach a `tests`, `benches` or `examples` program by name alone. A call between C or C++ and another language that loses its target this way is `AMBIGUOUS`. Where one possible target is left, the call is now `RESOLVED`. Callers, impact, affected flows, coupling, centrality and dead code change. `dead-code` counts as unknown, not dead: implementations of a project trait's method that is called or is an entry point, every `Drop::drop`, possible foreign functions, free Rust functions that an unlinked plain Rust call names, and what these call. A Rust function exported by `wasm_bindgen`, `napi`, `pyfunction`, `pymodule`, `uniffi::export` or `no_mangle` is public API. A call graph built by an older release reads as `incomplete` until it is built again: run `ledgerful index --incremental`; the post-commit hook also does so when the build fits its time budget. Until then `dead-code --prune` is refused, unless `--auto-index` builds the graph first. A baseline stored by an older release holds the old links: `baseline compare` and `architecture check --baseline` can then report a regression, or `unknown`, without a change of your code, and fail with `--fail-on-regression` or `--fail`. Build the call graph again and store a new baseline under a new name. A library caller that builds `ResolveInput` by literal must replace `rust_files` with `files`, from `file_facts`, which replaces `rust_file_ids`. No migration and no `schemaVersion` change.

### `Self::` calls and calls with type arguments are linked (0740)

A Rust call `Self::name()` was never linked. It is now linked to `name` of the same type in the same file, and stays `UNRESOLVED` when there is none. A call with type arguments, such as `x.get::<T>()` or `size_of::<T>()`, was stored as `TRAIT_DISPATCH` under the whole text before `::<`. It is now a `METHOD_CALL` named `get` or a `DIRECT` call named `size_of`, and Rust no longer produces `TRAIT_DISPATCH`. `Type::<T>::new()` is read as `Type::new()`. A method counts as unknown, not dead, when an unlinked `Self::name()`, `Self::Assoc::name()` or `<T as Trait>::name()` call has its name. A call graph built by an older release reads as `incomplete` until it is built again: run `ledgerful index --incremental`. No migration and no `schemaVersion` change.

### The graph store waits for another process (0741)

`ledger.cozo` keeps its format; nothing has to be built again. While another process writes to it, each write to the graph waits up to five seconds and then fails with `database is locked`; a command that tries several writes can wait longer. Before, opening the file and writing search vectors were tried again a few times within about three seconds, and other graph writes failed at once. A write transaction now keeps other writers out from its start, not from its first write. A graph query that looks up rows one by one can also keep a writer waiting until the query ends.

Before this version, two processes that created the graph in the same file at the same moment could mix its rows. An existing file is not repaired. If a graph shows nodes or links that make no sense, stop every Ledgerful process, move each file in `.ledgerful/state` whose name starts with `ledger.cozo` into a new folder there, and run `ledgerful index --analyze-graph`. Do not delete the moved files: the new graph does not hold what is not in the index, such as nodes that `ledgerful ledger commit` added, imported advisories, SCIP links and ledger or bridge rows. Embeddings come back with `ledgerful index --semantic`.

### Rust method calls are no longer linked by name alone (0739)

A Rust call `x.name()` was linked to the only function or method of that name in the index, so `path.join()` could count as a call of your own `join`, and `result.expect()` as a call of your own method `expect`. Now such a call never reaches a free function or a file of another language, and a name of the Rust standard library is linked only for `self.name()`, to the method of the same type in the same file. Callers, affected flows, coupling, centrality, dead code and exported documents change. A method without a known caller counts as unknown, not dead, when an unlinked call has its name, and so does a function that only such a method calls. `dead-code --prune` offers only symbols whose findings say they are unreachable from the entry points, so a low `--threshold` offers fewer than before. A call graph built by an older release reads as `incomplete` until it is built again, also in a repository without Rust: run `ledgerful index --incremental`; the post-commit hook also does so when the build fits its time budget. Until then `dead-code --prune` is refused, unless `--auto-index` builds the graph first. A library caller that builds `ResolveInput` or `CallEdge` by literal must add the new fields. No migration and no `schemaVersion` change.

### Rust logging and telemetry are counted anew (0737)

For Rust, `loggingCoverageDelta` counts each use of `trace!`, `debug!`, `info!`, `warn!` and `error!` once (bare, `tracing::` or `log::`). `telemetryCoverageDelta` counts spans (`span!`, `info_span!` and so on) and `#[instrument]`; it held the same rows as logging before. Uses in `#[test]` functions and `#[cfg(test)]` modules no longer count. A migration marks the stored counts of an existing index as old. Until `ledgerful index --incremental` builds them again, no logging, error handling or telemetry delta is reported, for any language, and `change-context` says that risk reasons may be missing. "An older release cannot write after the update (schema 64)" says what an older release can still do after the migration.

### Calls through an imported Rust type are resolved (0731)

A call such as `Type::method()` on a type imported with a local `use` was stored as `UNRESOLVED`. It is now `RESOLVED` or `AMBIGUOUS` when the index holds matching methods, so callers, affected flows, coupling, centrality and dead-code results can change. A call graph built by an older release reads as `incomplete` until it is built again, also in a repository without Rust, where no link changes: run `ledgerful index --incremental`; the post-commit hook also does so when the build fits its time budget. Until then `dead-code --prune` is refused, unless `--auto-index` builds the graph first. No migration and no `schemaVersion` change.

### Only changed routes and data models are risk reasons (0732)

Every route and data model that the index held for a changed file was a reason with a risk weight, changed or not. Now only those that the change adds, edits or removes are, so `riskLevel` and `riskReasons` can be lower than before (High then started above 50, Medium above 20; since 0819 the level follows the strongest reason). A removed route reads `Public API removal: {method} {path}` and a removed model `Data model removed: {name} ({kind})`, so a change that removes or renames one can read higher than before. A new file, or a new route that is not indexed yet, is now named from its text. `apiRoutes` and `dataModels` are unchanged. A library caller that builds `ChangeBasis` by literal must add `surfaces`, and one that builds `ExtractedRoute` must add `arguments` and `router_calls`. `schemaVersion` is unchanged.

### A predicted rule match adds to the full plan (0730)

When a `[[overrides]]` rule in `rules.toml` matched only a file that was predicted to be affected, a full plan held that rule's commands in place of the automatic checks (whitespace, format, lint, the `ci` tests, tests of other languages). It now holds both, so such a run can take longer, and a check that was left out before can fail. A full plan is built by `ledgerful verify --scope full`, and in the quick check for shared infrastructure files and with `--allow-full-fallback`. Global commands and rules that match a changed file replace the automatic checks as before.

### The full check takes path rules from the work tree (0734)

`ledgerful verify --scope full` took the changed files for `[[overrides]]` in `rules.toml` from the saved impact report only. It now reads them from the work tree, as the quick check does, so it can plan other commands than before, including with no saved report. A saved report of the same change (same files, same `HEAD`) is still used with its predictions. Otherwise predictions are computed from the live change, which holds no symbols. On a clean tree a saved report counts only when it was made at the commit that is checked out, for example by `ledgerful scan --impact --base-ref main`; after a new commit the plan is the one without path rules, and a warning says that the report was not used. The MCP preview `verify_plan` makes a new scan of the work tree, as before: it knows no report of a branch. Its scan leaves the saved report as it is. `verify --health` looks for the programs of the same path rules; it does not say when the change cannot be read.

When the changed files cannot be listed (for example with a damaged `.git/index`) and `rules.toml` has `[[overrides]]`, no path rule of an old report is applied. The plan says so in `fallbackReason`, so `selectionEvidence.basis` reads `fallback-full`. The same applies to the `--scope fast --allow-full-fallback` plan in that case.

### Settings, data models, error handling and routes stay in the index after a commit (0724)

The commit hook, `--auto-index`, the repair of the quick check and `watch` deleted the environment variable references, data models and logging, error handling and telemetry patterns of each file they indexed again. They are now written again. `riskLevel` and `riskReasons` after a commit include them, so a level that read `low` can now read `medium` or higher. API routes are written again too, also the handler of a route whose file did not change. A run that indexes more than 100 files or 2 MiB of files again (deleted files do not count) writes none of these rows and says that they can be missing; run `ledgerful index --incremental` after such a commit.

An index built by an older release can have such holes: until `ledgerful index --incremental` runs once, outputs say that rows can be missing and `ledgerful index --check --strict` exits 1. `affectedFlows.status` has a new value, `incomplete`, and `freshness[]` / `surfaces[]` can hold a new row `derived`. A library caller that builds `ClassifySurfaceFreshness`, `ObservabilityStats`, `EnvSchemaStats`, `ConfigureEnvelope`, `IndexedFileWithEdges` or `ParsedFileJob` by literal, or matches `AffectedFlowsStatus` exhaustively, must add the new field or arm. `schemaVersion` is unchanged.

### One reason per variable and file, changed symbols in reviews (0723)

A variable that one changed file reads several times gave one reason and a risk weight of 15 for each read. It now gives one of each, so `riskLevel` can be lower than before (High then started above 50, Medium above 20; since 0819 the level follows the strongest reason). `envVarDeps` holds one entry per variable and file, and `traceEnvVars` loses the repeats within a file but can still list a variable twice when two files read it; when a file both reads and writes a variable, the one entry names one kind. `affectedSymbols` of `review --json` now lists changed symbols first, then names whose change is unknown, and can be shorter or empty; a deleted file names no removed symbols there. The editor gives fewer `Public symbol in a changed file` notes: only for symbols that a risk reason names. Where the lower total drops the level, the web health score rises with it, and the Gemini model choice can move from the deep model to the fast one. The reason text of an environment prediction changed from `New env var dependency: {name}` to `Undeclared env var in a changed file: {name}`. A library caller that builds `ImpactHistoryOpts` or `ChangeBasis` by literal must add `head_commit`. `schemaVersion` is unchanged.

### A Rust or unplanned quick check with no step no longer reads as passed (0721)

In quiet mode, `ledgerful verify --scope fast` on a Rust project whose root `Cargo.toml` is missing, cannot be read or does not parse, or a project without a planner, that planned no step ended with `Verification passed`. It now ends with a `No checks ran:` line, a verbose run prints that line too, and the saved run carries `noChecks`, so `review`, `ledger audit` and the health and history endpoints do not count it as a pass, and `ledger status --global` reports `NO_CHECKS`. The policy rule `verification_must_pass` and the ledger detail run list still treat it as a pass. Exit codes, `ok`, `--json` output of the run and `schemaVersion` are unchanged.

### A post-merge hook records merge commits (0726)

`ledgerful init` now installs a `post-merge` hook, and `doctor --apply-hook-refresh` and `update --repair-hooks` add it where the post-commit block is installed. It runs `LEDGERFUL_POST_MERGE="post-merge:${1:-0}" ledgerful internal hook-post-commit`; an older program ignores the variable. A merge that Git commits itself no longer links an open PENDING transaction without a `Ledger:` line. A library caller that builds `PendingHookTx` by literal must add `merge_parents`.

### Pre-push hook template v3 (0721)

The verify block of the pre-push hook now runs `LEDGERFUL_PRE_PUSH="$1" ledgerful verify --scope fast`. `ledgerful init` and `doctor --apply-hook-refresh` refresh v2 and unstamped blocks; customised blocks are left alone. An older program ignores the variable. Behaviour changes only with the new `[verify] pre_push = "committed"` setting. A library caller that builds `VerifyConfig` by literal must add `pre_push`.

### A saved verification says what it covered (0722)

Additive output. `latest-verify.json`, the rows of `verify-history.json` and the stored plan in SQLite gain an optional `coverage` object. `review --json` gains it on verification items, and `ledger audit --json` gains `ciTrendCoverage` and `coverage` on `ciTrendNoChecks` items. The `review` text output gains a line that lists the saved runs of the current commit, and the `ledger audit` text trend names what each run covered. There is no migration. Exit codes, `ok`, `ciEvidence.status` and `schemaVersion` are unchanged. A row saved by an older version has no value and reads as not recorded. An older binary ignores the field and drops it from `verify-history.json` when it rewrites that file.

A library caller that builds `VerificationReport`, `VerifyHistoryRecord`, `VerificationContext`, `ReviewCiNoCheckItem`, `CiTrendNoCheckItem` or `ReviewCiItem::VerifyHistory` by literal must add `coverage`. A literal of `ProjectAuditReport` cannot be built outside the crate, as before.

### Verify names changed sources without a known test (0718)

`VerifyCliJson` and `VerifyDryRunJson` gain `changed_sources_without_tests: Vec<String>`, serialized as the optional `changedSourcesWithoutTests` key and left out when empty. A library caller that builds either struct by literal must add the field. Exit codes, `ok`, `refused` and `schemaVersion` are unchanged.

### Review and audit list runs that checked nothing separately (0712)

| Before | After |
|---|---|
| `ledgerful review --json` listed a run saved as "no checks ran" in `ciEvidence.items` or `ciEvidence.historical` as a passed run | The run appears only in `ciEvidence.noChecks` or `ciEvidence.historicalNoChecks` with its reason. When the current commit has only such runs, `ciEvidence.status` is `unverified`, not `ok` |
| `ledger audit --json` added `true` to `ciTrend` for such a run, and the text report printed `PASS` | `ciTrend` holds only runs that checked something. Such runs are in `ciTrendNoChecks`, and the text report prints `NO CHECKS (reason)` |

A consumer that counts passes from `items`, `historical` or `ciTrend` will see fewer of them on projects with such runs. The new fields are left out when there is nothing to report, so output for a history without the marker is unchanged. A failed run stays a failure even when it carries the marker. A run saved by an older build has no marker and still reads as a pass.

### Verify result wording on a Deno, Python or Go fast check (0698)

**Changed stdout line; additive JSON; breaking for in-tree struct literals (0.x, no package bump, no migration):**

| Before | After |
| :--- | :--- |
| `ledgerful verify --scope fast` on a Deno, Python or Go project ended a successful run in quiet mode with the line `Verification passed` (verbose, failed, refused and dry runs did not end with that line) | in quiet mode a real pass prints `Verification passed: <n> check(s) ran and succeeded (<names>).`; a pass that ran only the whitespace checks prints `Only whitespace checks ran and passed (...)`; a run in which nothing was checked prints a line that begins `No checks ran:` |
| `VerifyCliJson` and `VerifyDryRunJson` had no `fast_check` field | both gain `fast_check: Option<FastCheckJson>`, serialized as the optional `fastCheck` key; a library caller that builds either struct by literal must add `fast_check: None` |

Exit codes, `ok` and `schemaVersion` are unchanged. A script that tested for the exact line `Verification passed` on these runs should, in quiet mode, match one of the three prefixes a successful run's result line now starts with (`Verification passed:`, `Only whitespace checks ran and passed` or `No checks ran:`), or read `ok` and `fastCheck.coverage` from `--json` (`ok` stays `true` on a run with no checks); in verbose mode a real pass prints no aggregate pass line.

### Verify saved record of a run that checked nothing (0699)

**Additive saved-record key; behaviour change for dashboard readers; breaking for in-tree struct literals (0.x, no package bump, no migration):**

| Before | After |
| :--- | :--- |
| A `ledgerful verify --scope fast` run on a Deno, Python or Go project in which no check ran was saved as an ordinary pass with no record of that fact | The run is saved as "no checks ran" with its reason: `noChecks` in the SQLite `verification_runs.plan_json` column and in `.ledgerful/reports/latest-verify.json`, and `no_checks` in `.ledgerful/reports/verify-history.json`. `overall_pass`, `passed`, `ok`, the exit code and every gate are unchanged |
| `GET /api/verify/health` derived its status from the latest run only, and `ledger status --global` reported `PASS` or `FAIL` | Health describes the latest run that checked something and, when the latest run checked nothing, adds a `message` that starts `The latest verification run ran no checks` (a healthy dashboard card does not show the note); `GET /api/verify/history` counts such a run as neither passed nor failed; `lastVerifyResult` gains `NO_CHECKS` as a third value |
| `VerificationReport`, `VerificationContext` and `VerifyHistoryRecord` had no `no_checks` field | each gains an optional `no_checks` field (`Option<String>`, serialized as `noChecks` on `VerificationReport` and as `no_checks` on `VerifyHistoryRecord`); a library caller that builds any of them by struct literal must add `no_checks: None` |

No migration: an older record has no marker and reads as a pass, and an older binary ignores the marker (it can drop `no_checks` from `verify-history.json` when it rewrites that file; the SQLite row and `latest-verify.json` keep it). In 0.2.25, `verification_must_pass`, the ledger detail run list, `ledgerful review` CI evidence and the `ledger audit` trend still treat such a run as a pass, so the owner's rule is only partly implemented. Review and audit changed after 0.2.25; see the 0712 entry. The published OpenAPI description of the health endpoint is not refreshed by this change.

### Verify result wording and stop on a Node fast check (0705)

**Changed stdout lines; one exit code from 0 to 1 for the new stops and one from 1 to 0 for `CONTRIBUTING.md`; additive `fastCheck.language` value (0.x, no package bump, no migration, no struct change):**

| Before | After |
| :--- | :--- |
| `ledgerful verify --scope fast` on a Node-owned project ended a successful quiet run with the line `Verification passed`, whether or not a check ran | a real pass prints `Verification passed: <n> check(s) ran and succeeded (<names>).`; a run that checked nothing prints a line that begins `No checks ran:` and its reason and exits 0 |
| A lone `.gitignore` (a document again since 0840) or `.nvmrc` file exited 0 with no check run (old exit code measured by E1/E2); for a lone `.npmrc`, `bun.lock`, `bun.lockb`, `.mts` or `.cts` file, a non-document file under `docs/` (`docs/notes.txt`, `docs/Makefile`, `docs/x.mts`), a stray hidden or editor file (`.DS_Store`, `.editorconfig`, `.env`, `.idea/workspace.xml`) or a source file renamed to a document path, the base dry run planned no step and did not refuse (old exit code not measured for these rows). This also applied to such changes in a project whose `test` script is not exactly `node --test` | these changes stop with exit 1, the Node planner's reason and its remedy sentence (on a project whose `test` script is `node --test` the reason names the path where it can); a source renamed to a document path reports `no Node source or test file to run among the changed paths` (measured by probe B17). The reason is the first applicable cause in the planner's order, so on a project whose `test` script is not exactly `node --test` every such stop carries the no-`test`-script text, which does not name the file. A change to `package.json`, `package-lock.json`, `yarn.lock` or `pnpm-lock.yaml` already stopped and still does |
| A lone `CONTRIBUTING.md` change exited 1, refused with `no Node source or test file to run` (measured by probe B4) | it exits 0 as a documents-only change and prints its `No checks ran:` line |
| A lone `NOTICE` change exited 0 and printed the bare `Verification passed` (measured by probe B16) | it exits 0 as a documents-only change and prints its `No checks ran:` line; the other root project documents (`AUTHORS.md`, `CODE_OF_CONDUCT.md`) are treated the same way (old exit code not measured) |
| `fastCheck.language` was `deno`, `python` or `go` | `fastCheck.language` gains the value `node`; a Node run that checked nothing is saved with the 0699 "no checks ran" marker (`noChecks` / `no_checks`) |

There is no struct change (`FastLanguage` is `pub(crate)`). Because the pre-push hook runs `ledgerful verify --scope fast`, an untracked, non-ignored `.DS_Store`, `.editorconfig`, `.env` or `.idea/workspace.xml` on a Node project now blocks a push until it is committed or git-ignored; the other remedies are `ledgerful verify --scope fast --allow-full-fallback` and setting `verify.mode = "explicit"` and `[[verify.steps]]` in the project config. Exit codes of runs that passed by running a check are unchanged, and `--scope full` on a Node project is unchanged.

### Verify execution assurance (0555)

**Additive JSON; breaking for in-tree callers of `VerifyCliJson::from_report` (no package bump, no migration):**

| Before | After |
| :--- | :--- |
| `from_report(report, scope_requested, matched_steps)` | `from_report(report, scope_requested, matched_steps, execution_assurance)` |

New executed and dry-run JSON objects include `executionAssurance`. An old reader that ignores unknown fields still parses the root object (`schemaVersion` 1). `testCasesRun` is `null`, not an omitted zero. Human quiet success prints one assurance line before `Verification passed`.

### Fallible semantic hash lookup (0553)

**Breaking for library callers of `SemanticDiscovery` (0.x, in-tree only; no schema, migration or package-version change):**

| Before | After |
|---|---|
| `is_file_hash_current(&self, path_key: &str, hash: &str) -> bool`, where a failed Cozo read was folded into `false` | `is_file_hash_current(...) -> Result<bool>`: `Err` means the lookup failed and nothing is known |
| No direct way to read the stored hash | New `stored_file_hash(&self, path_key: &str) -> Result<Option<String>>` (`Ok(None)` = no stored row; `Err` = lookup failed) |
| A read error's `false` authorized `clear_rows` to delete snippets and the stored hash | Callers handle `Err` explicitly; a lookup failure is never deletion authority (cleanup keeps rows and counts `lookup_unknown`) |

### Working-tree `--timeout` omitted is a 25s overall Instant (0419)

**Breaking for scripts that treated omitted `--timeout` on working-tree `change-context` / `impact` / `scan --impact` as unbounded:**

| Before | After |
|---|---|
| Omitted `--timeout` left `overall_deadline = None` (0389 fence) | Omitted `--timeout` resolves to 25s (same CLI > env > config > 25 as prospective) |
| Unindexed `symbols` complexity fallback ran | Default Instant skips that fallback (`hotspots[].complexity` stays 0 when `project_symbols` has no row; score formula unchanged) |
| History walk used the full 45s when no Instant | `capped_by_overall` may emit a history-only `completeness` (`scope` omitted) |

`--timeout 0` still disables the wall clock (unbounded; may hang). History stays `[hotspots] history_budget_secs` (default 45). Completeness keys / MCP `{content,isError}` / `schemaVersion` unchanged. Persist skip on overall stop stays 0374.

### Semantic index recreates stored width (0377)

**`index --semantic` opens at preferred width (configured > probed), not stored.** When that differs from the stored `snippet_embedding` column (or the stored dim is unreadable), the command **drops FTS + HNSW + the relation and truncates `semantic_file_hash`**, then re-embeds. This is destructive and intended. Query/Ask (`SemanticDiscovery::new`) still open stored and never HP3-drop. After a width wipe, bare `index --semantic` is `cold-store` / full. `--semantic-dry-run` `embedding_dimensions` is that preferred width (`0` / human `unset` when neither configured nor probed).

### Semantic query no longer guesses 384 (0351)

**`SemanticDiscovery::new` no longer defaults unset `local_model.dimensions` to 384.** Query paths resolve configured > probed > stored `snippet_embedding` width. If none of those is a positive dim, construction returns an error; `search --semantic` falls through to BM25 instead of exiting. Ask does not create or drop the stored relation on mismatch. Sample config uses `dimensions` (not `embedding_dimensions`).

### Unscoped `audit` / `ledger audit` `--timeout` is overall emit (0350)

**Breaking for scripts that treated `audit --timeout` / `ledger audit --timeout` as the 0308 history-walk budget:**

| Before | After |
|---|---|
| `--timeout` wrote `[hotspots] history_budget_secs` for the unscoped hotspot walk | `--timeout` is the **overall unscoped audit emit** budget (default 25s omitted; `0` disables) |
| Instant started after storage + SQL | Instant + cancel before sqlite-only open |
| History-only `completeness` | Overall stop is `completeness.scope=overall` + stderr `audit stopped: overall budget` |

History-walk seconds stay `[hotspots] history_budget_secs` (default 45) / `LEDGERFUL_HISTORY_BUDGET_SECS`, capped by the overall Instant. Entity-scoped `ledger audit <entity>` still ignores `--timeout`. Env `LEDGERFUL_AUDIT_OVERALL_BUDGET_SECS` / `[audit] overall_budget_secs`.

### `hotspots` list/explain `--timeout` is overall emit (0349)

**Breaking for scripts that treated `hotspots --timeout` as the 0308 history-walk budget:**

| Before | After |
|---|---|
| `--timeout` wrote `[hotspots] history_budget_secs` for the git walk | `--timeout` is the **overall list/explain emit** budget (default 25s omitted; `0` disables) |
| Explain ignored parent `--timeout` / `--commits` / `--json` | Explain honors parent flags; `--json` emits `kind: hotspotExplanation` |
| History-only `completeness` | Overall stop is `completeness.scope=overall` + stderr `hotspots stopped: overall budget` |

History-walk seconds stay `[hotspots] history_budget_secs` (default 45) / `LEDGERFUL_HISTORY_BUDGET_SECS`. Place `--timeout` / `--commits` **before** `explain`. `hotspots trend` / `hotspots budget` still accept parent `--timeout` as a documented no-op. Unscoped `audit` `--timeout` is an overall emit budget (0350).

### `hotspots trend` default bounds (0151)

**Breaking for scripts that parse the default dump:**

| Before | After |
|---|---|
| Default human = full timestamp×file matrix (~MB on large history) | Default = **top-20 file summary** (`--limit`, default 20) |
| Default `--json` = `{ history_available, bootstrap_hint, entries[] }` (snake_case, no schemaVersion) | Default `--json` = schemaVersion **1** summary envelope (`mode`, `files[]`, camelCase `historyAvailable` / `bootstrapHint`; no `entries`) |
| Full matrix always | Full matrix: `hotspots trend --all` / `--all --json` (entries keep snake_case keys) |
| Entity filter only | Entity still via `--entity` (mode `entity`; ignores `--limit` / `--all`) |

Restore pre-0151 matrix: `ledgerful hotspots trend --all` (human) or
`ledgerful hotspots trend --all --json` (entries).

### CLI Additions

Phase 2 added:

- `hotspots`
- `federate export`
- `federate scan`
- `federate status`
- `daemon` behind `--features daemon`
- `impact --all-parents`
- `hotspots --json --dir --lang --all-parents`
- `verify --no-predict`
- `ask --narrative`
- reset recovery flags

The previously planned standalone `export-schema` command is implemented as `ledgerful federate export`.

### Verification Behavior

`verify` remains deterministic for identical repository/config/SQLite state. Prediction now uses:

- current repository import scanning
- latest impact packet data
- historical impact packets
- temporal couplings, read again from the Git history when no saved one applies to the change

Prediction degradation appears in `latest-verify.json` under `prediction_warnings`.

### State And Reports

Phase 2 state is still repo-local under `.ledgerful/`. Important generated artifacts include:

- `.ledgerful/reports/latest-impact.json`
- `.ledgerful/reports/latest-verify.json`
- `.ledgerful/reports/fallback-impact.json`
- `.ledgerful/state/ledger.db`
- `.ledgerful/state/schema.json`

SQLite migrations add symbol complexity columns and federation tables. Older databases should be allowed to migrate forward through `rusqlite_migration`; Phase 1 binaries should not be expected to understand Phase 2 data.

## Dependency Details

### rusqlite 0.40.1

- Keep SQL operations single-statement.
- Store Rust `usize` and `u64` values as `i64` when writing SQLite rows.
- The daemon opens SQLite read-only and must not execute write-capable PRAGMAs from that connection.

### tower-lsp-server 0.23.0

- The daemon uses `tower-lsp-server` 0.23 and `ls-types`.
- `LanguageServer` methods are native async trait methods.
- Tokio features must include runtime, stdio, macros, and time support.

### tree-sitter 0.26.x

- Rust, TypeScript, and Python parser crates should be upgraded together.
- Re-run symbol, import/export, runtime usage, and complexity tests after parser changes.
- Complexity behavior is intentionally native; the `arborist-metrics` decision is documented in [architecture/arborist-metrics-decision.md](architecture/arborist-metrics-decision.md).

### gix 0.84.0

- `gix` is pre-1.0 and changes quickly.
- Re-check status, diff, first-parent traversal, and tree-diff assumptions after upgrades.
- Temporal tests include a real git fixture for first-parent behavior.

### Gemini CLI

- Ledgerful shells out to `gemini --model <selected-model> --prompt ""`.
- Missing Gemini CLI must produce: `Gemini CLI not found. Install Gemini CLI to enable narrative summaries.`
- Narrative mode uses one structured prompt rather than the generic question template.

## Validation After Changes

Run:

```powershell
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo nextest run --workspace --all-features
```

For daemon-specific changes, also run:

```powershell
cargo test --all-features --test daemon_lifecycle -- --test-threads=1
```
