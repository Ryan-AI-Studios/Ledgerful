# Ledgerful MCP Server

Ledgerful provides a Model Context Protocol (MCP) server that exposes its intelligence as tools for AI coding agents. Tools do not mutate product code; `search` may create or write local `.ledgerful` index state (cache).

## Registration (preferred)

Use the built-in installer for the **Top-N** platforms only:

| Platform id   | Default scope | Notes |
|---------------|---------------|--------|
| `claude-code` | user          | Top-level `mcpServers` in `~/.claude.json` — never `projects[cwd]` for user scope |
| `cursor`      | user          | `mcpServers` in `~/.cursor/mcp.json` |
| `codex`       | user          | `[mcp_servers.ledgerful]` in `~/.codex/config.toml` |
| `copilot`     | project       | **`servers`** + `"type":"stdio"` in `.vscode/mcp.json` (not `mcpServers`) |

```bash
# Detect installed hosts, or pass --platform <id> (repeatable)
ledgerful mcp install
ledgerful mcp install --platform cursor --scope user
ledgerful mcp install --platform copilot --scope project --dry-run --json

# Presence only (no mutation; file presence ≠ host connected)
ledgerful mcp status --json

# Remove only the ledgerful entry (idempotent if absent)
ledgerful mcp uninstall --platform cursor
```

Launcher modes (`--launcher auto|path|npx`, default `auto`):

- **path:** absolute `ledgerful` (or `ledgerful.exe`) + args `["mcp"]` only
- **npx:** `npx -y @ledgerful/mcp-server` (Windows prefers `npx.cmd`)
- **auto:** path if on PATH, else npx with a warning that published npm may lag the engine

Install is **merge-only** (preserves other MCP servers), writes a sibling `.bak`
by default, and uses atomic temp+rename. It does **not** shell out to
`claude mcp add` / `codex mcp add` / `code --add-mcp`.

**Written ≠ connected.** After install, reload the host. Codex project scope may
need interactive project trust; Claude Code / VS Code may prompt to approve the
server. Status reports config-file presence only.

Both `ledgerful mcp` and `ledgerful mcp serve` start the same stdio server. Pass the global `-C` option to select the worktree. Initialization, listing tools, and ping need no repository setup. When an existing tool first needs state, it performs the usual legacy migration if applicable. Trusted CLI child tools still follow normal CLI startup.

### Wire framing

The server reads JSON-RPC 2.0 over stdin and writes replies to stdout; stdout carries
only MCP messages and diagnostics go to stderr. Two framings are accepted, chosen per
message, and **each reply uses the framing of its request**:

- **Newline-delimited JSON** (the MCP 2025-06-18 stdio transport, used by Claude Code
  and Codex CLI): one UTF-8 JSON-RPC message per line, terminated by LF or CRLF. Replies
  are one compact JSON object followed by a single LF.
- **`Content-Length` frames** (legacy, LSP-style): a header block, a blank line, then
  exactly the declared number of body bytes. A message is read in this mode when its
  first line starts with `Content-Length:` or `Content-Type:` (ASCII case-insensitive,
  optional leading spaces or tabs). Replies are `Content-Length: <bytes>

<json>`
  with no trailing newline. Any other header after the first line is ignored.

A client may mix both framings in one session. Blank or whitespace-only lines between
messages are skipped, and end of input between messages ends the server with exit 0.

Limits and errors:

- A JSON line or `Content-Length` body may hold at most 16 MiB; a header block at most
  16 KiB. Both limits apply while bytes arrive.
- A complete message that is not valid UTF-8 or not a JSON-RPC request gets a `-32700`
  "Parse error" reply with `"id": null`, in that message's framing, and the server keeps
  reading.
- A JSON-RPC request without an `id` is a notification and gets no reply, including
  `initialize`. A request with `"id": null` (an invalid MCP request id) gets no reply
  either. Reading continues with the next message.
- A message whose boundary cannot be trusted ends the server with exit 1 and an
  `MCP framing: ...` diagnostic on stderr, without writing to stdout: a line or header
  block over its limit, a `Content-Length` over 16 MiB, a missing, duplicate or
  non-numeric `Content-Length` (digits only, no sign), or end of input inside a header
  block, a body or an unterminated JSON line.
- A client that sends an extension header (for example `X-Foo:`) **before**
  `Content-Length` now has that line read as a newline message: it gets a `-32700`
  reply and the following frame is then read on its own. Put `Content-Length` or
  `Content-Type` first.
- A UTF-8 byte-order mark at the start of input is not stripped; the first message then
  gets `-32700`.
- Compared with earlier versions: the `Content-Length` value may follow the colon with
  any spaces or tabs (or none); header lines are never decoded, so a non-UTF-8 extension
  header is ignored; only spaces, tabs and CR count as blank between messages (a line
  holding a form feed or other whitespace is read as a message and gets `-32700`); and a
  line starting with CR before `Content-Length:` is read as a newline message.

### Manual / npm (optional)

```bash
# PATH binary (default build includes mcp)
ledgerful mcp

# npm wrapper (downloads pinned engine; pin may lag)
npx @ledgerful/mcp-server
```

Copilot / VS Code gallery MCP installs share the same workspace
`.vscode/mcp.json` shape (`servers`) — they coexist; install only upserts the
`ledgerful` entry.

Advanced Claude Code `.mcp.json` may expand `${VAR}` in command fields; install
still writes concrete command/args and never writes secrets or embedding URLs.

## Tools

1. `change_context`: Budgeted agent change packet (impact risk, capped `readSet`, doctor readiness, pending ledger). Prefer after `doctor --json`.
2. `scan`: Run impact scan on current repo. Success text is the structured `scan --impact --json` document after the provenance line (0552).
3. `search`: BM25/regex code search. Tool text is a **single JSON object**
   (`schemaVersion` 1, `results[]`) from CLI `search --json` — not NDJSON lines — behind the structured provenance line (0552): strip that line, then parse the rest. See `docs/agent-output-contract.md` § MCP structured output frame.
   `results[].path` is an identifier (`path`, `oldPath`, `filePath`, `callerFilePath`, `sourceFile`, `registrationFile`, `handlerFile`, and ledger `entity`): open it as returned. Snippets and every other string stay display text and are not unescaped. See `docs/agent-output-contract.md` § String sanitation (structured).
4. `ask`: Semantic Q&A with context assembly (MCP children default to zero cloud egress). Tool text includes the CLI stdout `[AskMeta]` trailer after a model answer; the MCP envelope stays `{content,isError}`.
5. `ledger_status`: Current pending/unaudited state. Envelope stays `{content,isError}` (0190). Inner JSON may add `degraded` + sorted `warnings` when pending/unaudited loads fail; `pending` remains present.
6. `ledger_search`: Full-text search transactions. Default omits ROLLBACK; pass `include_rollback` to restore.
7. `hotspots`: Current hotspot rankings. **In-process array** (not the CLI `{files:[…]}` envelope).
8. `endpoints_changed`: API endpoints affected by current diff. Tool text is the CLI `endpoints --changed --json` envelope (`schemaVersion` 1, `results[]`) behind the structured provenance line (0552).
9. `security_boundaries`: Security policy graph summary. Tool text is the structured `security boundaries --json` document behind the provenance line (0552).
10. `dead_code`: Confidence-ranked dead code candidates in the repo. Unless the call graph is complete, a second text block says so.
11. `verify_plan`: Prediction of the verification plan for the current diff. No verification commands are executed. The framed object flattens the existing plan and adds `executionAssurance` (`execution: planned`, zero recorded results, `selectionCompleteness: not-established`). Completeness is not established. `scan --impact` still runs, but the saved reports and stored packets stay as they are. Sanitized command text is not a copy-paste guarantee.
12. `architecture_propose`: Project one additional resolved directional `fileCall` between two existing repo-relative files in distinct components. Send `from`, `to`, `kind`, and full lowercase `head`. Prepare without `context`, then replay the same request with the returned `observedContext.token` as `context`. The tool uses the server's effective worktree and existing private canonical state. It runs in process without indexing, writes, subprocesses, or network requests. Evaluated and unknown packets use the structured frame and always carry `permission: "unknown"`. Malformed arguments use the sanitized `isError: true` frame. The measured engine-size R2 graph exceeds the 25,000 raw-row ceiling and returns unknown. Multiple raw rows can project to one pair. After editing, index and check the actual source. [Packet and limits](../../agent-output-contract.md#architecture-propose-schema-v1)

## Known Limitations

- No streaming.
- No **product-code** mutations. `search` may **create or write** local
  `.ledgerful` index state (cache) via `--auto-index` (0134); multi-second
  possible. Large/cold repos may prefer explicit `ledgerful index` before MCP
  search (120s spawn ceiling).

The MCP tool set is a **subset** of the full CLI (no `doctor`, `gate mode`, `config view`, etc. as
MCP tools). Prefer the CLI for those; use MCP when the host only exposes MCP.

## Runtime discovery

```bash
ledgerful mcp --help
ledgerful mcp install --help
# MCP itself is stdio JSON-RPC (newline-delimited or Content-Length framed; see "Wire framing");
# list tools via your host's tool-list UI after connect
```

Default builds include the `mcp` feature. Source builds without `--features mcp` (or without
defaults) will not expose the `mcp` subcommand.

## Troubleshooting

- **agent can't find ledgerful on PATH**: Install from
  [`docs/installation.md`](../../installation.md) or use
  `npx @ledgerful/mcp-server` / `cargo run --features mcp -- mcp`. Prefer
  `ledgerful mcp install --launcher path` once the binary is on PATH.
- **MCP feature missing**: Rebuild with default features or explicit `--features mcp`.
- **tools not live after install**: Config was written; reload/approve in the host
  (written ≠ connected).
