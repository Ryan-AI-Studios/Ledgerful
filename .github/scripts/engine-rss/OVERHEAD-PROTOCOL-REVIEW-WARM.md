# Engine #697 hosted capture-on/off overhead protocol (review-warm)

Predeclared 2026-11-29 UTC before the run. This is a new protocol, not a change to
the completed impact-warm protocol. The impact-warm result remains recorded as
inconclusive and is not reinterpreted here.

Amended 2026-11-30 UTC, before the rerun: the sample count is raised from 5 to 25 per
block because the 2026-11-29 run resolved in ticks but not *enough* of them (80 off
ticks against the 150 minimum). Every limit, tolerance, budget, timeout and threshold
is unchanged. See "Amendment 2026-11-30" below and the measured correction in the next
section.

## Why a revised protocol

The first hosted capture-on/off check used the local design verbatim:
8 blocks x 20 impact-warm samples, 80 per mode. All 160 samples completed and
every receipt reconciled, but the hosted runner executes impact-warm in about
0.5 s. That produced only 1.3-1.8 nonzero RSS ticks per sample:

- on 107 ticks, off 140 ticks;
- 140 off ticks is below the predeclared 150 minimum, so the run is
  inconclusive by design;
- the absolute tick change was +23.57 %, also above the unchanged 10 % limit.

p50 (-7.72 %) and refresh per nonzero tick (+2.98 %) were within their limits.
At this resolution one tick is 0.71 percentage points, so the tick metric
cannot be adjudicated. Increasing impact-warm samples would not fix a
per-sample tick-rate difference.

`review-warm` uses the same probe overlay, the same witness path and the same
tick/refresh accounting. The recorded hosted `ci-windows-latest` review-warm
latency is 12,902/12,995 ms (#697) and 13,726/14,036 ms (#698), i.e. roughly
13-14 s per sample. The exact hosted tick yield is not recorded, so the
predeclaration uses a bounded reading: the local review-warm pilot recorded
about 75 nonzero ticks per sample, and the hosted impact rate (~2.7-3.5
ticks/s) gives a lower bound of roughly 35-50 ticks per 13-14 s sample. Twenty
off samples therefore produce roughly 700-1,500 ticks. Any reading in that
range is at least about 4.7 times the 150-tick minimum, and one tick is at most
about 0.15 percentage points, well below the 10 % limit. The tick metric is
resolvable under every recorded rate.

**Measured correction (2026-11-30).** That estimate was wrong. Run `46311146687`
recorded `observedMs` of 1,126-1,258 ms per sample, not 13-14 s (the ~13 s figure is
the receipt's `samplesMs`, which includes per-sample setup), and exactly **4.000
nonzero ticks per sample in every one of its 8 blocks** — 20 ticks per 5-sample block,
80 on / 80 off. So 20 off samples produce **80** ticks, below the 150 minimum: the run
was `inconclusive` even though p50 (-0.91 %), refresh per nonzero tick (-1.18 %) and
absolute tick change (0.00 %) all passed. Tick resolution is the only thing this
protocol version failed on, and it is a sample-count problem, not a tolerance problem.

## Fixed inputs

| Item | Value |
|---|---|
| Repository | `Ryan-AI-Studios/Ledgerful` |
| Diagnostic ref | `refs/heads/diagnostics/engine-rss-697-v3-overhead` |
| Candidate | `4ebb4b9f60cbf84bfdd4520339e323d00247bc73` (single commit on `d9bd8e7` main; rebased #697 head) |
| Diagnostic tip | one commit whose sole parent is the candidate |
| Probe overlay | `9af65010e9421a9079982a32267b247d8b153efbe41789114a357d0da6e2bf00` |
| Fixture tree | `9548c3ebd4aed1d9a80c22efdc4b2e2842c98abc` |
| Fixture identity | 693 commits, file id `1318:a633a5e8055c`, root `85ace228532eb523a4840c34d2ae59850b6cb6ae` |
| Host class | `ci-windows-latest` |
| Runner | GitHub `windows-latest` |
| Workload | `review-warm` only |
| Witness ceiling | `218103808` bytes (recorded and validated per witness episode; not an outcome limit) |

## Design

- Eight blocks in the fixed order `on,off,off,on,off,on,on,off`.
- 25 measured samples per block; 100 samples per mode; 200 total.
- One fresh sibling-free fixture parent and a detached clone of the candidate
  per block; the fixture tree/commit/file identity is asserted every block.
- One exact candidate build with the reviewed overlay; the binary digest is
  checked before every block.
- `bench --fixture <fixture> --workload review-warm --runs 25
  --host-class ci-windows-latest --output <outside fixture> --json`.
- Workload cap 240 s, build cap 25 min, rustup 360 s; all of these child caps
  sit inside one 50-minute global wall clock from script start.
- The witness is enabled only on `on` blocks via
  `LEDGERFUL_BENCH_RSS_WITNESS`; `off` blocks must report witness `disabled`.
- `on` blocks require `reconcilesReceipt = true`; every receipt must validate
  against the candidate, host class and exactly 25 samples.

## Unchanged limits and outcomes

- p50 increase at most +10 %.
- Refresh per nonzero tick increase at most +25 %.
- Absolute nonzero tick change at most 10 %.
- All three comparisons use exact inclusive cross-products.
- At least 150 observed off ticks; less is inconclusive.
- Exit 0 only when all three limits and the tick resolution pass.
- Exit 2 for a tolerance miss; exit 3 for insufficient resolution; exit 1 for
  an execution or validation failure.
- No extension, no extra samples, no early pass, one attempt on this protocol.
- Overhead only. The check publishes no attribution, does not run
  `bench --check`, does not alter any budget, and does not reinterpret the
  historical #697 `not-within-budget` result.

## Evidence to retain

The workflow uploads `engine-rss-overhead/overhead.json` (1-day retention).
The packet records the run id, run attempt, runner image, build digest,
per-block receipts and both mode summaries with ordered samples, ticks and
refresh time, plus the three percentage changes and the verdict. A temporary
cleanup failure after the verdict is saved is recorded on stderr and does not
alter the saved verdict.

## Amendment 2026-11-30 — larger pre-recorded sample count (rebind to `d9bd8e7` + `4ebb4b9`)

Recorded **before** the rerun was dispatched, so the count is predeclared and not
chosen after seeing data.

| Quantity | 2026-11-29 protocol | This rerun |
|---|---|---|
| `$Runs` per block | 5 | **25** |
| blocks per mode | 4 | 4 (unchanged) |
| samples per mode | 20 | **100** |
| total samples | 40 | **200** |
| measured ticks/sample | 4.000 (all 8 blocks) | 4.000 (same harness, same runner class) |
| expected off ticks | 80 (observed 80) | **400** |
| minimum off ticks | 150 | 150 (unchanged) |
| margin over the minimum | 0.53x | **2.67x (+250 ticks)** |
| one tick as % of off ticks | 1.25 pp | **0.25 pp** |

Tick rate is the measured value from run `46311146687`, not the earlier estimate. The
floor is still cleared if the per-sample tick rate falls below 1.5 (a 62 % collapse).
`--runs` is bounded to `1..=30` by `src/cli/args/ops.rs`, so 25 is inside the harness's
own limit.

Timing: build 732 s + rustup 9 s + 8 blocks x (45.9 s setup + 1.2 s warmup + 25 x
1.19 s) is roughly 23-24 minutes, inside the unchanged 240 s per-invocation cap
(76.9 s used), the 50-minute global wall clock, and the 66/75-minute workflow timeouts.

This is a **new predeclaration for a new run**, not an extension of the 2026-11-29 run
and not a partial-sample rescue: the earlier run's verdict stays `inconclusive` on the
record. No tolerance, budget, threshold, minimum tick count or timeout is relaxed, and
the candidate/tree identity is re-pinned to the exact post-rebase tree.
