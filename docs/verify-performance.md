# Verify Performance Guide

This document explains the speed levers available for `ledgerful verify` and
their safe combinations.

## Fast vs full scope boundary

- `ledgerful verify --scope full` runs the configured full tier: `cargo fmt`, `cargo clippy`, `cargo nextest run --workspace --all-features --profile ci` when that profile exists, doctests, and `--profile slow` when that profile exists. On a Python-only project (see Python projects below) the full plan is the two whitespace checks plus `python -m pytest` when the project has a test-named file. On a Go-only project (see Go projects below) the full plan is the two whitespace checks plus `go test ./...` when the project holds a counted `.go` file. The configured full tier is not population completeness and does not establish affected-test coverage. `results-recorded` means command results were recorded. CI is split jobs
(fmt, clippy, `test`, `test-slow`), not one `verify` invocation.
- `ledgerful verify --scope fast` is the **local convenience gate**. The pre-push
hook uses this scope.

### What `--scope fast` actually runs (when ScopedOk)

When scoped selection succeeds, the plan includes three steps
(`src/verify/plan/scoped.rs` → `build_fast_scoped_plan`):

1. `cargo fmt --all -- --check` — always
2. `cargo clippy --all-targets --all-features -- -D warnings` — always
3. Scoped `cargo nextest` (or equivalent) selected via `test_mapping` for
   changed files — **this** is the only part that is scoped

So a successful scoped fast run still shows fmt → clippy → tests. That is
intentional: fmt and clippy are cheap and catch issues the test suite does not.

### What `--scope fast` runs on a Deno project

A repository whose only recognised project is a Deno project (a root `deno.json` or `deno.jsonc` that parses, no Rust project, no Node `package.json`, and not both Deno config files) is planned from the changed files and the files next to them, not from `test_mapping`, so it skips the freshness gate:

1. `deno fmt --check <changed script files>`
2. `deno lint <changed script files>`
3. `deno test --cached-only <test files>`

Script files are `.ts`, `.tsx`, `.js`, `.jsx`, `.mjs` and `.cjs`. The test files are the present changed test files with extension `.ts`, `.tsx`, `.js`, `.jsx` or `.mjs`, plus, for each changed source file, the files in the same directory named `<name>_test.<ext>` or `<name>.test.<ext>` for one of those five extensions. The Deno fast plan never contains a Deno task (a full fallback can run one from the project config) and never passes an empty file list.

It refuses, with `--scope full` and `[[verify.steps]]` in the reason (or runs the profile-aware plan under `--allow-full-fallback`), when a changed source file has no such test file, when no test file results, when the Deno config declares a workspace or a `fmt`, `lint` or `test:ci` task, when a changed path is neither a script nor a docs path (a config file, a Rust file, a style sheet), when a script path contains glob characters or is missing on disk, or when the file arguments exceed 6000 bytes. On a Deno project, the planner refuses every changed path it is handed that is not a script or a document, also when that path is the only changed file: a config file, a lock file, a Rust file, a style sheet, an image outside `docs/`, or a shell script. Scripts under `packaging/` and the two `scripts/bump-manifests` scripts are refused too, and under `docs/` only document and image files (`.md`, `.mdx`, `.txt`, `.rst`, `.adoc`, `.png`, `.jpg`, `.jpeg`, `.gif`, `.svg`, `.webp`) count as documents, so `docs/build.sh` and `docs/examples/x.mts` are refused. On the live command, a Deno project (no Rust project at the root or nested) hands the planner every changed path of a legacy file type, as before, and now also every other path except those whose first component is `.ledgerful`, `.git`, `target` or `node_modules` and a `cargo` test shim; paths the configured watch-ignore patterns drop never reach the planner. A changed `deno.lock`, `deno.jsonc`, `.gitignore`, image outside `docs/`, `.mts` or `.cts` file is therefore refused, whether or not the repository has a scanned source file, and whether it is the only change or one of several; a change set that also touches shared infrastructure (for example `.github/workflows/**`) starts the full plan instead. Known limit: whether the Deno planner owns the repository is read from the working tree when `verify` runs, so deleting the only Deno config file, making it unparsable, or adding the second of `deno.json` and `deno.jsonc` leaves a repository it does not own; the change is then judged by whatever project results (another planner may own it and refuse), and when no planner owns it a change set of only non-legacy paths passes with no steps if there is no scanned source file. Known limit: the live check sees uncommitted and untracked changes only; once the tree is clean `--scope fast` plans no steps. A change set of only documents and images under `docs/` (or root cheap files such as `README.md`) still gets the zero-step plan. A repository that also has a Node `package.json`, or both Deno config files, keeps the refusal for a repository with no Rust project. The commands run from the process working directory, so run `verify` from the repository root (the pre-push hook does). The Engine does not check how Deno applies the project's own `fmt`, `lint` and `test` include and exclude settings to these file arguments. If the project's `deno.json` `exclude` setting or an ignore file excludes one of the passed files, Deno can skip it silently; nothing here detects that.

### Python projects

A repository is selected as a Python project when it has a root marker file (`pyproject.toml`, `setup.py`, `setup.cfg`, `requirements.txt`, `pytest.ini` or `tox.ini`), no Rust, Node or Deno manifest (not even a dangling link with a manifest's name), and none of these foreign root markers: `go.mod`, `go.work`, `pom.xml`, `build.gradle`, `build.gradle.kts`, `settings.gradle`, `settings.gradle.kts`, `build.sbt`, `CMakeLists.txt`, `Gemfile`, `composer.json`, `Package.swift`, `mix.exs`, `pubspec.yaml`, `build.zig`, `meson.build`, `MODULE.bazel`, `WORKSPACE`, `WORKSPACE.bazel`, `global.json`, `Directory.Build.props`. A repository with a Python marker and one of those foreign markers keeps the previous "no Rust project" refusal; a repository with a root `go.mod` and no Python marker, no other foreign root marker and no Rust, Node or Deno manifest is a Go project (see Go projects below); a `go.work` file without a root `go.mod` does not select a Go project. Detection of Python and foreign markers uses root file names only; no Python project file is read or parsed. So a Go, Java, C++ or other repository, or a docs-only repository with a root `requirements.txt`, that has a Python marker and none of those foreign markers is still treated as Python; and a genuine Python project that has one of those foreign markers at its root keeps the old refusal.

The plan is one step, planned from the changed paths and the files on disk, not from `test_mapping`, so it skips the freshness gate:

1. `python -m pytest <test files>`

The step runs from the directory the command is started in, so run `verify` from the repository root (the pre-push hook does). It needs `python` and pytest on `PATH`; a virtual environment is not activated for you. When `python` is missing the step fails with `Command not found: python` and the environment hint. When pytest is missing, or a selected file collects no tests (pytest exits 5 on the host probe), the step fails: that is a red result, not a pass.

A test file is a `.py` file (lowercase extension) whose file name without the final `.py` starts with `test_` or ends with `_test`. Selection is by file name only and never reads, imports or parses Python. It is a naming convention, not impact analysis: tests in other files that import a changed module are not run. For a changed script `D/<name>.py` (with a leading `src/` kept in `D`), the candidate test files are `test_<name>.py` and `<name>_test.py` in `D`, in `D/tests` or `D/test`, or under a root `tests/` or `test/` folder at the folder path `M` that is `D` with one leading `src` segment removed. A present changed test file selects itself, together with any convention tests for its own name, and every changed non-test script must have at least one candidate test file on disk. The convention refuses the layouts it cannot map to one test file: the flat `tests/test_<name>.py` for a source in a sub-package, deeper test folders, a mirror that drops a package root, Django-style `app/tests.py` or `app/tests/test_views.py` for `app/models.py`, tests named for a behaviour rather than a module, and test files whose names do not follow the convention (the project's `python_files` setting is not read). It also refuses a non-test `.py` helper under a `tests` or `test` folder (such as `tests/helpers.py`), a source whose `<name>.py` and `src/<name>.py` twins both exist when the only candidate test is under a root `tests/` or `test/` folder, and two selected test files that differ only in letter case (checked on every operating system).

Every changed path and rename source is checked. A changed path that is not a document and not a `.py` file the planner can use is refused with its path and the remedy: config and lock files (for example `pyproject.toml`, `setup.cfg`, `tox.ini`, `pytest.ini`, `requirements.txt`, `uv.lock`, `Pipfile`), `.pyi` and `.pyx` files, upper-case `.PY`, `conftest.py`, `__init__.py`, `setup.py` (which can affect many tests), anything under `packaging/`, the two bump scripts `scripts/bump-manifests.sh` and `scripts/bump-manifests.ps1`, and files of other languages. A changed `.py` path containing `%`, `^`, `[`, `]`, `*`, `?`, `{`, `}`, the sequence `::`, or a segment starting with `!` is refused. A missing changed script, a symbolic link, or a file reached through a symbolic link is refused. A deleted source runs its convention tests when it has them and is refused when it does not. No refusal list is empty; every refusal names the files and ends with the remedy ``run `ledgerful verify --scope full` (runs pytest only when test_*.py or *_test.py files exist) or set [[verify.steps]] in config``. The argument-limit refusal instead reports the file count and byte count rather than file names.

Only documents plan nothing. Documents are `docs/` prose and images with extension `md`, `mdx`, `rst`, `adoc`, `png`, `jpg`, `jpeg`, `gif`, `svg` or `webp` (a `.txt` file is a document only as a root project document, so `docs/notes.txt`, `docs/dev-requirements.txt` and `docs/CMakeLists.txt` are not documents), the root files `README.md`, `CHANGELOG.md`, `LICENSE`, `SECURITY.md` and the agent front doors (`AGENTS.md`, `Agents.md`, `Claude.md`), and root project documents whose stem is, ASCII case-insensitive, one of `README`, `CHANGELOG`, `CHANGES`, `HISTORY`, `NEWS`, `AUTHORS`, `CONTRIBUTORS`, `CONTRIBUTING`, `CODE_OF_CONDUCT`, `SECURITY`, `LICENSE`, `COPYING`, `NOTICE` with no extension or the lowercase extension `md`, `mdx`, `txt`, `rst` or `adoc` (for example `README.rst`, `CHANGELOG.rst`, `HISTORY.txt`, `AUTHORS`; `README.RST` is refused). A change set whose every changed path and rename source is one of those documents plans nothing. A change set that reaches the planner and holds `docs/conf.py` (a script) is planned with its convention test when one exists and is refused with the path and the remedy when none exists. A change set that reaches the planner and holds `docs/Makefile`, another non-document, non-script file under `docs/`, a `packaging/` file, or a config or lock file is no longer a zero-step pass: it is refused with the path and the remedy.

On the live command the dirty gate and the overlay hand the planner every changed path of a legacy file type, as before, and now also every other path except those whose first component is `.ledgerful`, `.git`, `target` or `node_modules` and a `cargo` test shim; paths the configured watch-ignore patterns drop never reach the planner. A lone `docs/make.bat`, `docs/notes.txt`, `docs/setup.cfg` or `docs/mod.pyi` is therefore refused ("outside what fast scope covers on a Python project"), and so is a lone `setup.cfg`, `tox.ini`, `pytest.ini` or `.pyi` change in a repository with no scanned source file; a document or image under `docs/` still gets the zero-step plan. Legacy-material non-document files under `docs/` such as `docs/Makefile`, `docs/_static/theme.css`, `docs/index.html` and `docs/requirements.txt`, and everything under `packaging/`, were already handed to the planner and refuse, and `docs/conf.py` is handed over too and is planned with its convention test or refused when none exists. The gate and the overlay read a rename's destination path and the planner reads both the destination and the source: `git mv src/pkg/mod.py docs/mod.txt` is refused, and a destination such as `docs/old.md` is handed over too, so the planner runs the rename source's convention tests, or refuses when none exists or when the source is one it does not own. Known limit: the Python planner is chosen from the working tree when `verify` runs, so a change that removes the project's only marker (for example `git rm setup.cfg` when it is the only Python marker; a marker with broken contents still counts, because the file is not parsed) or adds another ecosystem's marker leaves a project it does not own; the change is then judged by whatever project results (another planner may own it and refuse), and when no planner owns it a lone non-legacy change in a repository with no scanned source file passes with no steps.

No formatter, linter or type checker runs: none is on the Engine's allowlist and none is planned anywhere today. On a Python-only project (the fast planner's selection above) `--scope full` plans the two whitespace checks (`git diff --cached --check` and `git diff --check`) and, when the project holds a file named `test_*.py` or `*_test.py` (letter case ignored), one more step, `python -m pytest` with no path arguments. A Python-only project with no such file gets no pytest step: `--scope full` silently runs only the two whitespace checks. `--allow-full-fallback`, the full run that `--scope fast` starts when a change touches shared infrastructure (`src/config/**`, `.github/workflows/**` and the rest of the shared-infrastructure list, so the pre-push hook runs the whole suite on such a push), `verify --health` and the MCP `verify_plan` preview use the same plan, so the preview lists the step, and `ledgerful init` lists `python -m pytest` among its Initial Commands while its Detected Stack still reads None (Neutral). A Python marker beside a Rust, Node or Deno manifest keeps that ecosystem's plan and runs no pytest. The test-file search starts at the repository root and skips `.git`, `.ledgerful`, `node_modules`, `.venv` and `venv` at any depth, a root `vendor`, `deps_src` or `third_party` folder, `target` beside a `Cargo.toml`, any other folder whose name starts with `.`, folders named exactly `build` or `dist`, and any tree below the root holding a regular file `pyvenv.cfg`; symbolic links are neither followed nor counted. Two mismatches are documented limits: a test-named file that pytest does not collect (project settings change the patterns, or a helper with no tests) makes pytest exit 5 and the step fail; tests the search cannot see (a custom `python_files`, a `tests.py` layout, tests only under a root `vendor/`, `deps_src/` or `third_party/`, or behind a symbolic link) get no step and `--scope full` silently runs only the two whitespace checks, so list the step in `[[verify.steps]]`. The planner reads no pytest configuration. The step has the built-in 400 second automatic step ceiling: `--timeout` can lower it but not raise it, `suite_timeout_secs` does not apply, and a longer run fails the step (JSON `exitCode` 124). `[[verify.steps]]` or a `rules.toml` command replaces the automatic plan, pytest included (`verify --health` and the MCP `verify_plan` preview do not consult `[[verify.steps]]`, and `ledgerful init` consults neither). For a suite longer than 400 seconds, list `python -m pytest` in `[[verify.steps]]` with its own `timeout_secs` (the list replaces the whole automatic plan, so add the two `git diff` checks if wanted; a step without `timeout_secs` gets `default_timeout_secs`, 300 by default; configured steps are not capped by `--timeout`), or run `ledgerful verify "python -m pytest" --timeout <seconds>`, which runs only that command for exactly that long (600 seconds when `--timeout` is omitted). The step runs in the current working directory while the search starts at the repository root, so run `verify --scope full` from the repository root: from a subfolder it collects only that folder's tests and can pass green. `python` and pytest must be installed in the environment that runs the command (no virtual environment is activated); `verify --health` expects `python` on `PATH`, checks only that it is found, does not check pytest and runs nothing. pytest leaves `__pycache__/` and `.pytest_cache/` in the tree, which a later `--scope fast` can refuse as untracked files.

Known limits: the live check sees uncommitted and untracked changes only, so a committed `setup.cfg` change on a clean tree plans no steps (the pre-push hook sees that clean tree); shared-infrastructure paths such as `src/config/**` and `.github/workflows/**` still select the full plan on a Python project, which now includes `python -m pytest` when the project has a test-named file; on a tree that is not the Engine's own checkout, the non-Rust embedded-read lookup also runs before the planner, so a changed non-source file that a Python, Go or JS/TS source reads by a literal path (for example `README.rst` read by `setup.py`) is refused with the existing embedded-read reason; `python` and pytest must exist on `PATH`, otherwise the step fails visibly. On a repository with a Python marker and nested Rust crates but no root `Cargo.toml`, the selection can differ between change sets, because nested-crate discovery runs only for some change sets (when a changed path is in the cheap set, or when its verify materiality differs from its legacy materiality). The fast planner does not read `pyproject.toml`, `pytest.ini`, `tox.ini` or `setup.cfg` (`testpaths`, `python_files`, `addopts` and `pythonpath` are not read) and does not search the repository for tests elsewhere. The full-scope test-file search walks the tree; entries inside folders it does not prune (`env/`, `.tox/`, `build/`, `dist/`, other dot folders) still count toward its 200,000-entry bound, and reaching the bound plans the step. CI never runs `python` or pytest: the tests in this repository prove the planned commands and refusals, not pytest's execution.

### Go projects

A repository is selected as a Go project when its root holds a regular file `go.mod` (a symbolic link or a directory named `go.mod` does not count), no Rust, Node or Deno manifest (not even a dangling link with a manifest's name), no Python marker and none of the other foreign root markers listed in the Python section above. `go.work` does not block selection, and a `go.work` file without a root `go.mod` does not select a Go project. Detection uses root file names only; no Go file, `go.mod`, `go.work` or `go.sum` is read or parsed. A Go repository with a Python marker, a `package.json` or another foreign root marker is not selected and keeps the previous refusal.

The plan is one step, planned from the changed paths and the files on disk, not from `test_mapping`, so it skips the freshness gate:

1. `go test <package directories>`

The directories are those of the changed `.go` files (a rename names both its old and its new directory), sorted and de-duplicated, each spelled `./<dir>`, with `.` for the root package, for example `go test . ./cmd/app ./internal/store`. No flag is added. The step runs the tests of the packages that contain a changed `.go` file. It neither compiles nor tests packages that import a changed package, so a change that breaks an importing package's build passes fast scope.

Every changed path and rename source is checked. A change is refused with the remedy ``run `ledgerful verify --scope full` (plans `go test ./...` only if it finds a qualifying .go file in the root module) or set [[verify.steps]] in config`` and, where applicable, its files or directories, when: a changed package has no regular file whose name ends `_test.go` and does not start with `_` or `.` (a symbolic link does not count); a path is `go.mod`, `go.sum`, `go.work`, `go.work.sum` or anything under a `vendor` folder; a `.go` file is under a `testdata` folder or a folder whose name starts with `_` or `.`, or has its own name starting with `_` or `.`; a path is neither a `.go` file nor a document (`Makefile`, `.gitignore`, a `README.md` inside a package folder, `docs/notes.txt`, upper-case `.GO`); a package is in a nested module (a folder below the root that holds its own `go.mod`); a package directory is gone, is a symbolic link or cannot be read; a package directory could be read by the go command as an option or a wildcard (a leading `-`, `..`, a space, a shell character or a non-ASCII letter in a folder name). More than 6000 bytes of joined package arguments is refused with the package count and the byte count.

Only documents plan nothing. Documents are `docs/` prose and images with extension `md`, `mdx`, `rst`, `adoc`, `png`, `jpg`, `jpeg`, `gif`, `svg` or `webp`, the root files the cheap set names, and the root project documents (`README`, `CHANGELOG`, `CONTRIBUTING`, `LICENSE`, `NOTICE` and the other names of the Python section, with no extension or `md`, `mdx`, `txt`, `rst` or `adoc`).

The Engine plans no formatter, linter, separate `go vet` command or separate type-check command; none beyond `go` is on the Engine's allowlist. `go test` itself compiles each package it tests and runs a small built-in subset of the vet checks, so a build error or such a finding fails the step (for the full step, `go test ./...`, even in a package with no test file). A pass is not proof that a changed file was compiled or that its tests ran: `go test` skips files excluded by a name suffix (`_windows.go`) or a `//go:build` line, prints `[no test files]` and exits 0 when every test file is excluded, and runs zero tests with exit 0 when a `*_test.go` file holds only helpers or `Benchmark*` functions. `go test` prints `(cached)` for a package whose inputs are unchanged.

The step needs `go` on `PATH`; otherwise it fails with `Command not found: go` and the generic hint. `go test` may use the network to download modules or a toolchain and writes its build and test cache, according to the user's Go settings; the Engine adds no flag and sets no Go environment variable. The step runs from the directory the command is started in and its arguments are relative to the repository root, so run `verify` from the repository root (the pre-push hook does); from a subfolder the arguments name different directories.

The step has the built-in 400 second automatic step ceiling: `--timeout` can lower it but not raise it, `suite_timeout_secs` does not apply, and a longer run fails the step (JSON `exitCode` 124). Only `[[verify.steps]]` replaces the fast plan; a `rules.toml` command is consulted only where the full plan is built (`--scope full`, `--allow-full-fallback`, the shared-infrastructure route), not for the Go fast step or its refusal (`verify --health` and the MCP `verify_plan` preview do not consult `[[verify.steps]]`, and `ledgerful init` consults neither). For a run longer than 400 seconds, list the `go test` command in `[[verify.steps]]` with its own `timeout_secs` (the list replaces the whole plan, so add the two `git diff` checks if wanted; a step without `timeout_secs` gets `default_timeout_secs`, 300 by default; configured steps are not capped by `--timeout`), or run `ledgerful verify "go test ./pkg" --timeout <seconds>`, which runs only that command for exactly that long (600 seconds when `--timeout` is omitted).

On a Go-only project `--scope full` plans `git diff --cached --check`, `git diff --check` and, when the project holds a counted `.go` file, one more step, `go test ./...` with no other argument. A Go-only project with no counted `.go` file gets no such step: `--scope full` then silently runs only the two whitespace checks. The same plan is built by a plain `ledgerful verify` (whose executed default is full), by `--allow-full-fallback` after a fast refusal, by the full run that `--scope fast` starts when a change touches shared infrastructure (`.github/workflows/**`, `src/config/**`, `build.rs` and the rest of the shared-infrastructure list), by `verify --health`, by the MCP `verify_plan` preview and by `ledgerful init`, which lists the step under Initial Commands while its Detected Stack still reads None (Neutral) and persists nothing. So the pre-push hook runs the whole suite when a push changes a shared-infrastructure path, and a failing test, a missing `go` or a run over 400 seconds blocks that push. A counted `.go` file is a regular file whose name ends in the lowercase suffix `.go` with a non-empty stem and does not start with `.` or `_`. The search starts at the repository root, skips `.git`, `.ledgerful`, `node_modules`, `.venv` and `venv` at any depth, a root `vendor`, `deps_src` or `third_party` folder and a `target` folder that sits beside a `Cargo.toml` (a Go-only root has none, so only a nested one), and ignores a file that sits below a folder named exactly `testdata` or `vendor` (letter case matters), below a folder whose name starts with `.` or `_`, or inside a nested module (a folder below the root that holds its own `go.mod`). Symbolic links are neither followed nor counted. The search stops at the first counted file and at 200,000 walk entries (files and folders); reaching that bound, an unreadable entry, a path outside the root or a folder name that is not valid UTF-8 (unless that folder is skipped anyway because its name starts with `.` or `_`) plans the step, so doubt never skips it, and entries inside folders the search does not prune (`docs/`, `build/`, other dot folders) count toward the bound. Two mismatches are documented limits. Loud: a counted file for which `go` lists no package (a file excluded by `//go:build ignore`, a `go.work` that does not list the root module, a folder name `go` rejects, two package clauses in one folder, an empty `.go` file) makes `go test ./...` fail with its own message. Silent: `.go` files that the search skips but `go test ./...` would list (only under `node_modules` or `venv` at any depth, under a root `third_party` or `deps_src` folder, under a `target` folder beside a nested `Cargo.toml`, or, on Windows only, under a differently cased spelling of a name the search prunes such as `Node_Modules`, `Venv`, `Third_Party` or a root `Vendor`) get no step and `--scope full` silently runs only the two whitespace checks; how `go` treats a `.go` file reached through a symbolic link is not confirmed, and of the differently cased spellings only a root `Vendor` was probed on the `go` side. `go test ./...` covers the root module only: a nested module is never run by it, also under a `go.work`, and a green run can mean `[no test files]` plus a successful compile. `go test` also compiles every listed package, tests included, and runs a small built-in subset of the vet checks, so a build error or such a finding fails the step even in a package with no test file; the Engine plans no separate `go vet` command. The step has the built-in 400 second automatic step ceiling: `--timeout` can lower it but not raise it, `suite_timeout_secs` does not apply, and a longer run fails the step (JSON `exitCode` 124). `[[verify.steps]]` or a `rules.toml` command replaces the automatic plan, `go test ./...` included (`verify --health` and the MCP `verify_plan` preview do not consult `[[verify.steps]]`, and `ledgerful init` consults neither). For a run longer than 400 seconds, list `go test ./...` in `[[verify.steps]]` with its own `timeout_secs` (the list replaces the whole automatic plan, so add the two `git diff` checks if wanted; a step without `timeout_secs` gets `default_timeout_secs`, 300 by default; configured steps are not capped by `--timeout`), or run `ledgerful verify "go test ./..." --timeout <seconds>`, which runs only that command for exactly that long (600 seconds when `--timeout` is omitted). The step runs in the current working directory while the search starts at the repository root, so run `verify --scope full` from the repository root: from a subfolder it tests only that subtree and can pass green. The step needs `go` on `PATH` (otherwise it fails with `Command not found: go` and the generic hint); `verify --health` expects `go` on `PATH`, checks only that it is found and runs nothing. The Engine adds no flag and sets no Go environment variable, so `go` uses the caller's `GOFLAGS`, `GOTOOLCHAIN`, `GOPROXY` and caches and may download modules or a toolchain over the network, a cold cache makes the first run slow, and `go test` prints `(cached)` for a package whose inputs are unchanged. CI never runs `go`: the tests in this repository prove the planned commands, the file search and the refusal texts, not `go`'s execution, and what is said here about how `go` behaves was observed with one Go version on one Windows host.

On the live command the dirty gate and the overlay hand the planner every changed path of a legacy file type, as before, and now also every other path except those whose first component is `.ledgerful`, `.git`, `target` or `node_modules` and a `cargo` test shim (paths the configured watch-ignore patterns drop never reach the planner), so a lone `docs/notes.txt`, a rename such as `git mv a/a.go docs/a.txt` and a lone `go.work` or `go.work.sum` change are refused whether or not the repository has a scanned source file; beside a shared-infrastructure path the full plan starts instead. Known limits: the live check sees uncommitted and untracked changes only. Whether the Go planner owns the repository is read from the working tree when `verify` runs, so a change that removes `go.mod` or adds another ecosystem's marker is judged by whatever project results. A `.go` file under a `target/` or `node_modules/` directory that the watch-ignore patterns do not drop (for example one under a custom ignore list) is treated as an ordinary package directory. On a repository with a Go project, nested Rust crates and no root `Cargo.toml`, the selection can differ between change sets, because nested-crate discovery runs only for some change sets (when a changed path is in the cheap set, or when its verify materiality differs from its legacy materiality). CI never runs `go`: the tests in this repository prove the planned commands and refusals, not `go`'s execution.

### Node projects

A repository is selected as a Node project when its root holds a regular file `package.json` (a symbolic link or a directory named `package.json` does not count; a malformed or unreadable `package.json` is selected too and is refused with its own Node reason), no Rust or Deno manifest (not even a dangling link with a manifest's name), no Python marker and none of the other foreign root markers listed in the Python section above. Lockfiles and the package manager are not consulted. Only the root `package.json` is read: the planner reads it once, with a limit of 1 MiB, after repository detection has already read and parsed it without a limit.

The plan is one step, `node --test <test files>`, with the files sorted, de-duplicated and relative to the repository root. It is planned only when the `test` script of `package.json` is exactly `node --test` (surrounding blanks are ignored) and the file has no `pretest` or `posttest` script. It is planned from the changed paths and the files on disk, not from `test_mapping`, so it skips the freshness gate, and it starts `node` directly, never through npm, pnpm, yarn or bun. A changed `.js`, `.cjs` or `.mjs` file is a test file when its name without the extension is `test`, starts with `test-`, or ends with `.test`, `-test` or `_test`, or when it sits under a folder named exactly `test`; a changed test file that still exists as a regular file runs itself; a deleted one, a symbolic link or a folder selects nothing. Any other changed `.js`, `.cjs` or `.mjs` file is a source file, and its tests are the files in the same folder named `<name>.test.<e>`, `<name>-test.<e>`, `<name>_test.<e>` or `test-<name>.<e>` with `<e>` one of `js`, `cjs` and `mjs`; the names are compared exactly against a listing of the folder, and a symbolic link is not trusted. No flag is added to the command. A changed document is ignored when a source file is also changed, where a document is a root project document such as `README.md` or `LICENSE.txt`, one of the root files on the cheap list, or a file under `docs/` with a document or image extension; any other text file (for example `cmd/README.md` or `docs/notes.txt`) is refused beside a source file.

Every other case stops with a reason that names the cause, names the files where it can and ends with one remedy sentence. It stops when `package.json` cannot be read as a JSON object of at most 1 MiB; when its `test` script is missing, is the npm placeholder or is anything other than exactly `node --test` (`jest`, `vitest`, `mocha`, a build step, `node --test test/`); when it has a `pretest` or `posttest` script; when a changed path is outside what the planner covers (TypeScript, `.jsx`, a hidden folder or file, a path under `node_modules`, a config file, a shell script, a text or image file outside the document rules); when a package manifest or lockfile changed; when a changed path or rename source holds a control character; when a changed `.js`, `.cjs` or `.mjs` path holds a character that `node` or the command line may treat specially (each path segment must start with an ASCII letter, a digit or `_`, hold only ASCII letters, digits, `.`, `_` and `-`, and contain no `..`); when a changed file sits in or below a folder with its own `package.json` entry (a nested package; an entry of any kind counts, a symbolic link too); when the folder of a changed source file is not a real, readable folder; when no test file sits beside a changed source file; when the file arguments would exceed 6000 bytes; and when nothing to run remains. The remedy sentence is the same every time: set `[[verify.steps]]` in config (the automatic plan of `ledgerful verify --scope full` runs at most the package.json scripts lint, test:ci and build, none if package.json cannot be parsed or the package manager is ambiguous, and never the test script).

The zero-step rules are not changed for Node: a change that passed with no steps before still does (a lone `README.md`, `.gitignore`, `.npmrc`, `.nvmrc`, `bun.lock`, `LICENSE.txt` or file under `docs/` other than `docs/api/openapi.json`), a lone change under `packaging/` keeps the plan it had before, and a lone Markdown file outside the cheap list (`CONTRIBUTING.md`, `notes.md`) still stops, now with a Node reason. The planner's own refusals apply only to changes that reach it: a path the planner would refuse (`.gitignore`, `docs/Makefile`, `bun.lockb`) passes when it is the only change and is refused when it sits beside a changed source file.

The step needs `node` on `PATH`; otherwise it fails with `Command not found: node` and the generic hint. The Engine installs nothing, starts no package manager, adds no flag and sets no environment variable, and the child inherits the Engine's environment. The test code that `node --test` runs is not constrained: it can use the network, start programs or install packages, as `python -m pytest` and `go test` can, and there is no sandbox. The dependencies of the test files must already be installed. The step runs from the directory the command is started in and its arguments are relative to the repository root, so run `verify` from the repository root (the pre-push hook does); from a subfolder the step fails because `node` does not find the files.

The step has the built-in 400 second automatic step ceiling: `--timeout` can lower it but not raise it, `suite_timeout_secs` does not apply, and a longer run fails the step (JSON `exitCode` 124). Only `[[verify.steps]]` replaces the fast plan; a `rules.toml` command is consulted only where the full plan is built (`--scope full`, `--allow-full-fallback`, the shared-infrastructure route), not for the Node fast step or its refusal (`verify --health` and the MCP `verify_plan` preview do not consult `[[verify.steps]]`, and `ledgerful init` consults neither). For a run longer than 400 seconds, list the `node --test` command in `[[verify.steps]]` with its own `timeout_secs` (the list replaces the whole plan, so add the two `git diff` checks if wanted; a step without `timeout_secs` gets `default_timeout_secs`, 300 by default; configured steps are not capped by `--timeout`), or run `ledgerful verify "node --test <files>" --timeout <seconds>`, which runs only that command for exactly that long (600 seconds when `--timeout` is omitted).

On a Node project `--scope full` is unchanged: it plans `git diff --cached --check`, `git diff --check` and the `lint`, `test:ci` and `build` scripts of `package.json` that exist, through the detected package manager, and never the `test` script; it plans none of those scripts when `package.json` cannot be parsed or the package manager is ambiguous (lockfiles of several managers and no recognised `packageManager` field). The same plan is built by `--allow-full-fallback` after a fast refusal, by the full run that `--scope fast` starts when a change touches shared infrastructure (`.github/workflows/**`, `src/config/**`, `build.rs` and the rest of the shared-infrastructure list; `src/config/**` and `.github/workflows/**` are common Node paths, so a push that touches them runs this plan and not the Node plan), by `verify --health`, by the MCP `verify_plan` preview and by `ledgerful init`.

A green run does not prove that the tests of the changed file ran: a test file that holds no tests passes, the tests of files that import the changed file are not run, `node` is whichever version is on `PATH`, and a direct `node` run is not `npm test` (it does not get what npm adds around the script; `node_modules/.bin` on `PATH`, the `npm_*` variables and `.npmrc` settings such as `node-options` were not probed). No formatter, linter, type checker or build runs. The check runs no runner other than `node --test` (a project whose `test` script is `jest`, `vitest` or `mocha` is refused), and it does not cover TypeScript, mixed repositories, nested packages or workspaces.

Known limits: the live check sees uncommitted and untracked changes only. The overlay and the dirty gate decide which changed paths reach the planner before these rules run, and a Node project does not get the wider live check that the Deno, Python and Go sections above describe: only paths of the legacy file types (source, config and document extensions such as `.js`, `.ts`, `.json`, `.yaml` and `.md`, a fixed list of manifest and lockfile names, and `packaging/`) make the tree dirty on their own; once a scanned source file exists on disk, other changed paths outside the cheap list do too except under the four exempt top-level folders (`.git`, `.ledgerful`, `target`, `node_modules`) and the `cargo` test shims, and the unchanged zero-step rules then decide. A lone `.gitignore`, `bun.lockb`, `.mts` or `docs/notes.txt` change, or a rename whose destination is such a path, still passes with no steps either way, whether or not the planner would refuse it (the zero-step paragraph above says what happens to the same paths beside a changed source file). A path under `node_modules/`, if it reaches the planner, is refused. On a repository with a Node project, nested Rust crates and no root `Cargo.toml`, the selection can differ between change sets, because nested-crate discovery runs only for some change sets. CI never runs `node` for this feature: the tests in this repository prove the planned commands, the file selection and the refusal texts, not `node`'s execution, and what is said here about how `node` behaves was observed with Node 24.15.0 on one Windows host.

### Result wording on the Deno, Python and Go fast check (0698)

On `ledgerful verify --scope fast` in a repository whose fast planner is Deno, Python or Go, the result line says what ran. The exit code, `ok`, the planners and the refusals are unchanged; only the words and one optional JSON field are new. A manual command, `[[verify.steps]]`, `--scope full`, a Rust project and any other repository (including Node) print what they printed before. A repository with nested Rust crates and no root `Cargo.toml` gets the wording only on runs where the Deno, Python or Go planner is the one selected. A fast run that falls back to the full plan (`--allow-full-fallback` or a shared-infrastructure change) keeps the new wording with `scopeExecuted: full`; a run started with `--scope full` is unchanged.

| Case | Quiet output after the assurance line | Verbose output after the assurance line (per-step lines print earlier, during the run) |
|---|---|---|
| Checks ran and passed | `Verification passed: <n> check(s) ran and succeeded (<names>).` | nothing more (the per-step `SUCCESS Verification passed for: <cmd>` lines print during the run, before the assurance line) |
| Documents or images beside the sources | the line above, then `Not checked: <paths> (documents or images; no test or lint step covers them).` | the `Not checked:` line |
| Deno, changed script files not on disk | the first line, then `Not run: deno format check and deno lint (no changed script file is on disk to run them on).` | the `Not run:` line |
| Only the two whitespace checks ran | `Only whitespace checks ran and passed (<names>). No <Python tests, Go tests or Deno tasks> were planned for this project.` | the same line |
| Changed files could not be listed (a plan with steps; a run with no steps prints its `No checks ran:` line without the notice) | the row's line, then `Changed files could not be listed, so this run does not say which of them were checked.` | the same notice |
| No uncommitted change the check examines | `No checks ran: the fast check found no uncommitted changes that it examines. Committed changes are not checked.` | the same line |
| Documents or images only | `No checks ran: the changes the fast check examines are documents or images (<paths>). It has no check for them.` | the same line |
| Every changed file is in a location the check does not examine | `No checks ran: the changed files the fast check found are all in locations it does not examine (the watch ignore list or an exempt directory).` | the same line |
| Not a git repository, or git could not open it | `No checks ran: this directory is not a git repository, or git could not open it, so no changed files were examined.` | the same line |
| The planner planned no step | `No checks ran: the fast check planned no steps for these changes.` | the same line |
| A step timed out and later steps never started | the existing failure output, then `Not run: <names> (stopped after the timed-out check).` | the same line |

In verbose mode the per-step `SUCCESS Verification passed for: <cmd>` lines print during the run, before the assurance line, for the two whitespace checks too. On a Deno run that fell back to the full plan, changed documents are not listed as `Not checked` when that plan has a format step (`deno fmt --check` or the project's `fmt` task), because that step may cover them; otherwise they are listed as `Not checked` when the changes were listed and the plan has a step other than the two whitespace checks (a plan of only those two prints its `Only whitespace checks ran and passed` line and lists nothing). Only those two exact commands count as a format step: a format command of any other spelling (one added through `rules.toml`, for example) does not, so a document it covers is still listed.

`<names>` lists the first three commands that ran, in recorded order, each cut at 48 characters, then ` and N more`, joined by `; `; in the `Not run:` line it lists the first three planned commands that never started. Path lists show five paths of at most 60 characters, then ` and N more`. Control characters in a name or path are escaped on the human line. In `--dry-run` the human output is unchanged.

`--json` and `--dry-run --json` gain one optional object, `fastCheck`, on these runs only. `coverage` is `checks`, `partly-checked`, `whitespace-only`, `none` or `incomplete`; it describes what the plan covered and is not the verdict. Read `ok` for the verdict. The field list is in `docs/agent-output-contract.md`.

After this change the terminal output and the `fastCheck` field report that no check ran. The saved record of such a run (`verification_runs.overall_pass`, `latest-verify.json`, `verify-history.json`, the dashboard health card, the repository summary and `verification_must_pass`) still counts the run as a pass. A follow-up change is required to finish the rule.

Limit: a policy denial, a missing program or another runner error aborts with the existing error and no result summary. The `Not run:` line and `checksNotRun` exist only for a run that produces a report, which a timeout does.

To find scripts that match the old bare line, search for the exact line `Verification passed`: it is no longer printed on these runs. In quiet mode, a successful run now starts its result line with one of three prefixes: `Verification passed:` for a real pass, `Only whitespace checks ran and passed` for a run that planned only the two whitespace checks, or `No checks ran:` for a run in which nothing was checked; in verbose mode a real pass prints no aggregate pass line.

### Fast-or-refuse class table (never surprise full hang)

Classifier order is load-bearing (`--scope fast` only). **LiveEmpty** is
decided in `commands/verify/execute.rs` (before `build_plan_scoped_with_options`)
so plan units stay hermetic. A **dirty** tree then **overlays live git paths**
onto the classifier packet (replace, not union; `head_hash` = live HEAD;
ignore-filter drops `.ledgerful/**` / `.agents/**`). None-packet dirty uses
the same overlay. On a Deno, Python or Go project the gate counts every path the strict definition counts, and the
overlay keeps those that survive the watch-ignore patterns, not only the
legacy file types. A path the watch-ignore patterns
drop can still make the tree count as dirty (for example a `.txt` under
`.claude/` in a repository with no scanned source file) while the packet stays
empty; the plan is then the empty-change plan, with no steps. Known limits
that remain: a rename whose destination is under `.ledgerful/`, `.git/`,
`target/` or `node_modules/`, or is dropped by the watch-ignore patterns,
hides its source from both filters; and a tree that is dirty only through a
path the watch-ignore patterns drop (or, under the default watch-ignore patterns, a legacy file under a root
`target/` or `node_modules/`) gets the plan of an empty change set. The rest lives in `build_plan_scoped_with_options`:

| Class | Detection | Default under `--scope fast` |
|---|---|---|
| **LiveEmpty** | Working tree has **no material** changes (git status). *Material* (0549), when the memoized Rust detection is Present or Unknown, is every changed path except `.ledgerful/**`, the `cargo`/`cargo.bat`/`cargo.cmd` test shims, and `.git/`, `target/`, `node_modules/` trees — so a dirty `.txt` template or `.csv` fixture is **not** a clean tree (0321 is superseded for Rust; a Deno, Python or Go project also counts every strict-material path, and other non-Rust profiles use the legacy material definition, plus strict-material paths outside the cheap set and `LICENSE` when a scanned source file exists) — **before** SharedInfra; ignores non-empty saved impact packet | **EmptyChanges** cheap plan (Rust: fmt+clippy; non-Rust: zero steps). Exit 0 if steps pass. Prevents phantom scoped work after merge/pull. A change that is already committed is not looked at. |
| **SharedInfra** | (live dirty, after overlay) changed paths match shared-infra globs (Cargo.toml, cli/args, config/**, migrations/**, …) | **Full suite** + announce (`scopeExecuted: "full"`) — justified. SharedInfra’s `.ledgerful/**` glob is **unreachable** on the fast+dirty overlay path (watch ignore-list wins). A `.ledgerful/rules.toml`-only dirty tree is LiveEmpty / EmptyChanges, **not** SharedInfra. |
| **NonCodeCheap** | Every classified path matches the cheap glob set: exact README / CHANGELOG / LICENSE / SECURITY / agent front doors / bump scripts, `docs/**` except `docs/api/openapi.json`, or `packaging/**`. | Unreferenced cheap paths keep fmt+clippy without freshness gating. **Embedded-material lookup (0549):** uses tri-state Rust detection: present, absent, or inconclusive. Discovery is memoized per fast invocation and runs when a dirty path differs between strict and legacy materiality, or when the repository has no root Cargo.toml and a cheap-set path (docs, README, LICENSE, packaging) is dirty — the only class that can otherwise return a zero-step green; with a root manifest, docs-only edits do not trigger it, and a non-Rust repo is not walked for ordinary source changes. A missing memo means legacy materiality and planning never initiates a discovery walk. Inconclusive discovery fails closed for material that needs the lookup; cheap-only and empty plans retain their existing behavior. Full-scope planning does not discover nested manifests or synthesize Rust profiles. A malformed or unreadable root manifest refuses a non-empty fast plan, including cheap docs; an empty plan is exempt. Nested Rust monorepos are classified but referenced material refuses at their Git root. Compile-time includes and literal runtime reads select includer test function names in one scoped nextest step. The engine uses `INCLUDE_STR_MATERIAL` only for cheap paths and lookup for non-cheap candidates; third-party trees always use lookup. Drift assertions cover cheap includes and literal runtime reads. Packaging still unions `bump_manifests` into the same step; mixed unmapped source still refuses. No `--no-tests=pass`. In foreign roots, unreferenced non-cheap paths outside the legacy-material set (`.png`, `.txt`, `.csv`) annotate-and-pass only without unresolved reads; this engine checkout refuses unreferenced non-cheap material; legacy-material paths (`.json`, `.yaml`, `.sql`, nested manifests) refuse even alongside mapped source. Literal-path file consumers refuse matching candidates (including directory prefixes); literal-less consumers remain repo-wide uncertainty. Unreadable/unlexable sources refuse or use explicitly authorized `allow_full_fallback`. Bounds refuse non-cheap paths; cheap docs retain 0203 behavior with the annotation `embedded lookup bounded: not verified`. `OUT_DIR` generated includes and runtime reads do not count as unresolved or dynamic reads. Oversized sources use 64 KiB streaming chunks with overlap, up to 8 MiB; inspected bytes do not consume the 64 MiB lexical budget. Token-free oversized sources are skipped with annotation; token-bearing or larger sources are bounded. Bounds remain 2500 Rust files, 512 KiB per lexed file, 64 MiB aggregate. Absolute in-repo targets normalize to relative paths; outside-repo targets are ignored with annotation. The pinned walk includes hidden and ignored sources and disables parent and machine ignore rules. `.git`, `.ledgerful`, `node_modules`, `.venv`, and `venv` stay excluded at every depth. `vendor`, `deps_src`, and `third_party` are excluded only as direct children of the walk root. `target` is excluded only when its parent contains `Cargo.toml`. Skip names stay case-insensitive on Windows. Includes resolve relative to the includer; manifest-relative includes use the nearest Cargo manifest; runtime reads use crate and repo roots. Nested-only referenced material refuses; add a root workspace manifest or use a checkout rooted at the crate. `-C` alone does not change the Git work root. Automatic profiles stay rooted at the Git repository. Lookup-derived stems are function names; existing D3(d) `query_scoped_test_files` stems may remain file-level (`0549-P3-2`, 0550); a `__slow` or default-filter selector can be one way a nextest run exits 4; assurance says `runner reported no tests` and does not detect an exclusion (`0549-P3-1` wording, 0555; detection stays 0550). Non-Rust embedding is 0570. A non-source change is looked up when a file with a scanned extension exists. Two same-named Python or JS helpers share literals; Go helpers stay in one directory. `ioutil.ReadFile`, `readFile`, a JS class method, `@/assets/logo.png`, and `~/assets/logo.png` are accepted misses. A zero-step plan still has nowhere to hang an annotation. A literal path passed to a production helper is attributed through one hop in the same crate. Two helpers with the same final ident in one crate share those literals. A path built at runtime stays an accepted limit and that read does not refuse every unreferenced file. The annotation `no direct include/read found by the lexical lookup` remains when no literal consumer, include, or helper call names the candidate. An askama `#[template(path = ...)]` also resolves under `<crate>/templates/`. An empty embed key is that crate root and matches every path under it. A custom `askama.toml` directory list is not read. Legacy-material paths still refuse. Annotations are visible in unit-level descriptions and live `--verbose` plans when there is a step; zero-step plans have no step to annotate. No annotation field is added to dry-run JSON. `scopeExecuted` remains fast/refused; fallback uses existing `fallbackReason`, with stable unreadable/nonUtf8/oversized/unlexable classes and no OS error text. |
| **EmptyChanges** | `packet.changes` empty after overlay (checked **before** stem query) | Same cheap plan as LiveEmpty |
| **HeadMismatch** | `test_mapping` populated + index `head_hash` ≠ packet head | **Auto-repair once** (bounded incremental) **without** `--auto-index`; re-classify; still lag → **refuse**. Not silent ScopedOk on stems alone. |
| **EmptyMapping** | `test_mapping` count == 0 / table missing | **Refuse** unless `--auto-index` (try once; still empty → refuse). Bootstrap cost is opt-in. |
| **ScopedOk** | freshness Ok + `test_mapping` yields stems for changed files | Existing 3-step scoped plan; **union** stem `bump_manifests` when any packaging / bump-script path is in the classified set (A2 mixed); **union** `INCLUDE_STR_MATERIAL` stems when any `include_str!` cheap path is in the classified set **and** Rust is detected **and** the canonical work root equals this binary's `CARGO_MANIFEST_DIR` (0480 mixed, 0483 engine-tree gate; skip doc inject when `profile.rust` is None or the root is a third-party tree; packaging A2 still injects `bump_manifests` without rust and without that gate, including on a tree that does not have the stem). Reached only with a Rust profile at the repository root or a discovered Rust crate set; a repository with neither is refused before this class (see **MappingRefuse**). A Deno, Python, Go or Node project is planned separately and never reaches this class: it skips the freshness gate. |
| **MappingRefuse** | empty mapping (no flag), head-lag still unusable after repair, PacketHeadMissing without flag, no stems, no DB, unmapped src/openapi, **no Rust project** (no Rust profile at the repository root and no discovered Rust crates; decided before the freshness gate, so it applies whether or not a mapping row exists) | **Refuse** — do **not** execute full. Exit ≠ 0. `scopeExecuted: "refused"`, `plan.refused=true`, empty steps. On a repository with no Rust project that is none of Deno, Python, Go or Node, the reason names `--scope full` and `[[verify.steps]]`, and clean trees and cheap-only changes keep their existing passes. A Deno or Python project is refused with its own reason when its tests cannot be determined (see the Deno and Python subsections above); on a Python project the refusal names the files and the remedy (`--scope full` or `[[verify.steps]]`). A Go project is refused with its own reason when its tests cannot be determined (see Go projects above); the refusal names the remedy and, where applicable, the files or directories (the 6000-byte argument cap reports package and byte counts); the remedy names `--scope full`, which plans `go test ./...` only if it finds a qualifying `.go` file in the root module (the file rules are in the Go full-scope paragraph above), or `[[verify.steps]]`. A Node project is refused with its own reason when its tests cannot be determined (see Node projects above); the refusal names the files where it can and the remedy `[[verify.steps]]`, because `--scope full` never runs the `test` script. |

**Escape hatches:**

| Hatch | Behavior |
|---|---|
| `--scope full` | Configured full tier (fmt, clippy, nextest `ci` when that profile exists, doctests, slow profile when it exists). Not population completeness. On a Python-only project with a test-named file it runs the two whitespace checks and `python -m pytest`. On a Go-only project it runs the two whitespace checks and, when the project holds a counted `.go` file, `go test ./...`. On a Node project it runs the two whitespace checks and the `lint`, `test:ci` and `build` package scripts that exist (none of them when `package.json` cannot be parsed or the package manager is ambiguous), never `test`. |
| `--allow-full-fallback` | Restore 0061 mapping-path full execute + announce |
| `--auto-index` | Required for **empty** mapping bootstrap; also repairs PacketHeadMissing. Head-lag repairs **without** this flag. Still-cannot → **refuse** unless allow also set |
| Pre-push | `verify --scope fast` **without** allow — benefits from LiveEmpty + head-lag auto-repair; empty mapping still blocks until index fixed |
| `[[verify.steps]]` | A non-empty explicit step list in config replaces fast classification, so a repository with no Rust project can set its own checks. |
| `--allow-full-fallback` on a repository with no Rust project | Runs the profile-aware plan (not scoped) with an announcement instead of refusing. A Deno project does the same when its tests cannot be determined. A Python project does the same, and that full plan is `git diff --cached --check`, `git diff --check` and, when the project has a test-named file, `python -m pytest`. A Go project does the same, and that full plan is the two whitespace checks and, when the project holds a counted `.go` file, `go test ./...`. A Node project does the same, and that full plan is as stated under Node projects above. |

Human dry-run first product line is always `scope:` (`scope: fast` or
`scope: full (pre-push uses --scope fast)`). Omitted `--scope` on
`--dry-run` is **fast** (pre-push / Daily 5). Executed `verify` without
`--scope` stays **full**. Explicit `--scope full --dry-run` keeps the
full line. Fully-clean auto-policy dry-run skips `OutcomePredictor`
(no stale Predicted Impacts). Docs-only dirty trees (CHANGELOG / `*.md`)
are material and still predict. On MappingRefuse `--dry-run`,
that line is **above** the greppable ℹ reason:

```text
scope: fast
ℹ fast scope unavailable — <trigger>; refusing full suite (~5-8 min)
Next: ledgerful index --incremental
      ledgerful verify --scope fast --auto-index
      ledgerful verify --scope full
      ledgerful verify --scope fast --allow-full-fallback
```

Live (non-dry-run) refuse still prints the ℹ reason first (no `scope:`
banner). The ℹ line remains greppable either way.

All speed measures in this guide apply to `--scope fast` only. `--scope full`
stays the configured full tier described above. It does not become a claim that every project test ran.

## Incremental compilation (`CARGO_INCREMENTAL=1`)

On a warm local checkout, `ledgerful verify --scope fast` sets
`CARGO_INCREMENTAL=1` for cargo steps (clippy, nextest). This keeps the
incremental cache warm across repeated local runs.

Requirements:

- Only on `--scope fast`.
- Only when `CI` is not set to `true`.
- Only when `RUSTC_WRAPPER` is unset (sccache is not active).

## sccache

For cold builds, CI, or machines with multiple checkouts, sccache is the better
lever. It caches dependency crates across clean builds.

```bash
# Install sccache v0.17.0+ (prefer current crates.io; Windows path fixes since 0.16)
cargo install sccache --version ^0.17

# Use RUSTC_WRAPPER, not RUSTC_WORKSPACE_WRAPPER. The workspace wrapper only
# wraps workspace members and skips dependency caching, which is the whole win.
export RUSTC_WRAPPER=sccache

# sccache cannot cache incrementally-compiled crates, so this is required:
export CARGO_INCREMENTAL=0
```

**Never combine `CARGO_INCREMENTAL=1` with sccache.** Choose one per context:

| Context | Lever |
|---|---|
| Warm local checkout, solo dev | `CARGO_INCREMENTAL=1` (fast path only) |
| Cold build / CI / multi-checkout | `RUSTC_WRAPPER=sccache` + `CARGO_INCREMENTAL=0` |

`sccache` is surfaced as guidance only (e.g. `ledgerful doctor` hints). It is
not wired into verify's command generation.

## Link time on Windows

- **mold** is Linux-only and not applicable here.
- On Windows, the link-time lever is switching to `rust-lld` via
`RUSTFLAGS="-C link-arg=-fuse-ld=lld"` or a `config.toml` linker setting. This
is optional and not part of the verify plan.

## Progress UX (0148)

Human `ledgerful verify` shows which plan step is active while multi-second
children run. Machine `--json` stays pure (no product progress lines; timings
already live in `steps[].durationMs`).

| Line | Default | Verbose | JSON |
|---|---|---|---|
| Aggregate “Running N step(s)…” | demoted `debug!` | keep (INFO) | skip |
| `[i/n] Running: <cmd>` | yes | yes | no |
| compact `ok (2.2s)` | yes | **no** | no |
| SUCCESS banner | no | yes (as-is) | no |
| FAILURE | yes | yes | no |

LiveEmpty / EmptyChanges walls of tens of seconds under `--scope fast` are
**real work** (fmt + clippy on a clean tree), not hangs — progress lines prove
the step is alive. See the [fast-or-refuse class table](#fast-or-refuse-class-table-never-surprise-full-hang).

**Stdout rationale:** step-start and compact ok go on **stdout** (not stderr) so
pre-push / agent combined-stream logs (`2>&1`) keep progress greppable next to
the trailing `Verification passed`. This is a deliberate departure from
clig.dev’s “messaging on stderr” guidance; do not “fix” progress to stderr
without revisiting hook log UX.

## Why `--scope fast` does not parallelize fmt with clippy

The fast path runs `cargo fmt --all -- --check` (read-only) sequentially before
clippy. A mutating `cargo fmt` (without `--check`) rewrites `.rs` files in place,
which would cause `rustc`/clippy torn reads, spurious errors, and
incremental-cache invalidation. The ~2s potential saving is not worth the risk,
so fmt stays first and sequential.

## `--auto-index`

**Head lag** (populated `test_mapping`, index `head_hash` ≠ packet/HEAD) is
repaired **automatically once** under `--scope fast` without this flag (0145).

When `test_mapping` is **empty** (or PacketHeadMissing), `--scope fast`
**refuses** by default (does not start a multi-minute full suite). With
`--auto-index`, verify refreshes the index for changed files first and retries
scoped selection once. On success → ScopedOk; if still cannot scope →
**refuse** unless `--allow-full-fallback` is also set. Opt-in because empty
bootstrap can add noticeable latency.

## Troubleshooting timeouts

If a step times out, the error now includes:

- The exact command that timed out.
- The elapsed time.
- A likely cause (cold build or feature-resolution mismatch).
- A next step: run `ledgerful index --incremental` or use `--scope full`
deliberately.

`--timeout` caps each auto-policy step. Fast empty-changes stays fmt 60 /
clippy 400. Test-class steps use `[verify] suite_timeout_secs` or
`DEFAULT_TEST_SUITE_TIMEOUT_SECS` (400). Auto `--timeout 0` uses the 400
ceiling (it does not disable the clock). Manual `--timeout 0` is an immediate timeout row (`Duration::ZERO`),
not a disabled clock. A hit emits verify JSON (`exitCode` 124, `failureDetail`
contains `Step timed out after`) and does not start later steps. Full scope
is not a 40-second guarantee: the ceiling is per step, then stop — not a
second cumulative deadline.

Production includers without inline tests use fresh `test_mapping` rows
(D3(d)), checked separately for each includer. Lookup-derived stems are test
function names; stems returned by the existing mapping route may still be
file-level (accepted residual `0549-P3-2`, owner 0550).

## Execution assurance (0555)

`executionAssurance` is a nested packet on executed verify JSON, dry-run JSON, and the MCP `verify_plan` preview. It is not `verifySignatures.assurance`. Root `schemaVersion` stays 1. The nested `schemaVersion` is 1. `testCasesRun` is JSON `null` in v1 and the key is present. `null` is not zero. `selectionCompleteness` stays `not-established`.

`results recorded` means the recorded commands match the plan in order. It is not pass wording. A failing run with `failedSteps` at least 1 still says `results recorded` and does not say `Verification passed`.

`runner reported no tests` is the human phrase for limitation `runner-reported-no-tests`. A recognized direct `cargo nextest run` that exits 4 adds that code. The code does not say why the runner reported no tests. A `__slow` selector or a default filter can be one cause. This packet does not detect an excluded profile. Detection stays 0550. `cargo test` exit 4 does not add the code. `--no-tests=pass` with exit 0 stays `test commands attempted` and does not add the code.

### Limitation codes

Sorted ASCII, duplicates removed. The three always-on codes are `affected-tests-not-proven-complete`, `case-counts-not-collected`, and `exclusions-not-inventoried`.

| Code | When | Human fragment |
|---|---|---|
| `affected-tests-not-proven-complete` | always | `affected-test completeness not established` |
| `case-counts-not-collected` | always | `test-case count unavailable` |
| `exclusions-not-inventoried` | always | `exclusions not inventoried` |
| `result-correspondence-unknown` | `execution` is `unknown` | `result correspondence unknown` |
| `commands-not-executed` | valid preview, refusal, or no steps | state phrase below; this token is not printed |
| `no-verification-steps` | executed plan with no steps | `no verification steps planned; nothing executed` |
| `partial-command-results` | matching prefix shorter than the plan | `partial` |
| `unknown-command-semantics` | command class unknown and correspondence is valid | `test commands unknown` |
| `runner-reported-no-tests` | direct `cargo nextest run` exit 4 | `; runner reported no tests` |

`unknown-command-semantics` includes a manual command, a shell step, a custom runner, and a global `--help` / `--version`. `npm run test:ci`, `yarn run test:ci`, `pnpm run test:ci`, and `deno task test:ci` are examples: `test commands unknown`.

Human line, one ASCII line:

`Assurance: {R}/{N} command results ({S}); test commands {T}; test-case count unavailable; affected-test completeness not established; exclusions not inventoried{U}.`

`{S}` is `results recorded`, `preview; no verification commands executed`, `refused; no verification commands executed`, `no verification steps planned; nothing executed`, `partial`, or `result correspondence unknown`. `{T}` is `not invoked`, `attempted (case execution unproven)`, or `unknown`. `{U}` is `; runner reported no tests` only when that code is present.

### Selection evidence

`selectionEvidence` is a second nested packet on executed verify JSON and dry-run JSON (0600). It is not `executionAssurance` and not `verifySignatures.assurance`. It is not a field of `GET /api/verify/health`. Root `schemaVersion` stays 1 and the nested `schemaVersion` is 1. Consumers must ignore unknown keys.

It records how the run was assembled (`basis`), whether prediction ran, per-step `kind` and `state`, why no test command ran when none did, and limitation codes. `passed` means the recorded command exited 0; it does not mean any test case ran. `scoped-selection` describes how the run was assembled and is not a claim that the selected tests are sufficient. `scopeExecuted: fast` with `basis: explicit-steps` means the run was not scoped. `steps[].index` is the zero-based plan position. `impactFreshness` describes `latest-impact.json`, not the SQLite snapshot packet prediction loads. The constant limitation `selection-soundness-not-established` is present in every packet. Bases: `scoped-selection`, `fast-no-test-step`, `full-requested`, `fallback-full`, `refused`, `explicit-steps`, `manual-command`, `unknown`. The full field list is in `docs/agent-output-contract.md`.
