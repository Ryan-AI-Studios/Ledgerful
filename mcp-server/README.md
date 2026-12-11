# Ledgerful MCP Server

`@ledgerful/mcp-server` wraps the Ledgerful CLI's existing `ledgerful mcp`
stdio server so AI coding agents can install it through npm without building
Rust locally.

```sh
npx @ledgerful/mcp-server
npm install -g @ledgerful/mcp-server
ledgerful-mcp
```

The package downloads the matching `ledgerful-{target}` release asset,
verifies the adjacent `.sha256` checksum file, caches the binary, and launches:

```sh
ledgerful mcp
```

Existing `ledgerful` binary naming is intentional: Ledgerful keeps the
backward-compatible CLI alias while the npm package carries the Ledgerful brand.

## Agent Configuration

**Preferred:** install from a Ledgerful binary on PATH (merges host configs safely):

```sh
# Top-N only: claude-code, cursor, codex, copilot
ledgerful mcp install
ledgerful mcp install --platform cursor --dry-run --json
ledgerful mcp status --json
```

- Prefer **PATH** `ledgerful` + args `["mcp"]` over npx when both exist.
- **Copilot / VS Code** uses top-level **`servers`** with `"type": "stdio"` (not `mcpServers`).
- Config write ≠ tools connected — reload the host; trust/approve prompts may still appear.

### Manual snippet (Claude/Cursor-style `mcpServers`)

```json
{
  "mcpServers": {
    "ledgerful": {
      "command": "ledgerful",
      "args": ["mcp"]
    }
  }
}
```

Or use the npm wrapper bin:

```json
{
  "mcpServers": {
    "ledgerful": {
      "command": "ledgerful-mcp"
    }
  }
}
```

### Copilot / VS Code (`.vscode/mcp.json`)

```json
{
  "servers": {
    "ledgerful": {
      "type": "stdio",
      "command": "ledgerful",
      "args": ["mcp"]
    }
  }
}
```

## Tools

The tool table is cross-checked against `src/commands/mcp/manifest.rs`.

| Tool | Description |
|---|---|
| `change_context` | Budgeted agent change packet: impact risk, capped `readSet`, doctor readiness, and pending ledger (schemaVersion 1). Prefer after `doctor --json`. |
| `scan` | Assess the impact and risk of uncommitted changes in the repository. |
| `search` | High-precision regex and text discovery for code symbols. |
| `ask` | Conceptual and semantic natural language queries about the codebase. |
| `ledger_status` | Get the current provenance status, including pending transactions and unaudited drift. |
| `ledger_search` | Search the architectural history and transaction ledger. Default omits ROLLBACK; pass `include_rollback` to restore. |
| `hotspots` | Identify brittle files with high change frequency or complexity. |
| `endpoints_changed` | List API endpoints affected by current changes. |
| `security_boundaries` | Inspect security policy boundaries and their risk status. |
| `dead_code` | Identify likely unused functions and types based on graph reachability. |
| `verify_plan` | Predict the verification plan for current changes. This is a prediction: no verification commands are executed, and affected-test completeness is not established. |

## Environment

| Variable | Purpose |
|---|---|
| `LEDGERFUL_MCP_BIN_OVERRIDE` | Use a trusted local Ledgerful binary instead of downloading a release asset. Useful for CI and development. |
| `LEDGERFUL_MCP_CACHE_DIR` | Override the binary cache directory. |
| `LEDGERFUL_MCP_RELEASE_TAG` | Select a different engine release tag. An alternate tag requires `LEDGERFUL_MCP_RELEASE_SHA256`. |
| `LEDGERFUL_MCP_RELEASE_SHA256` | Trusted SHA-256 for the selected alternate tag's archive on this platform. Obtain it independently of the download mirror. |
| `LEDGERFUL_MCP_RELEASE_BASE_URL` | Use a mirror for the archive bytes. The same digest checks apply. |
| `LEDGERFUL_MCP_SKIP_DOWNLOAD=1` | Skip the best-effort postinstall download. First run will still need a binary or override. |

The published npm tarball carries verified archive digests for the default
engine tag. The installer checks the digest before extraction and does not use
a mirror's checksum file. Source checkouts need a trusted local binary override
or an alternate release tag with its trusted digest.

Cache entries are isolated by wrapper version, engine tag, target and archive
digest. The wrapper checks the executable against the local verification receipt
before reuse. Keep the cache directory writable only by users you trust.

## Troubleshooting

- Unsupported platform: the loader supports `linux:x64`, `win32:x64`,
  `darwin:x64`, and `darwin:arm64`.
- Download failure: check that the release or mirror has the expected archive, or
  set `LEDGERFUL_MCP_BIN_OVERRIDE` to a trusted local executable.
- Checksum mismatch: verify that the archive matches the packaged or explicitly
  trusted digest. A different mirror cannot authorize different bytes.
- Invalid verified cache: remove the cache entry named in the error and retry.
