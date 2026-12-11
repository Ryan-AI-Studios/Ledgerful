import { createHash } from "node:crypto";
import { appendFile, lstat, readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const REPOSITORY = "Ryan-AI-Studios/Ledgerful";
const SCAN_WORKFLOW = ".github/workflows/ledgerful-pr-scan.yml";
const MAX_REPORT_BYTES = 64 * 1024 * 1024;
const POSITIVE_ID = (value) => Number.isSafeInteger(value) && value > 0;
const SHA = /^[a-f0-9]{40}$/;

function isCommitSha(value) {
  return typeof value === "string" && value.length === 40 && SHA.test(value);
}

class EvidenceError extends Error {}

function requireEvidence(valid, reason) {
  if (!valid) throw new EvidenceError(reason);
}

function isScanRun(run, repositoryId) {
  return run?.event === "pull_request" &&
    run.status === "completed" && run.conclusion === "success" &&
    run.repository?.id === repositoryId &&
    POSITIVE_ID(run.id) && POSITIVE_ID(run.workflow_id) &&
    POSITIVE_ID(run.run_attempt) && POSITIVE_ID(run.head_repository?.id) &&
    isCommitSha(run.head_sha) &&
    typeof run.head_branch === "string" && run.head_branch.length > 0;
}

function matchesHead(pull, run, repositoryId) {
  return pull?.base?.repo?.id === repositoryId &&
    pull.head?.repo?.id === run.head_repository.id &&
    pull.head.sha === run.head_sha && pull.head.ref === run.head_branch;
}

function samePull(left, right) {
  return left?.number === right.number &&
    left.base?.repo?.id === right.base.repo.id &&
    left.base.ref === right.base.ref && left.base.sha === right.base.sha &&
    left.head?.repo?.id === right.head.repo.id &&
    left.head.ref === right.head.ref && left.head.sha === right.head.sha;
}

export async function identifyReport({ event, get }) {
  const repositoryId = event?.repository?.id;
  const announced = event?.workflow_run;
  requireEvidence(event?.action === "completed" && event?.repository?.full_name === REPOSITORY &&
    POSITIVE_ID(repositoryId) && isScanRun(announced, repositoryId), "Expected a completed successful PR scan");

  const exact = await get(`actions/runs/${announced.id}/attempts/${announced.run_attempt}`);
  requireEvidence(isScanRun(exact, repositoryId) && exact.path === SCAN_WORKFLOW &&
    exact.id === announced.id && exact.run_attempt === announced.run_attempt &&
    exact.workflow_id === announced.workflow_id && exact.head_sha === announced.head_sha &&
    exact.head_branch === announced.head_branch && exact.head_repository.id === announced.head_repository.id,
  "Workflow run identity differs from the completed scan");

  const associations = [announced.pull_requests, exact.pull_requests];
  requireEvidence(associations.every((items) => Array.isArray(items) && items.length <= 1),
    "The completed scan has ambiguous PR associations");
  const trusted = associations.flat();
  const origin = trusted[0];
  requireEvidence(trusted.length > 0 && POSITIVE_ID(origin?.number) &&
    matchesHead(origin, exact, repositoryId) && typeof origin.base.ref === "string" &&
    origin.base.ref.length > 0 && isCommitSha(origin.base.sha) &&
    trusted.every((item) => samePull(item, origin)),
  "The completed scan has no consistent originating PR association");

  const artifacts = await get(`actions/runs/${exact.id}/artifacts?per_page=100`);
  requireEvidence(Array.isArray(artifacts?.artifacts) && artifacts.total_count === artifacts.artifacts.length,
    "Expected a complete artifact list for the scan run");
  const attemptName = `ledgerful-pr-report-${exact.id}-${exact.run_attempt}`;
  const matching = artifacts.artifacts.filter((artifact) => artifact?.name === attemptName);
  requireEvidence(matching.length === 1, "Expected one artifact for this exact scan attempt");
  const [artifact] = matching;
  const began = Date.parse(exact.run_started_at);
  const ended = Date.parse(exact.updated_at);
  const created = Date.parse(artifact.created_at);
  requireEvidence(POSITIVE_ID(artifact.id) && artifact.expired === false &&
    Number.isFinite(began) && Number.isFinite(ended) && Number.isFinite(created) &&
    began <= created && created <= ended &&
    artifact.workflow_run?.id === exact.id && artifact.workflow_run.repository_id === repositoryId &&
    artifact.workflow_run.head_repository_id === exact.head_repository.id &&
    artifact.workflow_run.head_sha === exact.head_sha && artifact.workflow_run.head_branch === exact.head_branch,
  "Artifact metadata is outside the verified scan attempt");
  return { artifactId: artifact.id, exact, origin, repositoryId };
}

export async function bindReport({ binding, report, get }) {
  const { exact, origin, repositoryId } = binding;
  const pull = await get(`pulls/${origin.number}`);
  requireEvidence(pull?.state === "open" && matchesHead(pull, exact, repositoryId) &&
    samePull(origin, pull),
  "The current PR identity changed during validation");

  requireEvidence(report?.prNumber === pull.number && report?.headRef === pull.head.sha &&
    report?.baseRef === pull.base.sha, "The report does not match the current PR, base and head");
}

function githubRead(token) {
  return async (route) => {
    const response = await fetch(`https://api.github.com/repos/${REPOSITORY}/${route}`, {
      headers: {
        Accept: "application/vnd.github+json",
        Authorization: `Bearer ${token}`,
        "X-GitHub-Api-Version": "2022-11-28",
      },
      redirect: "error",
      signal: AbortSignal.timeout(15_000),
    });
    requireEvidence(response.ok, `GitHub identity lookup failed (HTTP ${response.status})`);
    requireEvidence(!/rel="next"/i.test(response.headers.get("link") ?? ""),
      "GitHub returned more artifacts than can be considered");
    return response.json();
  };
}

async function main() {
  const [mode, input, output, schemaPath] = process.argv.slice(2);
  const { GITHUB_EVENT_NAME, GITHUB_EVENT_PATH, GITHUB_OUTPUT, GH_TOKEN, REPORT_ARTIFACT_ID } = process.env;
  requireEvidence(GITHUB_EVENT_NAME === "workflow_run" && GITHUB_EVENT_PATH && GITHUB_OUTPUT && GH_TOKEN,
    "Expected a protected workflow_run and workflow output path");
  const event = JSON.parse(await readFile(GITHUB_EVENT_PATH, "utf8"));
  const get = githubRead(GH_TOKEN);
  if (mode === "identify" && process.argv.length === 3) {
    const { artifactId } = await identifyReport({ event, get });
    await appendFile(GITHUB_OUTPUT, `artifact-id=${artifactId}\n`);
    return;
  }
  requireEvidence(mode === "admit" && process.argv.length === 6 && /^[1-9][0-9]*$/.test(REPORT_ARTIFACT_ID ?? ""),
    "Expected the exact source artifact, report input, fresh output and pinned schema");
  const file = await lstat(input);
  requireEvidence(file.isFile() && file.size > 0 && file.size <= MAX_REPORT_BYTES,
    "Report must be a regular file within the size bound");
  const bytes = await readFile(input);
  requireEvidence(bytes.length === file.size, "Report changed while being read");
  const report = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
  const { validateReport } = await import(pathToFileURL(resolve(schemaPath)).href);
  validateReport(report);
  const binding = await identifyReport({ event, get });
  requireEvidence(String(binding.artifactId) === REPORT_ARTIFACT_ID,
    "The source artifact changed after download");
  await bindReport({ binding, report, get });
  await writeFile(output, bytes, { flag: "wx", mode: 0o600 });
  await appendFile(GITHUB_OUTPUT, `report-sha=${createHash("sha256").update(bytes).digest("hex")}\n`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch((error) => {
    // JSON parse or IO errors can contain report text. Do not echo their details.
    const reason = error instanceof EvidenceError ? error.message : "Could not read or validate the report.";
    console.error(`No PR report was admitted. ${reason}`);
    process.exitCode = 1;
  });
}
