"""Resolve the verifier against a scratch copy of the protected engine lock."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tomllib


REPOSITORY = "Ryan-AI-Studios/Ledgerful"
BRANCH = "refs/heads/proof/updater-sigstore-product-graph"
PRODUCT_HEAD = "e238d69ab8a262591edaee65d7b7d92f0a9f6d62"
PRODUCT_LOCK_BLOB = "2447875b8862f5c422a312a709d3e8554fc8a134"
FIXTURE = Path("tests/fixtures/updater-trust-product-graph")
WORKFLOW = ".github/workflows/updater-trust-product-graph.yml"
RUST = "1.98.1"
DEPENDENCY = b'sigstore-verify = { version = "=0.18.0", default-features = false, features = ["aws-lc-rs"] }\n'
TARGETS = ("x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc", "aarch64-apple-darwin", "x86_64-apple-darwin")
SIGSTORE = {
    "sigstore-bundle", "sigstore-crypto", "sigstore-merkle", "sigstore-rekor",
    "sigstore-trust-root", "sigstore-tsa", "sigstore-types", "sigstore-verify",
}
VERIFIER_NETWORK = {"native-tls", "openssl", "reqwest", "rustls", "sigstore-oidc", "sigstore-sign", "sigstore-tuf"}


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def git(*args, cwd=None):
    return subprocess.check_output(["git", *args], cwd=cwd, timeout=45)


def guard():
    require(os.environ.get("GITHUB_EVENT_NAME") == "push" and os.environ.get("GITHUB_REF") == BRANCH,
            "graph proof must run on the dedicated branch push")
    require(os.environ.get("GITHUB_REPOSITORY") == REPOSITORY, "unexpected engine repository")
    require(Path(__file__).resolve().parent == Path.cwd().resolve() / FIXTURE, "unexpected fixture location")
    head = git("rev-parse", "HEAD").decode().strip()
    require(head == os.environ.get("GITHUB_SHA"), "unexpected proof checkout commit")
    git("merge-base", "--is-ancestor", PRODUCT_HEAD, "refs/remotes/origin/main")
    git("merge-base", "--is-ancestor", PRODUCT_HEAD, head)
    base = git("merge-base", head, "refs/remotes/origin/main").decode().strip()
    changed = git("diff", "--name-only", "--no-renames", "-z", base, head).decode().split("\0")[:-1]
    require(changed and all(path == WORKFLOW or path.startswith(FIXTURE.as_posix() + "/") for path in changed),
            f"changes outside graph proof: {changed!r}")
    return head


def command(argv, scratch, output, stderr):
    with output.open("xb") as out, stderr.open("xb") as err:
        subprocess.run(argv, cwd=scratch, stdout=out, stderr=err, check=True, timeout=420)


def write_json(path, data):
    path.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def identity(package):
    return package["name"], package["version"], package.get("source", "workspace")


def lock_packages(data):
    return {identity(package): package for package in tomllib.loads(data.decode())["package"]}


def inspect_resolution(metadata):
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    root = metadata["resolve"]["root"]
    require(packages[root]["name"] == "ledgerful", "metadata resolved a different product root")
    dependencies = [dep["pkg"] for dep in nodes[root]["deps"]
                    if packages[dep["pkg"]]["name"] == "sigstore-verify"
                    and any(item["kind"] is None for item in dep["dep_kinds"])]
    require(len(dependencies) == 1, "expected a single normal verifier dependency")
    verifier = dependencies[0]
    require(packages[verifier]["version"] == "0.18.0" and nodes[verifier]["features"] == ["aws-lc-rs"],
            "verifier version or features differ")

    seen = set()
    pending = [verifier]
    while pending:
        package = pending.pop()
        if package not in seen:
            seen.add(package)
            pending.extend(dep["pkg"] for dep in nodes[package]["deps"]
                           if any(item["kind"] in (None, "build") for item in dep["dep_kinds"]))
    names = {packages[package]["name"] for package in seen}
    require({name for name in names if name.startswith("sigstore-")} == SIGSTORE,
            f"unexpected Sigstore packages: {sorted(name for name in names if name.startswith('sigstore-'))}")
    require(not names & VERIFIER_NETWORK, f"network/signing crates in verifier closure: {sorted(names & VERIFIER_NETWORK)}")
    for package in seen:
        if packages[package]["name"] == "sigstore-trust-root":
            require(not nodes[package]["features"], "unexpected Sigstore trust-root features")
    return sorted(({
        "name": packages[package]["name"], "version": packages[package]["version"],
        "features": nodes[package]["features"], "license": packages[package].get("license"),
    } for package in seen), key=lambda package: (package["name"], package["version"]))


def inspect_graph():
    head = guard()
    work = Path(os.environ["RUNNER_TEMP"]).resolve(strict=True) / "updater-product-graph"
    evidence = work / "evidence"
    evidence.mkdir(parents=True, exist_ok=False)
    scratch = work / "product"
    git("worktree", "add", "--detach", str(scratch), PRODUCT_HEAD)
    require(git("rev-parse", "HEAD", cwd=scratch).decode().strip() == PRODUCT_HEAD, "wrong product checkout")

    lock = scratch / "Cargo.lock"
    baseline = lock.read_bytes()
    require(git("hash-object", str(lock), cwd=scratch).decode().strip() == PRODUCT_LOCK_BLOB,
            "scratch lock did not match the protected product lock")
    (evidence / "Cargo.lock.baseline").write_bytes(baseline)
    manifest = scratch / "Cargo.toml"
    original = manifest.read_bytes()
    require(original.count(b"[dependencies]\n") == 1 and b"sigstore-verify" not in original,
            "unexpected protected product dependency table")
    manifest.write_bytes(original.replace(b"[dependencies]\n", b"[dependencies]\n" + DEPENDENCY, 1))
    (evidence / "manifest.diff").write_bytes(git("diff", "--", "Cargo.toml", cwd=scratch))
    rustc = subprocess.check_output(["rustc", f"+{RUST}", "-vV"], timeout=30, text=True)
    require(rustc.startswith(f"rustc {RUST} "), f"unexpected Rust toolchain: {rustc}")
    cargo = ["cargo", f"+{RUST}"]
    write_json(evidence / "coordinates.json", {
        "proof_head": head, "product_head": PRODUCT_HEAD, "product_lock_blob": PRODUCT_LOCK_BLOB,
        "baseline_lock_sha256": hashlib.sha256(baseline).hexdigest(), "rustc": rustc,
    })

    command(cargo + ["metadata", "--format-version", "1", "--all-features"], scratch,
            evidence / "resolution.json", evidence / "resolution.stderr")
    resolved = lock.read_bytes()
    (evidence / "Cargo.lock").write_bytes(resolved)
    (evidence / "lock.diff").write_bytes(git("diff", "--", "Cargo.lock", cwd=scratch))
    before = lock_packages(baseline)
    after = lock_packages(resolved)
    new_names = {key[0] for key in after} - {key[0] for key in before}
    write_json(evidence / "lock-summary.json", {
        "resolved_lock_sha256": hashlib.sha256(resolved).hexdigest(), "distinct_new_names": sorted(new_names),
        "added": sorted(after.keys() - before.keys()), "removed": sorted(before.keys() - after.keys()),
        "retained_entries_changed": sorted(key for key in after.keys() & before.keys() if after[key] != before[key]),
    })

    for target in TARGETS:
        metadata = evidence / f"{target}.metadata.json"
        command(cargo + ["metadata", "--locked", "--format-version", "1", "--all-features",
                         "--filter-platform", target], scratch, metadata,
                evidence / f"{target}.metadata.stderr")
        closure = inspect_resolution(json.loads(metadata.read_bytes()))
        write_json(evidence / f"{target}.verifier-closure.json", closure)
        command(cargo + ["tree", "--locked", "--all-features", "-p", "ledgerful", "--target", target,
                         "--edges", "normal,build,features"], scratch,
                evidence / f"{target}.tree.txt", evidence / f"{target}.tree.stderr")

    deny_version = subprocess.check_output(cargo + ["deny", "--version"], cwd=scratch, timeout=30)
    (evidence / "cargo-deny-version.txt").write_bytes(deny_version)
    command(cargo + ["deny", "--locked", "check", "advisories", "bans", "licenses", "sources"], scratch,
            evidence / "cargo-deny.stdout", evidence / "cargo-deny.stderr")
    require(lock.read_bytes() == resolved, "a locked check changed the resolved lock")
    require(set(git("diff", "--name-only", cwd=scratch).decode().splitlines()) == {"Cargo.toml", "Cargo.lock"},
            "files outside scratch manifest and lock changed")
    write_json(evidence / "verified.json", {"graph_checks_passed": True, "product_build_run": False})


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("guard", "inspect"))
    args = parser.parse_args()
    if args.action == "guard":
        guard()
    else:
        inspect_graph()
