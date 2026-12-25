# Enforce lifecycle integrity

Track **0074** — make `enforce` a real local control without destroying
provenance, and keep the honesty copy matched to what client hooks can
actually guarantee.

## Fail-closed is a state machine (not post-commit exit 1)

Git has already created the commit when `post-commit` runs. Ledgerful therefore
**never** fails the git commit from post-commit. "Fail closed" means:

1. **commit-msg** creates a PENDING ledger row + `pending_hook_tx` sidecar
   (message-hash bind).
2. Git commit succeeds.
3. **post-commit promote**. If HEAD has another message than the sidecar,
   the sidecar goes, unless it is promote-failed; under observe a row that the
   hook started is rolled back with a reason first, and the sidecar stays if
   that fails.
   - **OK** → COMMITTED; drop sidecar; `verification_status = Unverified`
     (or `None` if risk was TRIVIAL); `verification_basis = None`.
   - **FAIL under enforce** → keep PENDING + sidecar; set
     `promote_failed=true` + `promote_error`; emit CRITICAL; return Ok to git.
4. **Next commit-msg** / `ledger status --exit-code` / `doctor` gate the
   orphan until recovery. Under observe commit-msg does not block: it warns
   that this commit gets no ledger entry until the orphan is recovered.

### Whose row, and leftovers

A PENDING row with `source = "HOOK"` belongs to the hook. Every other row
belongs to a person: no hook rolls it back or discards it. When a sidecar that
points at such a row is stale, only the sidecar goes and the row stays open (and
an ordinary commit may link it, as any single open row).

Under observe only, commit-msg also does the following. Enforce does not.

- **A finished commit without its entry** (`post-commit` did not run): when the
  sidecar matches HEAD and is not promote-failed, commit-msg records it as
  `recover-orphan --promote` does, then goes on with the new commit. If that
  fails, the sidecar is marked promote-failed.
- **A sidecar whose row is no longer open** (closed by hand, or already
  recorded) is removed. A promote-failed one whose row is missing stays.
- **A hook row without a sidecar** (for example from an older version) is not linked. It
  is rolled back with a reason that says its commit was not recorded. A
  `Ledger: <uuid>` line still links any row.

When the new commit has the same message as the sidecar (an amend, or a commit
tried again), commit-msg reuses the sidecar, as before. So if `post-commit` did
not run and the next commit repeats the message exactly, the two share one entry.

### Merge commits (post-merge)

Git runs `post-merge`, not `post-commit`, for a merge that it commits itself
(`git merge` or `git pull` without conflicts). There commit-msg is handed
`MERGE_MSG`: it records the parents of the coming commit in the sidecar and
does not link an open PENDING transaction unless the message has a
`Ledger: <uuid>` line. If that transaction has the same entity, the merge is
recorded as `<entity> (merge)`. `post-merge` promotes the entry only when HEAD
has exactly the recorded parents, then samples and indexes as post-commit does.
The intent prompt does not open for such a merge.
A fast-forward, a squash or `merge --abort` changes no entry. A merge that you
finish with `git commit` (after a conflict or `--no-commit`) is an ordinary
commit and may link the single open transaction. `merge --no-verify` records
nothing, like `commit --no-verify`.

If a merge fails after commit-msg has recorded it (for example, signing the
commit fails), the entry stays PENDING. Under enforce the pre-commit check
blocks before commit-msg can collect it: run
`ledgerful ledger recover-orphan --abandon --reason "..."`.

### Intent drafting in commit-msg (loopback only)

When commit-msg needs an intent for a commit that is not a well-formed
Conventional Commit and is not linked to a ledger transaction, it asks the
configured local model (`[local_model]` `generation_url`, else `base_url`) for a
draft. It sends the staged diff only to a plain `http://` loopback address
(`127.0.0.0/8`, `::1` or `localhost`; an `https://` URL is not used for
drafting); it never falls back to Ollama Cloud, OpenRouter or Gemini, follows
no redirect, uses no proxy, retries nothing, and the whole request (connect
through response body) must finish within **2 seconds**, of which at most 0.3
seconds are spent on connecting. Otherwise the hook
prints `[Ledgerful] Local intent draft unavailable (<reason>); using the commit
message.` with a short fixed reason (never the server's reply or the configured
URL) and records the commit message, exactly as when the model returns no
draft. `[Ledgerful] Drafting intent with the local model...` appears only when
a draft is attempted. After two timeouts without a draft in between, the hook
leaves that model alone for 24 hours, because every timeout costs the commit the
full 2 seconds; it then prints `[Ledgerful] Local intent draft paused until <time>`.
After the pause it asks again, with the same rule. A
draft that arrives in time clears the count, and a change of the model's URL or
name in the configuration ends the pause. The state is kept per repository.
Under `LEDGERFUL_NO_NETWORK` no draft is attempted.
Provenance and enforce behaviour are unchanged.

The drafting context is bounded. Before it is sent, the commit message is cut
to 4,000 bytes, the branch name to 200 bytes, recent commit history to 2,000
bytes and the staged diff to 8,000 bytes (each on a UTF-8 boundary, marked as
truncated for the model). The configured URL may be at most 2 KiB, and the
whole request (request line, headers and JSON body) at most 32 KiB. A draft
that would exceed either limit is not sent: the hook prints the fixed reason
`draft request too large` and records the commit message.

## HEAD bind = message-hash heuristic

There is **no** `git_commit` oid column in this track. Coverage is bound by
SHA-256 of the cleaned commit message body. That is amend-ambiguous and not a
cryptographic object-id bind, so do not claim otherwise. Cleaning cuts at Git's scissors
line (what an editor commit with `commit.verbose` puts above the diff) and drops
lines that start with `#` or with the configured comment string
(`core.commentString`, else `core.commentChar`; when both are set Git takes the
later one, Ledgerful prefers `commentString` where it can read the
configuration directly). The reason and the draft prompt contain neither
the diff below the scissors line nor the help text that Git puts at the end of
the file. **Limits:** with `auto`, the character that Git picks is not worked
out; `#` is assumed. When you set `GIT_EDITOR=:` yourself, the help text of a
commit without a diff stays in the reason. In an editor with `commit.cleanup`
`scissors`, `whitespace` or `verbatim`, comment lines of your own at the very
end are left out of the reason.

A commit that failed after commit-msg with exactly the message of HEAD looks
like HEAD's own entry. The sidecar therefore records the commit that HEAD was
when it was written: under observe, the sidecar is stale while HEAD is still
that commit. Enforce does not use this and blocks as for any orphan. A sidecar
from an older version does not tell, and is taken for HEAD's own entry.

"HEAD-covered" means a COMMITTED or durable `[SKIPPED]` row whose sidecar hash
matched HEAD at promote time, **or** an explicit promote-fail orphan still
retained for that hash.

### `HEAD_UNCOVERED` signal (honest minimum)

Status / doctor **`HEAD_UNCOVERED`** is **not** a full “material last commit
without any ledger row” scan. The implemented minimum signal is co-set with
orphan detection via the `pending_hook_tx` sidecar:

| Condition | `promote_orphan` | `head_uncovered` |
|---|---|---|
| Sidecar with `promote_failed` | yes | yes |
| Sidecar whose message-hash matches HEAD (pending not yet promoted) | yes | yes |
| No sidecar | no | no |

There is **no** independent walk of COMMITTED/SKIPPED rows against HEAD when the
sidecar is absent. Residual: a material HEAD with no row and no sidecar is
outside this heuristic (client `--no-verify` can create that gap). Do not claim
a full HEAD-coverage audit from this code alone.

## SKIPPED rows

Under enforce, adaptive trivial bypass and TUI Skip write a durable pending
sidecar whose summary starts with `[SKIPPED]`. Risk is non-TRIVIAL (`MEDIUM`)
so promote sets Unverified. After promote:

| Field | Value |
|---|---|
| Counts as coverage for HEAD-uncovered | Yes |
| Counts as verified / export PASS | **No** |
| `verification_status` | Unverified (never Verified) |
| `risk` | MEDIUM (not TRIVIAL — TRIVIAL promote would be `None`) |

**Ceiling:** SKIPPED = acknowledged non-coverage / non-material — never a
second phantom green.

## Recovery

```text
ledgerful ledger recover-orphan --promote
ledgerful ledger recover-orphan --abandon --reason "<required text>"
```

- `--promote` — commit PENDING as Unverified; drop sidecar.
- `--abandon` — durable MAINTENANCE row with reason; rollback pending; drop
  sidecar. Never silent delete without reason.

## Status exit codes (reconcile 0050)

| Mode | `--exit-code` |
|---|---|
| **enforce** | Exit **1** on pending, unaudited, promote orphan, or HEAD-uncovered |
| **observe** | Exit **0** + banner WARN (0050: no blocking exits by default) |
| **observe + opt-in** | `--strict-observe-signal` or `LEDGERFUL_STRICT_OBSERVE_SIGNAL=1` → exit **2** |

## Doctor CRITICAL codes

| Code | Meaning |
|---|---|
| `PROMOTE_ORPHAN` | promote_failed sidecar and/or HEAD-matching pending without COMMITTED |
| `HEAD_UNCOVERED` | same orphan/sidecar heuristic as `PROMOTE_ORPHAN` (enforce CRITICAL); **not** a full material-HEAD-without-row scan — see above |
| `INTENT_NEVER_UNDER_ENFORCE` | `intent.required=never` while gate=enforce |
| `PHANTOM_PROMOTED_WITHOUT_VERIFY` | WARN: legacy Verified without verification_results row |

Doctor exits **1** when any CRITICAL is present.

## Client-hook ceiling (honesty)

Local hooks are always outrun by:

- `git commit --no-verify`
- `core.hooksPath` pointing elsewhere
- missing / replaced hook binaries

**Green local hooks ≠ unbypassable enforced control.** Hard enforcement for
shared policy needs a CI/remote rule. This track hardens the *local* invariant
and makes that ceiling explicit.

## Manual ledger commit and the git hook (0557)

`transactions.source` says who opened the row. A CLI `ledger start` stores `CLI`. The commit-msg fallback stores `HOOK`. `ledger_entries.origin` stays `LOCAL` for both and is not this distinction. `source` is not part of the signature basis. A linked PENDING row keeps the source it already has.

Commit-msg reads a message reference before it counts open rows. `Ledger:` wins over `Ledger-Tx:`. The value must be a bare UUID on its own line.

| Reference | Classification | Second transaction |
|---|---|---|
| No reference, exactly one PENDING | `LinkPending` of that row | No. Source stays as stored. |
| Bare UUID that resolves to a PENDING id | `LinkPending` of that id, even when other PENDING rows are open | No. |
| Bare UUID that resolves to a live COMMITTED transaction | `AlreadyCommitted` | No. |
| Bare UUID with no transaction row and at least one ledger entry | `AlreadyCommitted` (committed-entry fallback) | No. This is not a live transaction status and it is not `verification_status = verified`. |
| No reference and zero PENDING; a reference whose live status is neither PENDING nor COMMITTED, including `ROLLED_BACK`; a reference with no row and no entries; or no reference and more than one PENDING | `Fallback`, or `AmbiguousMulti` which falls through to the same capture | When staged files are present, a new `HOOK` row. Not a deletion. Nothing staged appends no row. |

Three orders:

| Order | Rows | What each row is | Verification |
|---|---|---|---|
| One PENDING and no message reference, or a `Ledger:` / `Ledger-Tx:` line that resolves to that PENDING id | 1 | The already-open transaction, linked and then promoted. Name it by its stored `source`. | `unverified`, or null when hook risk is `TRIVIAL`. Never `verified`. |
| `ledger commit`, then a git message line `Ledger: <that committed uuid>` or `Ledger-Tx: <that uuid>` that resolves COMMITTED or to the committed-entry fallback. `ledger commit --with-git` writes `Ledger: {tx_id}` from the default template only when no `git_commit_template` is configured and `--git-message` is not passed | 1 | The committed row. The hook does not start another transaction | The status `ledger commit` stored. The normal commit path stores SQL null. The entry fallback is not `verified`. |
| `ledger commit`, then a git commit with no such line, and with zero PENDING | 2 | The CLI commit, plus a `HOOK` row whose summary is the commit subject | CLI row stays SQL null. `HOOK` row is `unverified` when its risk is not `TRIVIAL`. Neither value is `verified`. |

Same summary does not merge those rows and does not make them two verified changes. A later commit with a different subject and no ledger line, while nothing is PENDING, appends another `HOOK` row. An amend with staged files and no ledger line, while nothing is PENDING, appends another `HOOK` row and leaves the earlier row in place. An amend with no staged files appends nothing. A second post-commit with no sidecar does not insert a row.

A recognized reference resolves to a live COMMITTED transaction, a live PENDING transaction, or the committed-entry fallback. It does not mean `verification_status = verified`. An unknown or missing reference falls back to a new `HOOK` row when files are staged.

`verify --tx-id` can store the id on `verification_runs` and `verification_results` while the ledger entry fields stay null. Those tables are not a `verified` claim on the entry. Track 0556 owns that readout.
