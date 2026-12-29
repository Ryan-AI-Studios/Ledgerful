# Signature Diff

> Function/method **signature** extraction and impact risk — not Ed25519 ledger
> crypto. See also `src/index/signature.rs` module docs.

## What this is

Ledgerful extracts a normalized **textual shape** of function and method
signatures during tree-sitter symbol indexing, and on `impact` compares the
working tree against HEAD to emit a distinct risk reason when the **shape**
changes.

This is a **floor**, not a completeness claim:

- A signature change is a real, observable API surface change.
- **Absence of a signature change is not absence of a breaking change.**
- Surfaces must never emit “no breaking changes detected” or equivalent.

Even mature tools in this space (e.g. cargo-semver-checks) document that they
cannot catch all parameter type changes in the general case. We deliberately
do **not** run a type checker.

## Three change classes

| Class | Trigger | Risk reason? |
|-------|---------|--------------|
| **Shape** | Arity, ordered parameter types, return type, or behavioural modifiers change | **Yes** — `Signature changed: {name}: {prev} → {curr}` |
| **Cosmetic** | Parameter *rename* only (same arity, types, return, modifiers) | Recorded on the packet, **not** scored |
| **Unknown** | Language states no static type at a position (`_` in the shape) | Never inferred into a risk claim |

**Modifiers are part of the shape.** Example: `fn foo()` → `async fn foo()` is a
Shape change even though the AST return type is unchanged. Any modifier change
is treated as Shape (no grading of which modifiers “break harder”).

## Packet surface

`ImpactPacket.signatureDeltas` (camelCase JSON) carries:

- `filePath`, `symbolName`, `previousSignature`, `currentSignature`, `changeClass`
- Sorted deterministically; omitted when empty

`signature_hash` on `project_symbols` is the blake3 hex of `metadata.signatureShape`,
derived in one place (`symbol_to_project_symbol`) for all languages.

## Coverage table (DoD-12 / 0091 DoD-9)

Silence from this tool means either *nothing changed* or *the extractor never
looked*. Use this table to tell them apart.

| Language | Covered declaration forms | Not covered |
|----------|---------------------------|-------------|
| **Rust** | `function_item` (free functions and methods with bodies); `function_signature_item` (trait method declarations without default bodies), qualified as `Trait.method` | Impl methods are already captured as `function_item` when they appear as such. Associated consts, macros, type-alias “callability”, and generics/`type_parameters` are out of scope (parity across languages). |
| **Go** | `function_declaration`; `method_declaration` (receiver-qualified); interface `method_elem` members (pinned grammar name — **not** `method_spec`), qualified as `Iface.Method`. Multi-return via `result` field. | Embedded interface promotion; type-set-only interfaces without methods; generics |
| **TypeScript** | `function_declaration`; `method_definition` (class + object-literal); `method_signature` / `abstract_method_signature` (qualified as `Owner.method` for class/interface/abstract class); `function_signature` (`declare function`); **named** `arrow_function` only when a naming host is found — `variable_declarator` (identifier), `public_field_definition` → `Class.field`, or `export default` → **`{path.with_ext_stripped.dots}.default`** (e.g. `src/foo/index.ts` → `src.foo.index.default`; same stem in different dirs does not collide). Params: required/optional (optionality encoded as `type?`), rest (`...type`), return via `type_annotation` / `asserts_annotation` / `type_predicate_annotation` (leading `:` stripped). Modifiers: accessibility, `static`, `override`, `readonly`, `async`, get/set, generator `*`, optional method `?`. **`.tsx`/`.jsx`/`.js`/`.mjs`/`.cjs` use `LANGUAGE_TSX`** for symbols (0091 DoD-8 Fix), calls (0785) and every other reader (0786); data models are read from `.ts`, `.tsx`, `.mts` and `.cts` only, and routes and observability not from scripts that a tool shortened, such as `.min.js`. | **Anonymous arrows** (`xs.map(x => …)`) — no symbol (avoids dead-code pollution / 0092 collision load). Destructuring arrow hosts. `function_expression` / overload sets. **All TypeScript decorators** (routing belongs to `extract_routes`, not shape). Generics/`type_parameters`. Grammar vintage: pinned `tree-sitter-typescript 0.23.2` (2024-11-11, latest on crates.io) predates TS 5.7–7.0 — newer syntax may parse to `ERROR`. |
| **Python** | `function_definition` (free + `Class.method`); full parameter grammar including typed/default/variadic/`/`/`*` separators; return type; `async`; **binding decorators** only (`staticmethod`, `classmethod`, `property`, `abstractmethod` — trailing-identifier match so `@abc.abstractmethod` hits). Separators encoded as modifiers `posonly-after=N` / `kwonly-after=N` (not params — arity stays honest). Type text: surrounding quotes stripped, internal whitespace collapsed. Offsets populated. | **Non-binding decorators** (`@app.route`, pytest, wraps, …) deliberately ignored — not calling-contract. Generics/`type_parameters` (PEP 695). Nested function defaults inferred from values (defaults never enter the shape). |
| **Java** | *(silent — extractor never looked)* | All Java declaration forms. Structural index (0476) does not write signature metadata, matching C++. |

### Unannotated Python ceiling (present tense)

Unannotated parameters normalize to `_` in the shape. Reorders of unannotated
params are invisible; only arity, separators, and variadics are detectable at
those positions. Types are **never** inferred from defaults, call sites, or
docstrings.

### PEP 649 / 749

Deferred annotation evaluation (Python 3.14) does **not** affect this extractor:
annotations are read as source text and never evaluated.

## HEAD comparison

Previous content is read with **gix** (`git::blob::read_blob_at`), from `HEAD`
or on a `--base-ref` run from the merge base, not with a
`Command::new("git")` subprocess. Failure modes (no HEAD or merge base, added file,
deleted file, unparseable previous version) degrade to **no delta**, never a
false positive “signature changed”. A renamed file is compared with its previous
path (`old_path`).

Both use the same previous version. Matching is by `(kind, qualified_name || name)`. Unmatched symbols are
adds/deletes, not signature changes.

## Coexistence with public-symbol risk wording

A public symbol gets a risk reason only when it changed or when that cannot be
told. Each symbol is compared with the previous version of its file (`HEAD`, or
the merge base of a `--base-ref` run):

| What is known | Reason | Weight |
|---|---|---|
| New file or new symbol | `Public symbol added: {name}` | yes |
| Its own text changed | `Public symbol modified: {name}` | yes |
| Removed from a file that is still there | `Public symbol removed: {name}` | yes |
| Stopped being public, also by becoming `pub(crate)` | `Public symbol modified: {name}` | yes |
| Rust `pub(crate)`, `pub(super)`, `pub(self)` or `pub(in ..)`, also one that becomes private | `Internal symbol ...: {name}`, with the same endings | the first of a file as a public one, each further one half |
| Deleted file | `Public symbol removed: {name}` (`Internal symbol removed` for an internal one) for each public or internal function and method, unless another changed file gained it | yes |
| Previous version not readable or not parsed | `Public symbol in a changed file: {name}` | yes |
| Unchanged, also when moved or in a renamed file | none | none |
| Only `#[cfg(test)]` items of a Rust file differ | none, also no `Signature changed` | none |
| Code outside all symbols differs, except in a test file without public symbols | `Code outside known symbols changed: {path}` | yes, once per file |
| Only a private symbol differs, in a file with public symbols | `Private code changed: {path}` | yes, once per file |
| Only a private symbol differs, in a file without public symbols | none, as before; `topSymbols` can name it | none |

**One name, several symbols (0827).** When two or more reasons of one report read the same and are about symbols, each says which it means: ` in {path}` at its end when the files differ, and the qualified name in place of the name (`Kit.save`, `Sub.save`) when they are of one file. Both appear when both apply. A reason whose text is there only once stays as it was. It holds for the reasons about symbols, entry points, handlers, `Signature changed`, data models and, from 0831, one environment variable. `Signature changed`, data model and environment variable reasons get the path only, at the very end. Two lines that are still the same after that, such as an overload in one file, stay. The first line of `change-context` follows the same rule for its own words, with the file behind the name: `signature of load in src/a.rs changed`.

**Test code (0824).** What a change edits in a test is low: read the diff and run the tests of the edited files. This holds for a test file, and for the test code of a Rust file where that can be told. It covers the reasons about symbols, entry points, handlers, code outside known symbols, private code, routes, data models, environment variables and configuration keys. A function that was removed, or whose signature changed shape, is high when a function outside the change that is no test still uses it, and medium when only tests outside the change still use it; the first line of `change-context` names such a user when this is its strongest reason. A removal or a new signature in test code is low only when nothing else can need it. That is so for a test that its runner calls by name: `test*` and `Test*` in Python, and `Test*`, `Benchmark*`, `Fuzz*` and `Example*` in a `_test.go`. It is also so for a function, not a method, when a complete call graph (`ledgerful index`) shows no user: a removed one in Rust and Python, and one with a new signature in Rust, Python, JavaScript and TypeScript. All else stays medium, because a user can be missed there: other functions, methods, types and constants, a function removed from a `conftest.py` (pytest uses a fixture by name), and every case where the graph is not complete or a limit may have cut the list of callers. Signatures of C, C++ and Java are not compared, so a function there with a new signature counts as edited. A call inside a macro of your own project is not seen. `Imports a file that is gone` and `Imports a name that is gone` keep their levels, also between tests. So do protected paths, dependencies, volume, temporal coupling and unread files. An environment variable that a production file also reads anew is judged by the production file.

What counts as a symbol's text, and what is not seen, is described in
[agent-output-contract.md](agent-output-contract.md) under "Changed symbols".

On **prospective** `--paths` (`analysisMode=prospective`), the semantic provider
emits one file-level
`Public API present (prospective): {path} ({n} public symbol(s))` at weight 0
instead (0284), or `Internal API present (prospective): {path} ({n} internal symbol(s))`
when the file has only internal ones. Signature shape risk sits **beside** these reasons with distinct
wording (`Signature changed: …`).

## See also

- Tracks: `0088-SignatureExtractionAndDiff`, `0091-SignatureExtractionTsPython`
- Module: `src/index/signature.rs`
- Provider: `src/impact/enrichment/signature_delta.rs`
