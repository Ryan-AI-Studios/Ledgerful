# Frontend Notes — moved

The backend→frontend contract (and the frontend→backend contract) now live in a single
bidirectional source of truth:

**`C:\dev\coordinated\coordination.md`**

Do not maintain contract details here. When the backend changes an `/api/*` payload, a config gate
that alters an API response, daemon behavior the dashboard depends on, the SOC2 export layout, or the
telemetry contract, update `coordination.md` (§3–§6) in the same change. See `coordination.md` §10
(Coordination Protocol).

Track 0511: `GET /api/trends` adds omit-empty `lastDay` when `data` is empty and an older `project_trend_days` day exists. See `coordination.md`.

Track 0556: `GET /api/verify/health` stays `HEALTHY` | `DEGRADED` | `FAILING`. A HEALTHY `message` may be the cheap sentence `Cheap command recorded: git --version. Not a project-suite pass.` A HEALTHY response with no message keeps the freshness-window card summary. See `coordination.md` §4.2 and §4.6.

Track 0699: the health status enum (`HEALTHY` | `DEGRADED` | `FAILING`) and field set are unchanged. `GET /api/verify/health` describes the latest run that checked something: when the latest run recorded "no checks ran" (the `noChecks` marker in `plan_json`), it reports the status of the last older run that is not marked (or `DEGRADED` when no checked run is recorded) and its `message` starts `The latest verification run ran no checks` and ends `This status is from the last run that checked something.` (or `No run that checked anything is recorded.`). The card renders the message as the summary on `FAILING` and `DEGRADED`; on a healthy status it does not show the note (it shows the freshness-window summary or the cheap sentence), so the note is available only through the API in that case. `GET /api/verify/history` counts a no-checks run as neither passed nor failed and omits a date whose only runs are such runs. See `coordination.md` section 4.6.

Track 0608 adds the [revision-bound change evidence API](change-evidence.md). See `coordination.md` §3–§6 and the [engine OpenAPI contract](api/openapi.json).

Track 0890: `GET /api/projects` `health_score` ignores the impact report on a clean working tree, and reads a missing report, a report for another HEAD or other files, or a clean-tree marker on a changed tree as unknown (60 before doctor penalties). `riskLevel` of a hotspot is at most `MEDIUM` below complexity 10 and at most `HIGH` below 20. `GET /api/compliance/signatures` adds `signerFingerprint` (string or null) and `signerKnown` (boolean or null); `signerKnown` says that the key is pinned, not that the signature is valid, so read it with `status`; it is null without a key and when the configuration cannot be read. See `coordination.md`.
