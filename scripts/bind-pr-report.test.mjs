import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { bindReport, identifyReport } from "./bind-pr-report.mjs";

const repository = { id: 10, full_name: "Ryan-AI-Studios/Ledgerful" };
const baseSha = "a".repeat(40);
const headSha = "b".repeat(40);
const nextSha = "c".repeat(40);

function fixture({ fork = false } = {}) {
  const headRepo = fork ? { id: 11 } : repository;
  const current = {
    number: 20, state: "open",
    base: { repo: repository, ref: "main", sha: baseSha },
    head: { repo: headRepo, ref: "feature", sha: headSha },
  };
  const run = {
    id: 30, workflow_id: 40, run_attempt: 2, event: "pull_request",
    path: ".github/workflows/ledgerful-pr-scan.yml", status: "completed", conclusion: "success",
    repository, head_repository: headRepo, head_sha: headSha, head_branch: "feature",
    pull_requests: fork ? [] : [current],
    run_started_at: "2026-01-01T02:00:00Z", updated_at: "2026-01-01T02:01:00Z",
  };
  const artifact = {
    id: 50, name: "ledgerful-pr-report-30-2", expired: false, created_at: "2026-01-01T02:00:19Z",
    workflow_run: {
      id: 30, repository_id: repository.id, head_repository_id: headRepo.id,
      head_sha: headSha, head_branch: "feature",
    },
  };
  const data = {
    event: { action: "completed", repository, workflow_run: structuredClone(run) },
    report: { prNumber: 20, baseRef: baseSha, headRef: headSha, headHash: nextSha },
    run: structuredClone(run), artifacts: [artifact], current: structuredClone(current),
    requests: [],
  };
  const get = async (route) => {
    data.requests.push(route);
    switch (route) {
      case "actions/runs/30/attempts/2": return data.run;
      case "actions/runs/30/artifacts?per_page=100":
        return { total_count: data.artifacts.length, artifacts: data.artifacts };
      case "pulls/20": return data.current;
      default: assert.fail(`Unexpected trusted metadata request: ${route}`);
    }
  };
  data.identify = () => identifyReport({ event: data.event, get });
  data.bind = async () => bindReport({ binding: await data.identify(), report: data.report, get });
  return data;
}

test("normal and provider-associated fork reports bind to an exact attempt artifact", async () => {
  for (const fork of [false, true]) {
    const data = fixture({ fork });
    if (fork) data.run.pull_requests = [data.current];
    await data.bind();
    assert.deepEqual(data.requests, [
      "actions/runs/30/attempts/2", "actions/runs/30/artifacts?per_page=100", "pulls/20",
    ]);
  }
});

test("requires a successful completed PR event and exact scan workflow attempt", async () => {
  const wrongEvent = fixture();
  wrongEvent.event.workflow_run.event = "push";
  await assert.rejects(wrongEvent.bind(), /completed successful PR scan/);
  assert.deepEqual(wrongEvent.requests, []);

  for (const change of [{ conclusion: "failure" }, { run_attempt: 1 },
    { path: ".github/workflows/ci.yml" }, { head_sha: nextSha }, { workflow_id: 41 }]) {
    const data = fixture();
    Object.assign(data.run, change);
    await assert.rejects(data.bind(), /Workflow run identity differs/);
    assert.deepEqual(data.requests, ["actions/runs/30/attempts/2"]);
  }
});

test("refuses missing or ambiguous originating PR before artifact selection", async () => {
  for (const edit of [
    (data) => { data.event.workflow_run.pull_requests = []; data.run.pull_requests = []; },
    (data) => { data.run.pull_requests.push({ ...data.current, number: 21 }); },
    (data) => { data.run.pull_requests[0].number = 21; },
    (data) => { data.run.pull_requests[0].head.repo = { id: 99 }; },
  ]) {
    const data = fixture();
    edit(data);
    await assert.rejects(data.bind(), /scan has (?:no consistent originating|ambiguous) PR association/);
    assert.deepEqual(data.requests, ["actions/runs/30/attempts/2"]);
  }
});

test("refuses unassociated fork reports even if a current PR exists", async () => {
  const data = fixture({ fork: true });
  await assert.rejects(data.bind(), /no consistent originating PR association/);
  assert.deepEqual(data.requests, ["actions/runs/30/attempts/2"]);
});

test("refuses current PR drift against the originating PR", async () => {
  for (const edit of [
    (pull) => { pull.state = "closed"; },
    (pull) => { pull.head.sha = nextSha; },
    (pull) => { pull.base.sha = nextSha; },
    (pull) => { pull.base.ref = "other-target"; },
  ]) {
    const data = fixture();
    edit(data.current);
    await assert.rejects(data.bind(), /current PR identity changed/);
  }
});

test("only a uniquely named, current, non-expired attempt artifact is identified", async () => {
  const valid = fixture();
  valid.artifacts.push({ ...valid.artifacts[0], id: 49, name: "ledgerful-pr-report-30-1",
    created_at: "2026-01-01T01:00:19Z" });
  assert.equal((await valid.identify()).artifactId, 50);
  for (const edit of [
    (records) => { records[0].name = "ledgerful-pr-report-30-1"; },
    (records) => { records[0].name = "ledgerful-pr-report"; },
    (records) => { records[0].created_at = "2026-01-01T01:59:59Z"; },
    (records) => { records[0].created_at = "2026-01-01T02:01:01Z"; },
    (records) => { records[0].expired = true; },
    (records) => { records[0].id = 0; },
    (records) => { records[0].workflow_run.id = 31; },
    (records) => { records.push({ ...records[0], id: 51 }); },
  ]) {
    const data = fixture();
    edit(data.artifacts);
    await assert.rejects(data.identify(), /artifact for this exact scan attempt|outside the verified scan attempt/);
    assert.equal(data.requests.length, 2);
  }
});

test("never uses report identity to choose the privileged target", async () => {
  for (const change of [{ prNumber: 21 }, { headRef: nextSha }, { baseRef: nextSha }, { prNumber: "20" }]) {
    const data = fixture();
    Object.assign(data.report, change);
    await assert.rejects(data.bind(), /report does not match the current PR, base and head/);
    assert.equal(data.requests.at(-1), "pulls/20");
  }
});

test("malformed report data cannot yield an admitted file or be echoed", (t) => {
  const temp = mkdtempSync(join(tmpdir(), "ledgerful-report-binding-"));
  t.after(() => rmSync(temp, { recursive: true, force: true }));
  const input = join(temp, "input.json");
  const event = join(temp, "event.json");
  const output = join(temp, "approved.json");
  const marker = "synthetic malformed report data";
  writeFileSync(input, marker);
  writeFileSync(event, "{}");
  const script = fileURLToPath(new URL("./bind-pr-report.mjs", import.meta.url));
  const workflowOutput = join(temp, "workflow-output");
  const result = spawnSync(process.execPath, [script, "admit", input, output, "schema.ts"], {
    encoding: "utf8",
    env: { ...process.env, GITHUB_EVENT_NAME: "workflow_run", GITHUB_EVENT_PATH: event,
      GH_TOKEN: "synthetic", GITHUB_OUTPUT: workflowOutput, REPORT_ARTIFACT_ID: "50" },
  });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /No PR report was admitted/);
  assert.ok(!result.stderr.includes(marker));
  assert.ok(!existsSync(output));
});
