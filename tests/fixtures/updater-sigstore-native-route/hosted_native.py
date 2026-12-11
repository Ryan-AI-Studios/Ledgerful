"""Run exact ignored product tests using public, signed v0.2.21 fixtures."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tarfile
import urllib.parse
import urllib.request
import zipfile


REPO = "Ryan-AI-Studios/Ledgerful"
BRANCH = "refs/heads/proof/updater-sigstore-native-route"
PRODUCT_HEAD = "afe32115aed9af02ee04990a9b30dd745c50d4bb"
PRODUCT_LOCK_SHA = "f603489129edf0775d587fdae1072820478ac45382073d7e90cf8bb196715248"
FIXTURE = Path("tests/fixtures/updater-sigstore-native-route")
WORKFLOW = ".github/workflows/updater-sigstore-native-route.yml"
RELEASE = "v0.2.21"
RUST = "1.98.1"
ARCHIVE_CAP = 80 * 1024 * 1024
BUNDLE_CAP = 64 * 1024
TARGETS = {
    "x86_64-pc-windows-msvc": ("zip", "fbf9494bf3e2b0a8fe2a407585053d160135f218401827d82cb2e89e4194987e"),
    "x86_64-unknown-linux-gnu": ("tar.gz", "94f90997651480dea484ca3f0b8d0e78dc0b068b8035778628243a5f2c8c5a4e"),
    "x86_64-apple-darwin": ("tar.gz", "182b418286d02f255dcabff57421b0d3deba8bfd6ab73915fbb5129b3e588452"),
    "aarch64-apple-darwin": ("tar.gz", "d5d58161d52cb226e19e27877e622e9d56807e9381e44ae8ec51a829097292f5"),
}
HOSTS = {"github.com", "release-assets.githubusercontent.com", "objects.githubusercontent.com"}
TESTS = {
    "signature": "commands::update::binary::release_signature::tests::verifies_published_fixture_and_rejects_changed_bytes_and_tag",
    "native-route": "commands::update::binary::tests::update_binary_release_installs_native_and_refuses_cross_target_signed_archive",
}


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def git(*args):
    return subprocess.check_output(["git", *args], timeout=30)


def digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def guard():
    require(os.environ.get("GITHUB_REPOSITORY") == REPO and os.environ.get("GITHUB_REF") == BRANCH
            and os.environ.get("GITHUB_EVENT_NAME") == "push", "unexpected proof repository, event, or branch")
    require(Path(__file__).resolve().parent == Path.cwd().resolve() / FIXTURE, "unexpected fixture location")
    head = git("rev-parse", "HEAD").decode().strip()
    require(head == os.environ.get("GITHUB_SHA"), "unexpected proof checkout head")
    git("merge-base", "--is-ancestor", PRODUCT_HEAD, head)
    paths = git("diff", "--name-only", "--no-renames", "-z", PRODUCT_HEAD, head).decode().split("\0")[:-1]
    require(paths and all(path == WORKFLOW or path.startswith(FIXTURE.as_posix() + "/") for path in paths),
            f"changes outside the native-route proof: {paths!r}")
    require(digest(Path("Cargo.lock")) == PRODUCT_LOCK_SHA, "unexpected product Cargo.lock")
    return head


def https_only(url):
    parsed = urllib.parse.urlsplit(url)
    require(parsed.scheme == "https" and parsed.hostname in HOSTS and parsed.port in (443, None)
            and parsed.username is None and parsed.password is None, "unexpected fixture download origin")


class ReleaseRedirects(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        https_only(newurl)
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def fetch(directory, name, cap):
    url = f"https://github.com/{REPO}/releases/download/{RELEASE}/{name}"
    https_only(url)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), ReleaseRedirects())
    request = urllib.request.Request(url, headers={"User-Agent": "ledgerful-native-updater-proof"})
    path = directory / name
    with opener.open(request, timeout=30) as response, path.open("xb") as output:
        https_only(response.url)
        require(response.status == 200, f"unexpected HTTP status for {name}")
        total = 0
        while chunk := response.read(min(64 * 1024, cap - total + 1)):
            total += len(chunk)
            require(total <= cap, f"fixture exceeded byte cap: {name}")
            output.write(chunk)
    return path


def pair(directory, target):
    extension, known_digest = TARGETS[target]
    name = f"ledgerful-{target}.{extension}"
    archive = fetch(directory, name, ARCHIVE_CAP)
    require(digest(archive) == known_digest, f"published archive does not match fixture: {name}")
    bundle = fetch(directory, name + ".bundle", BUNDLE_CAP)
    return archive, bundle


def payload_digest(path, target):
    if path.suffix == ".zip":
        with zipfile.ZipFile(path) as archive:
            entries = [item for item in archive.infolist() if item.filename == "ledgerful.exe"]
            require(len(entries) == 1 and not entries[0].is_dir() and 0 < entries[0].file_size <= ARCHIVE_CAP,
                    "unexpected native ZIP member")
            with archive.open(entries[0]) as member:
                return hashlib.file_digest(member, "sha256").hexdigest()
    with tarfile.open(path, "r:gz") as archive:
        expected = f"ledgerful-{target}/ledgerful"
        entries = [item for item in archive if item.name.removeprefix("./") == expected]
        require(len(entries) == 1 and entries[0].isfile() and 0 < entries[0].size <= 150 * 1024 * 1024,
                "unexpected native tar member")
        with archive.extractfile(entries[0]) as member:
            return hashlib.file_digest(member, "sha256").hexdigest()


def receipts(path, value):
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=TARGETS)
    target = parser.parse_args().target
    head = guard()
    work = Path(os.environ["RUNNER_TEMP"]).resolve(strict=True) / "updater-native-route"
    evidence = work / "evidence"
    evidence.mkdir(parents=True, exist_ok=False)
    inputs = work / "inputs"
    inputs.mkdir(exist_ok=False)
    version = subprocess.check_output(["rustc", f"+{RUST}", "-vV"], timeout=30, text=True)
    require(version.startswith(f"rustc {RUST} ") and f"host: {target}\n" in version, f"unexpected native Rust: {version}")
    native, native_bundle = pair(inputs, target)
    other_target = "x86_64-apple-darwin" if target == "x86_64-unknown-linux-gnu" else "x86_64-unknown-linux-gnu"
    alternate, alternate_bundle = pair(inputs, other_target)
    member_sha = payload_digest(native, target)
    files = {path: digest(path) for path in (native, native_bundle, alternate, alternate_bundle)}
    receipts(evidence / "inputs.json", {
        "head": head, "product_head": PRODUCT_HEAD, "product_lock_sha256": PRODUCT_LOCK_SHA,
        "release": RELEASE, "rustc": version, "target": target, "alternate_target": other_target,
        "native_payload_sha256": member_sha, "files": {p.name: h for p, h in files.items()},
        "verification_scope": "product verifier uses loopback HTTP fixtures; OS network isolation is not enforced",
    })

    credential_vars = {"GH_TOKEN", "GITHUB_TOKEN", "ACTIONS_RUNTIME_TOKEN", "ACTIONS_ID_TOKEN_REQUEST_TOKEN"}
    env = {key: value for key, value in os.environ.items() if key.upper() not in credential_vars}
    env.pop("LEDGERFUL_NO_NETWORK", None)  # The normal updater route needs its loopback mock server.
    env.update({
        "NO_PROXY": "localhost,127.0.0.1,::1",
        "CARGO_TERM_COLOR": "never",
        "LEDGERFUL_TEST_RELEASE_ARCHIVE": str(native),
        "LEDGERFUL_TEST_RELEASE_BUNDLE": str(native_bundle),
        "LEDGERFUL_TEST_RELEASE_PAYLOAD_SHA256": member_sha,
        "LEDGERFUL_TEST_ALTERNATE_RELEASE_ARCHIVE": str(alternate),
        "LEDGERFUL_TEST_ALTERNATE_RELEASE_BUNDLE": str(alternate_bundle),
    })
    for label, name in TESTS.items():
        argv = ["cargo", f"+{RUST}", "test", "--locked", "--all-features", "--lib", name,
                "--", "--ignored", "--exact", "--nocapture"]
        log = evidence / f"{label}.log"
        with log.open("xb") as output:
            result = subprocess.run(argv, stdout=output, stderr=subprocess.STDOUT, env=env,
                                    timeout=4800, check=False)
        receipts(evidence / f"{label}.command.json", {"argv": argv, "status": result.returncode})
        lines = log.read_bytes().splitlines()
        require(result.returncode == 0 and b"running 1 test" in lines
                and any(line.startswith(b"test result: ok. 1 passed; 0 failed;") for line in lines),
                f"expected exactly one passing test; see {log.name}")
    require(all(digest(path) == sha for path, sha in files.items()), "a staged fixture changed")
    require(digest(Path("Cargo.lock")) == PRODUCT_LOCK_SHA, "the locked tests changed Cargo.lock")
    receipts(evidence / "verified.json", {"target": target, "passed": list(TESTS)})


if __name__ == "__main__":
    main()
