"""Hosted engine fixture. The verifier opens only staged local inputs."""

import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import urllib.parse
import urllib.request


TAG = "v0.2.21"
REPOSITORY = "Ryan-AI-Studios/Ledgerful"
BRANCH = "refs/heads/proof/updater-sigstore-021"
FIXTURE_PATH = Path("tests/fixtures/updater-trust-proof")
WORKFLOW = ".github/workflows/updater-trust-proof.yml"
SOURCE = Path(__file__).resolve().parent
RUST = "1.98.1"
ARCHIVE_CAP = 80 * 1024 * 1024
BUNDLE_CAP = 64 * 1024
ROOT_PIN = "6494e21ea73fa7ee769f85f57d5a3e6a08725eae1e38c755fc3517c9e6bc0b66"
TARGETS = {
    "x86_64-pc-windows-msvc": ("zip", "fbf9494bf3e2b0a8fe2a407585053d160135f218401827d82cb2e89e4194987e"),
    "x86_64-unknown-linux-gnu": ("tar.gz", "94f90997651480dea484ca3f0b8d0e78dc0b068b8035778628243a5f2c8c5a4e"),
    "x86_64-apple-darwin": ("tar.gz", "182b418286d02f255dcabff57421b0d3deba8bfd6ab73915fbb5129b3e588452"),
    "aarch64-apple-darwin": ("tar.gz", "d5d58161d52cb226e19e27877e622e9d56807e9381e44ae8ec51a829097292f5"),
}
DOWNLOAD_HOSTS = {"github.com", "release-assets.githubusercontent.com", "objects.githubusercontent.com"}


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def json_file(path, data):
    path.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def sha256(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def git(*args):
    return subprocess.check_output(["git", *args], timeout=30)


def guard():
    require(os.environ.get("GITHUB_EVENT_NAME") == "push" and os.environ.get("GITHUB_REF") == BRANCH,
            "only the dedicated branch push may run the proof")
    require(os.environ.get("GITHUB_REPOSITORY") == REPOSITORY, "unexpected engine repository")
    require(SOURCE == Path.cwd().resolve() / FIXTURE_PATH, "unexpected engine fixture location")
    head = git("rev-parse", "HEAD").decode().strip()
    require(head == os.environ.get("GITHUB_SHA"), "unexpected checkout head")
    base = git("merge-base", "HEAD", "refs/remotes/origin/main").decode().strip()
    paths = git("diff", "--name-only", "-z", "--no-renames", base, head).decode().split("\0")[:-1]
    fixture_prefix = FIXTURE_PATH.as_posix() + "/"
    require(paths and all(path == WORKFLOW or path.startswith(fixture_prefix) for path in paths),
            f"changes outside proof scope: {paths!r}")
    return head


def copy_crate(work):
    crate = work / "crate"
    (crate / "src").mkdir(parents=True, exist_ok=False)
    shutil.copyfile(SOURCE / "Cargo.toml", crate / "Cargo.toml")
    shutil.copyfile(SOURCE / "src/main.rs", crate / "src/main.rs")
    return crate


def rust_version():
    version = subprocess.check_output(["rustc", f"+{RUST}", "-vV"], timeout=30, text=True)
    require(version.startswith(f"rustc {RUST} "), f"unexpected Rust: {version}")
    return version


def command(argv, cwd, log):
    with log.open("wb") as output:
        subprocess.run(argv, cwd=cwd, stdout=output, stderr=subprocess.STDOUT, check=True, timeout=900)


def lock(work):
    head = guard()
    lock_dir = work / "lock"
    lock_dir.mkdir(parents=True, exist_ok=False)
    crate = copy_crate(work)
    version = rust_version()
    command(["cargo", f"+{RUST}", "generate-lockfile"], crate, lock_dir / "generate-lockfile.log")
    shutil.copyfile(crate / "Cargo.lock", lock_dir / "Cargo.lock")
    json_file(lock_dir / "lock-receipt.json", {
        "head": head, "rustc": version, "lock_sha256": sha256(lock_dir / "Cargo.lock"),
    })


def https_asset(url):
    parsed = urllib.parse.urlsplit(url)
    require(parsed.scheme == "https" and parsed.hostname in DOWNLOAD_HOSTS
            and parsed.username is None and parsed.password is None and parsed.port in (None, 443),
            "unexpected release download origin")


class ReleaseRedirects(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        https_asset(newurl)
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def fetch(directory, name, cap):
    url = f"https://github.com/{REPOSITORY}/releases/download/{TAG}/{name}"
    https_asset(url)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), ReleaseRedirects())
    request = urllib.request.Request(url, headers={"User-Agent": "ledgerful-updater-trust-proof"})
    path = directory / name
    with opener.open(request, timeout=30) as response, path.open("xb") as output:
        https_asset(response.url)
        require(response.status == 200, f"unexpected HTTP status for {name}")
        total = 0
        while chunk := response.read(min(64 * 1024, cap - total + 1)):
            total += len(chunk)
            require(total <= cap, f"asset exceeded cap: {name}")
            output.write(chunk)
    return path


def archive_name(target):
    return f"ledgerful-{target}.{TARGETS[target][0]}"


def alternate_target(target):
    return next(other for other in TARGETS if other != target)


def prepare(work, target):
    head = guard()
    evidence = work / "evidence"
    evidence.mkdir(exist_ok=False)
    crate = copy_crate(work)
    lock_dir = work / "lock"
    lock_receipt = json.loads((lock_dir / "lock-receipt.json").read_text(encoding="utf-8"))
    require(lock_receipt["head"] == head, "lockfile was generated from another commit")
    require(sha256(lock_dir / "Cargo.lock") == lock_receipt["lock_sha256"], "lockfile changed in transit")
    shutil.copyfile(lock_dir / "Cargo.lock", crate / "Cargo.lock")
    shutil.copyfile(lock_dir / "Cargo.lock", evidence / "Cargo.lock")
    shutil.copyfile(lock_dir / "lock-receipt.json", evidence / "lock-receipt.json")
    root_receipt = json.loads((SOURCE / "trust-root-receipt.json").read_text(encoding="utf-8"))
    require(root_receipt["target_hashes"]["sha256"] == ROOT_PIN
            and root_receipt["downloaded_sha256"] == ROOT_PIN
            and root_receipt["matches_proof_embedded"] is True, "unexpected authenticated root receipt")
    shutil.copyfile(SOURCE / "trust-root-receipt.json", evidence / "trust-root-receipt.json")
    version = rust_version()
    require(f"host: {target}\n" in version, f"unexpected native host: {version}")
    command(["cargo", f"+{RUST}", "build", "--locked", "--target", target,
             "--target-dir", str(work / "build")], crate, evidence / "build.log")
    require(sha256(crate / "Cargo.lock") == lock_receipt["lock_sha256"], "build changed the lockfile")

    receipts = {}
    inputs = work / "inputs"
    inputs.mkdir(exist_ok=False)
    for pair in (target, alternate_target(target)):
        name = archive_name(pair)
        archive = fetch(inputs, name, ARCHIVE_CAP)
        require(sha256(archive) == TARGETS[pair][1], f"unexpected published fixture bytes: {name}")
        bundle = fetch(inputs, name + ".bundle", BUNDLE_CAP)
        for path in (archive, bundle):
            receipts[path.name] = {"bytes": path.stat().st_size, "sha256": sha256(path)}
    json_file(evidence / "inputs.json", {
        "head": head, "tag": TAG, "target": target, "rustc": version, "files": receipts,
    })


def verify(work, target, outside_netns):
    evidence = work / "evidence"
    fixture = json.loads((evidence / "inputs.json").read_text(encoding="utf-8"))
    require(fixture["target"] == target and fixture["head"] == git("rev-parse", "HEAD").decode().strip(),
            "prepared inputs do not match this job")
    if target.endswith("-linux-gnu"):
        inside_netns = os.readlink("/proc/self/ns/net")
        interfaces = sorted(name for _, name in socket.if_nameindex())
        require(outside_netns and inside_netns != outside_netns and interfaces == ["lo"]
                and os.geteuid() != 0, "Linux proof lacks the required isolated network namespace")
        boundary = {"mode": "linux-network-namespace", "outer": outside_netns,
                    "inner": inside_netns, "interfaces": interfaces, "uid": os.geteuid()}
    else:
        require(not outside_netns, "unexpected namespace flag outside Linux")
        boundary = {"mode": "local-file-inputs", "os_network_isolation": False}
    json_file(evidence / "network-boundary.json", boundary)

    exe = "ledgerful-updater-trust-proof" + (".exe" if os.name == "nt" else "")
    binary = work / "build" / target / "debug" / exe
    json_file(evidence / "binary.json", {"sha256": sha256(binary)})
    inputs = work / "inputs"
    name = archive_name(target)
    archive = inputs / name
    bundle = inputs / (name + ".bundle")
    other_name = archive_name(alternate_target(target))
    mutations = work / "mutations"
    mutations.mkdir(exist_ok=False)

    def case(label, expected, *, selected_archive=archive, selected_bundle=bundle, tag=TAG, pin=ROOT_PIN):
        argv = [str(binary), tag, str(selected_archive), str(selected_bundle), pin]
        result = subprocess.run(argv, check=False, timeout=60, capture_output=True,
                                text=True, encoding="utf-8", errors="replace")
        json_file(evidence / (label + ".json"), {
            "argv": argv, "status": result.returncode, "stdout": result.stdout, "stderr": result.stderr,
        })
        if expected is None:
            require(result.returncode == 0 and f"archive_sha256={TARGETS[target][1]}" in result.stdout
                    and f"trusted_root_sha256={ROOT_PIN}" in result.stdout, f"positive case failed: {label}")
        else:
            require(result.returncode == 1 and result.stderr.startswith("refused: ")
                    and expected in result.stderr and not result.stdout, f"wrong refusal: {label}")

    case("genuine", None)
    tampered = mutations / name
    shutil.copyfile(archive, tampered)
    with tampered.open("r+b") as output:
        first = output.read(1)
        require(first, "empty genuine fixture")
        output.seek(0)
        output.write(bytes([first[0] ^ 1]))
    (mutations / (name + ".sha256")).write_text(f"{sha256(tampered)}  {name}\n", encoding="ascii")
    case("tampered-with-recomputed-sidecar", "Sigstore verification failed", selected_archive=tampered)
    shutil.copyfile(inputs / other_name, tampered)
    case("other-signed-target", "verified archive digest does not match", selected_archive=tampered,
         selected_bundle=inputs / (other_name + ".bundle"))
    case("wrong-tag", "only the exact v0.2.21 fixture is supported", tag="v0.2.20")
    case("wrong-root-pin", "embedded trusted root does not match", pin="0" * 64)
    case("missing-bundle", "refused: ", selected_bundle=mutations / "missing.bundle")
    malformed = mutations / "malformed.bundle"
    malformed.write_bytes(b"{")
    case("malformed-bundle", "refused: ", selected_bundle=malformed)
    oversized = mutations / "oversized.bundle"
    oversized.write_bytes(b" " * (BUNDLE_CAP + 1))
    case("oversized-bundle", "bundle exceeds 64 KiB", selected_bundle=oversized)
    altered_log = json.loads(bundle.read_bytes())
    proof = altered_log["verificationMaterial"]["tlogEntries"][0]["inclusionProof"]
    root_hash = bytearray(base64.b64decode(proof["rootHash"], validate=True))
    require(len(root_hash) == 32, "unexpected Rekor root hash length")
    root_hash[0] ^= 1
    proof["rootHash"] = base64.b64encode(root_hash).decode("ascii")
    altered = mutations / "altered-log.bundle"
    json_file(altered, altered_log)
    case("altered-transparency-root", "Sigstore verification failed", selected_bundle=altered)
    with tampered.open("r+b") as output:
        output.truncate(ARCHIVE_CAP + 1)
    case("oversized-archive", "archive exceeds 80 MiB", selected_archive=tampered)

    for filename, record in fixture["files"].items():
        require(sha256(inputs / filename) == record["sha256"], f"staged input changed: {filename}")
    json_file(evidence / "verified.json", {"tag": TAG, "target": target, "verified": True})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    subcommands = parser.add_subparsers(dest="action", required=True)
    subcommands.add_parser("guard")
    subcommands.add_parser("lock")
    subcommands.add_parser("prepare").add_argument("target", choices=TARGETS)
    verification = subcommands.add_parser("verify")
    verification.add_argument("target", choices=TARGETS)
    verification.add_argument("runner_temp", type=Path)
    verification.add_argument("outside_netns", nargs="?")
    args = parser.parse_args()
    if args.action == "guard":
        guard()
    elif args.action == "verify":
        verify(args.runner_temp.resolve(strict=True) / "updater-proof", args.target, args.outside_netns)
    else:
        work = Path(os.environ["RUNNER_TEMP"]).resolve(strict=True) / "updater-proof"
        if args.action == "lock":
            lock(work)
        else:
            prepare(work, args.target)


if __name__ == "__main__":
    main()
