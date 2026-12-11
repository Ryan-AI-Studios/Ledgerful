"""Hosted direct-archive proof against signed release assets, with a local guard check."""

import argparse
import hashlib
import io
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request
import zipfile


ROOT = Path(__file__).resolve().parents[2]
TAG = "v0.2.21"
REPO = "https://github.com/Ryan-AI-Studios/Ledgerful"
SIGNER = f"{REPO}/.github/workflows/release.yml@refs/tags/{TAG}"
ISSUER = "https://token.actions.githubusercontent.com"
WINDOWS = os.name == "nt"

WINDOWS_WRAPPER = """
param([string]$Installer, [string]$InstallDir, [string]$Version)
$ErrorActionPreference = 'Stop'
if ($env:DIRECT_ARCHIVE_PROOF_MOCK -eq '1') {
    function Invoke-WebRequest {
        param($Uri, $OutFile, [switch]$UseBasicParsing)
        Write-Output 'synthetic download reached'
        [IO.File]::WriteAllBytes($OutFile, [byte[]]@(1, 2, 3))
    }
    function Expand-Archive { throw 'Unexpected extraction of unauthenticated bytes.' }
} elseif ($env:DIRECT_ARCHIVE_PROOF_FIXTURE) {
    function Invoke-WebRequest {
        param($Uri, $OutFile, [switch]$UseBasicParsing)
        if ($Uri.EndsWith('.bundle')) {
            [IO.File]::WriteAllBytes($OutFile, [byte[]]@(1, 2, 3))
        } else {
            [IO.File]::Copy($env:DIRECT_ARCHIVE_PROOF_FIXTURE, $OutFile)
        }
    }
}
Set-Variable -Name HOME -Scope Global -Force -Value $env:LEDGERFUL_PROOF_HOME
if ($HOME -cne $env:LEDGERFUL_PROOF_HOME) { throw 'Proof HOME is not isolated.' }
$installerArgs = @{ InstallDir = $InstallDir; NoPathUpdate = $true }
if ($Version) { $installerArgs.Version = $Version }
& $Installer @installerArgs
"""


def run(argv, work, env, expect=True):
    result = subprocess.run(
        argv, cwd=work, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        timeout=240, text=True, encoding="utf-8", errors="replace", check=False,
    )
    if (result.returncode == 0) != expect:
        raise AssertionError(f"unexpected exit {result.returncode} for {argv}: {result.stdout}")
    return result.stdout


def installer_argv(work, command, install, tag=TAG):
    if WINDOWS:
        wrapper = work / "direct-release.ps1"
        wrapper.write_text(WINDOWS_WRAPPER, encoding="utf-8")
        args = [command, "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
                "-File", wrapper, ROOT / "install/install.ps1", install]
        if tag:
            args += ["-Version", tag]
        return args
    return [command, ROOT / "install/install.sh"]


def digest(stream):
    return hashlib.file_digest(stream, "sha256").hexdigest()


def no_cosign(work, command, env):
    empty = work / "empty-path"
    empty.mkdir()
    install = work / "missing-cosign-install"
    scoped = {**env, "PATH": str(empty), "LEDGERFUL_INSTALL_DIR": str(install)}
    output = run(installer_argv(work, command, install), work, scoped, expect=False)
    if "require stable Cosign v3.1.3 or newer" not in output or "Downloading " in output or install.exists():
        raise AssertionError(f"missing verifier did not stop before installation: {output}")


def bad_cosign_versions(work, command, env):
    cases = {
        "old": ["GitVersion: v3.1.2"],
        "malformed": ["GitVersion: devel"],
        "prerelease": ["GitVersion: v4.0.0-rc.1"],
        "ambiguous": ["GitVersion: v3.1.2", "GitVersion: v4.0.0"],
    }
    for label, lines in cases.items():
        mock = work / f"version-{label}"
        mock.mkdir()
        if WINDOWS:
            script = "".join(f"@echo {line}\n" for line in lines)
            (mock / "cosign.cmd").write_text(script + "@exit /b 0\n", encoding="ascii")
        else:
            cosign = mock / "cosign"
            cosign.write_text("#!/bin/sh\n" + "".join(f"printf '%s\\n' '{line}'\n" for line in lines))
            curl = mock / "curl"
            curl.write_text("#!/bin/sh\nprintf 'synthetic download reached\\n'; exit 90\n")
            for path in (cosign, curl):
                path.chmod(0o700)
        install = work / f"install-{label}"
        scoped = {**env, "PATH": str(mock) + os.pathsep + env["PATH"],
                  "LEDGERFUL_INSTALL_DIR": str(install), "DIRECT_ARCHIVE_PROOF_MOCK": "1"}
        output = run(installer_argv(work, command, install), work, scoped, expect=False)
        if (install.exists() or "synthetic download reached" in output
                or "Downloading " in output or "require stable Cosign v3.1.3 or newer" not in output):
            raise AssertionError(f"{label} verifier reached the download path: {output}")


def rejected_archive(work, command, env, wget_only=False):
    route = "wget" if wget_only else "default"
    mocks = work / f"mocks-{route}"
    mocks.mkdir()
    install = work / f"rejected-archive-install-{route}"
    if WINDOWS:
        (mocks / "cosign.cmd").write_text(
            '@if "%1"=="version" (echo GitVersion: v3.1.3& exit /b 0)\n@exit /b 19\n',
            encoding="ascii",
        )
    else:
        programs = {
            "curl": (
                'if [ "$1" = "-fsSI" ]; then\n'
                f'  printf "HTTP/2 302\\nlocation: {REPO}/releases/tag/{TAG}\\n"; exit 0\n'
                'fi\n'
                f'case "$2" in "{REPO}/releases/download/{TAG}/"*) ;; *) exit 9 ;; esac\n'
                '[ "$3" = "-o" ] || exit 9\nprintf "synthetic" > "$4"\n'
            ),
            "tar": 'printf "Unexpected extraction of unauthenticated bytes.\\n"; exit 89\n',
            "cosign": (
                'if [ "$1" = "version" ]; then printf "GitVersion: v3.1.3+fixture\\n"; exit 0; fi\n'
                '[ "$1" = "verify-blob" ] && [ "$2" = "--bundle" ] && [ -f "$3" ] &&\n'
                f'  [ "$4" = "--certificate-identity" ] && [ "$5" = "{SIGNER}" ] &&\n'
                f'  [ "$6" = "--certificate-oidc-issuer" ] && [ "$7" = "{ISSUER}" ] &&\n'
                '  [ -f "$8" ] || exit 8\nprintf "synthetic verifier called\\n"; exit 19\n'
            ),
        }
        if wget_only:
            del programs["curl"]
            programs["wget"] = (
                'if [ "$1" = "--spider" ]; then\n'
                f'  printf " HTTP/1.1 302 Found\\n Location: {REPO}/releases/tag/{TAG}\\n" >&2; exit 8\n'
                'fi\n'
                '[ "$1" = "-q" ] && [ "$3" = "-O" ] || exit 9\n'
                f'case "$2" in "{REPO}/releases/download/{TAG}/"*) ;; *) exit 9 ;; esac\n'
                'printf "synthetic" > "$4"\n'
            )
            for name in ("awk", "grep", "mktemp", "rm", "uname"):
                (mocks / name).symlink_to(shutil.which(name))
        for name, body in programs.items():
            path = mocks / name
            path.write_text("#!/bin/sh\n" + body, encoding="ascii")
            path.chmod(0o700)
    path = str(mocks) if wget_only else str(mocks) + os.pathsep + env["PATH"]
    scoped = {**env, "PATH": path,
              "DIRECT_ARCHIVE_PROOF_MOCK": "1", "LEDGERFUL_INSTALL_DIR": str(install),
              "LEDGERFUL_VERSION": "latest"}
    output = run(installer_argv(work, command, install), work, scoped, expect=False)
    if (install.exists() or "Unexpected extraction" in output
            or "Ledgerful signature verification failed" not in output
            or (not WINDOWS and "synthetic verifier called" not in output)):
        raise AssertionError(f"installer did not halt at signature verification: {output}")


def windows_synthetic_custody(work, command, env):
    mocks = work / "accepted-mocks"
    mocks.mkdir()
    (mocks / "cosign.cmd").write_text(
        '@if "%1"=="version" echo GitVersion: v4.0.0\n@exit /b 0\n', encoding="ascii"
    )
    fixture = work / "synthetic.zip"
    # The inbox curl is only invoked with --version. It makes no request.
    fixture_exe = Path(os.environ["SystemRoot"]) / "System32/curl.exe"
    with zipfile.ZipFile(fixture, "w") as contents:
        contents.write(fixture_exe, "ledgerful.exe")
    install = work / "custody-install"
    scoped = {**env, "PATH": str(mocks) + os.pathsep + env["PATH"],
              "DIRECT_ARCHIVE_PROOF_FIXTURE": str(fixture)}
    output = run(installer_argv(work, command, install), work, scoped)
    if (install / "bin/ledgerful.exe").read_bytes() != fixture_exe.read_bytes() or "curl " not in output:
        raise AssertionError("held archive did not supply the synthetic executable")
    if not (Path(env["LEDGERFUL_PROOF_HOME"]) / ".ledgerful/default-config.toml").is_file():
        raise AssertionError("actual installer did not write config to the isolated HOME")
    if any((work / "temp").iterdir()):
        raise AssertionError("temporary archive directory survived completion")


def unix_synthetic_members(work, command, env):
    mock = work / "member-mocks"
    mock.mkdir()
    curl = mock / "curl"
    curl.write_text(
        '#!/bin/sh\ncase "$2" in *.bundle) printf bundle > "$4" ;; '
        '*) cp "$LEDGERFUL_PROOF_ARCHIVE" "$4" ;; esac\n',
        encoding="ascii",
    )
    cosign = mock / "cosign"
    cosign.write_text('#!/bin/sh\nif [ "$1" = version ]; then printf "GitVersion: v3.2.0\\n"; fi\nexit 0\n')
    for executable in (curl, cosign):
        executable.chmod(0o700)
    arch = platform.machine()
    if platform.system() == "Darwin":
        target = ("aarch64" if arch == "arm64" else "x86_64") + "-apple-darwin"
    else:
        target = "x86_64-unknown-linux-gnu"
    parent = f"ledgerful-{target}"
    member = f"{parent}/ledgerful"
    script = b"#!/bin/sh\nprintf 'generated fixture\\n'\n"
    for name, parent_type, leaf_type in [
        ("regular", tarfile.DIRTYPE, tarfile.REGTYPE),
        ("linked-parent", tarfile.SYMTYPE, tarfile.REGTYPE),
        ("linked-leaf", tarfile.DIRTYPE, tarfile.SYMTYPE),
        ("hardlink-leaf", tarfile.DIRTYPE, tarfile.LNKTYPE),
    ]:
        good = name == "regular"
        archive = work / f"members-{name}.tar.gz"
        with tarfile.open(archive, "w:gz") as contents:
            directory = tarfile.TarInfo(parent)
            directory.type, directory.linkname = parent_type, "unused" if parent_type != tarfile.DIRTYPE else ""
            contents.addfile(directory)
            leaf = tarfile.TarInfo(member)
            leaf.type = leaf_type
            if leaf_type == tarfile.REGTYPE:
                leaf.size = len(script)
                contents.addfile(leaf, io.BytesIO(script))
            else:
                leaf.linkname = "unused"
                contents.addfile(leaf)
            unrelated = tarfile.TarInfo(f"{parent}/unrelated")
            unrelated.size = 1
            contents.addfile(unrelated, io.BytesIO(b"x"))
        install = work / f"member-install-{name}"
        scope = {**env, "PATH": str(mock) + os.pathsep + env["PATH"], "LEDGERFUL_INSTALL_DIR": str(install),
                 "LEDGERFUL_PROOF_ARCHIVE": str(archive)}
        output = run(installer_argv(work, command, install), work, scope, expect=good)
        if good:
            if {file.name for file in (install / "bin").iterdir()} != {"ledgerful", "ldg"}:
                raise AssertionError("installer copied unexpected archive members")
            if (install / "bin/ledgerful").read_bytes() != script:
                raise AssertionError("intended executable bytes changed during extraction")
        elif install.exists() or "under its real directory" not in output:
            raise AssertionError(f"linked {name} reached installation: {output}")


def live_proof(work, command, env):
    target = os.environ["PROOF_TARGET"]
    expected_targets = {
        ("Windows", "amd64"): "x86_64-pc-windows-msvc",
        ("Darwin", "x86_64"): "x86_64-apple-darwin",
        ("Darwin", "arm64"): "aarch64-apple-darwin",
        ("Linux", "x86_64"): "x86_64-unknown-linux-gnu",
    }
    if expected_targets.get((platform.system(), platform.machine().lower())) != target:
        raise AssertionError(f"runner architecture differs from {target}")
    asset = f"ledgerful-{target}" + (".zip" if WINDOWS else ".tar.gz")
    url = f"{REPO}/releases/download/{TAG}/{asset}"
    archive, bundle = work / asset, work / f"{asset}.bundle"
    for source, path in ((url, archive), (url + ".bundle", bundle)):
        with urllib.request.urlopen(source, timeout=60) as response, path.open("xb") as stream:
            shutil.copyfileobj(response, stream)
    cosign = shutil.which("cosign")
    if cosign is None:
        raise AssertionError("pinned proof Cosign is absent")

    def verify(blob=archive, signature=bundle, signer=SIGNER, issuer=ISSUER, expect=True):
        return run([cosign, "verify-blob", "--bundle", signature, "--certificate-identity",
                    signer, "--certificate-oidc-issuer", issuer, blob], work, env, expect)

    verify()
    verify(signer=SIGNER.removesuffix(TAG) + "v0.2.20", expect=False)
    verify(issuer="https://example.invalid/oidc", expect=False)
    verify(signature=work / "missing.bundle", expect=False)
    tampered = work / "tampered"
    shutil.copyfile(archive, tampered)
    with tampered.open("ab") as stream:
        stream.write(b"changed after signing")
    verify(blob=tampered, expect=False)

    def check_install(expected_archive, tag=None):
        install = work / ("positive-pinned" if tag else "positive-latest")
        isolated_home = install.with_name(install.name + "-home")
        isolated_home.mkdir()
        scoped = {**env, "LEDGERFUL_INSTALL_DIR": str(install),
                  "HOME": str(isolated_home), "LEDGERFUL_PROOF_HOME": str(isolated_home)}
        if tag is None:
            scoped.pop("LEDGERFUL_VERSION", None)
        output = run(installer_argv(work, command, install, tag), work, scoped)
        home_config = isolated_home / ".ledgerful/default-config.toml"
        if not home_config.is_file():
            raise AssertionError("full installer did not seed config in isolated HOME")
        if WINDOWS:
            with zipfile.ZipFile(expected_archive) as contents, contents.open("ledgerful.exe") as stream:
                expected = digest(stream)
            installed = [install / "bin/ledgerful.exe"]
        else:
            member = f"ledgerful-{target}/ledgerful"
            with tarfile.open(expected_archive, "r:gz") as contents, contents.extractfile(member) as stream:
                expected = digest(stream)
            installed = [install / "bin/ledgerful", install / "bin/ldg"]
        for file in installed:
            with file.open("rb") as stream:
                if digest(stream) != expected:
                    raise AssertionError(f"installed bytes differ from authenticated {asset}")
        return expected, output

    expected, _ = check_install(archive, TAG)
    with urllib.request.urlopen(f"{REPO}/releases/latest", timeout=60) as latest_response:
        latest_link = latest_response.geturl()
    latest_tag = latest_link.removeprefix(f"{REPO}/releases/tag/")
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", latest_tag):
        raise AssertionError(f"latest did not resolve to an official release tag: {latest_link}")
    latest_url = f"{REPO}/releases/download/{latest_tag}/{asset}"
    latest_archive = archive
    if latest_tag != TAG:
        latest_archive = work / f"{latest_tag}-{asset}"
        latest_bundle = work / f"{latest_tag}-{asset}.bundle"
        for source, path in ((latest_url, latest_archive), (latest_url + ".bundle", latest_bundle)):
            with urllib.request.urlopen(source, timeout=60) as response, path.open("xb") as stream:
                shutil.copyfileobj(response, stream)
        verify(blob=latest_archive, signature=latest_bundle, signer=f"{REPO}/.github/workflows/release.yml@refs/tags/{latest_tag}")
    latest_binary, latest_output = check_install(latest_archive)
    if f"Downloading {latest_url}" not in latest_output:
        raise AssertionError(f"latest changed during qualification: expected {latest_tag}. {latest_output}")
    print(f"Qualified independently resolved default {latest_tag} {target}, binary SHA-256 {latest_binary}.")
    for label, file in (("archive", archive), ("bundle", bundle)):
        with file.open("rb") as stream:
            print(f"{label} SHA-256 {digest(stream)}")
    print(f"installed binary SHA-256 {expected}")
    print(f"certificate identity {SIGNER}")
    print(f"OIDC issuer {ISSUER}")
    print(f"Qualified {TAG} {target} archive, expected signer, and four verifier refusals.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--synthetic-only", action="store_true")
    args = parser.parse_args()
    command = shutil.which("powershell.exe" if WINDOWS else "sh")
    if command is None:
        raise AssertionError("native installer shell is absent")
    with tempfile.TemporaryDirectory(prefix="ledgerful-direct-proof-") as scratch:
        work = Path(scratch).resolve()
        for folder in ["home", "temp"]:
            (work / folder).mkdir()
        env = {**os.environ, "HOME": str(work / "home"), "TMPDIR": str(work / "temp"),
               "TMP": str(work / "temp"), "TEMP": str(work / "temp"),
               "LEDGERFUL_PROOF_HOME": str(work / "home"),
               "LEDGERFUL_VERSION": TAG, "LEDGERFUL_NO_PATH_UPDATE": "1",
               "LEDGERFUL_BUILD_FROM_SOURCE": "0", "LEDGERFUL_REPO": "Ryan-AI-Studios/Ledgerful"}
        env.pop("DIRECT_ARCHIVE_PROOF_MOCK", None)
        env.pop("DIRECT_ARCHIVE_PROOF_FIXTURE", None)
        no_cosign(work, command, env)
        bad_cosign_versions(work, command, env)
        rejected_archive(work, command, env)
        if WINDOWS:
            windows_synthetic_custody(work, command, env)
        else:
            rejected_archive(work, command, env, wget_only=True)
            unix_synthetic_members(work, command, env)
        if not args.synthetic_only:
            live_proof(work, command, env)


if __name__ == "__main__":
    main()
