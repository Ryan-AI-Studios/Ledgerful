$ErrorActionPreference = 'Stop'

$expected = switch ($env:TARGET) {
    'x86_64-unknown-linux-gnu' { @{ OS = 'Linux'; Arch = 'X64'; Extension = 'tar.gz' } }
    'x86_64-pc-windows-msvc'   { @{ OS = 'Windows'; Arch = 'X64'; Extension = 'zip' } }
    'aarch64-apple-darwin'     { @{ OS = 'OSX'; Arch = 'Arm64'; Extension = 'tar.gz' } }
    'x86_64-apple-darwin'      { @{ OS = 'OSX'; Arch = 'X64'; Extension = 'tar.gz' } }
    default { throw 'Unexpected target' }
}
if ($env:ACTUAL_RUNNER_ARCH -cne $env:EXPECTED_RUNNER_ARCH -or
    $env:ACTUAL_RUNNER_ARCH -ne $expected.Arch -or
    [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() -ne $expected.Arch -or
    [System.Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture.ToString() -ne $expected.Arch -or
    -not [System.Runtime.InteropServices.RuntimeInformation]::IsOSPlatform([System.Runtime.InteropServices.OSPlatform]::$($expected.OS)) -or
    $env:EXTENSION -cne $expected.Extension) { throw 'Runner does not match the native target' }
if ($env:RELEASE_SHA -cnotmatch '^[0-9a-f]{40}$') { throw 'Invalid release commit' }

$work = Join-Path $env:RUNNER_TEMP 'binstall-audit'
$asset = "ledgerful-$($env:TARGET).$($env:EXTENSION)"
$archive = Join-Path $work $asset
$checksum = "$archive.sha256"
if (-not (Test-Path -LiteralPath $archive -PathType Leaf) -or -not (Test-Path -LiteralPath $checksum -PathType Leaf)) { throw 'Missing release archive or checksum' }
$sidecar = Get-Content -LiteralPath $checksum -Raw
if ($sidecar -notmatch '^\s*([a-fA-F0-9]{64})\s+') { throw 'Invalid checksum sidecar' }
$archiveHash = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
if ($archiveHash -cne $Matches[1].ToLowerInvariant()) { throw 'Release archive checksum mismatch' }

# Read only the exact regular-file member; never unpack archive paths to disk.
$binary = if ($expected.OS -eq 'Windows') { 'ledgerful.exe' } else { 'ledgerful' }
$member = if ($expected.OS -eq 'Windows') { $binary } else { "ledgerful-$($env:TARGET)/$binary" }
$reference = Join-Path $work 'reference-binary'
$found = 0
if ($expected.Extension -eq 'zip') {
    Add-Type -AssemblyName System.IO.Compression
    $zip = [System.IO.Compression.ZipFile]::OpenRead($archive)
    try {
        foreach ($entry in $zip.Entries) {
            if ($entry.FullName -cne $member) { continue }
            $found++
            $mode = ($entry.ExternalAttributes -shr 16) -band 0xF000
            if ($mode -ne 0 -and $mode -ne 0x8000) { throw 'Expected a regular zip member' }
            if ($found -ne 1) { throw 'Duplicate binary member' }
            $inputStream = $entry.Open()
            $outputStream = [System.IO.File]::Create($reference)
            try { $inputStream.CopyTo($outputStream) } finally { $outputStream.Dispose(); $inputStream.Dispose() }
        }
    } finally { $zip.Dispose() }
} else {
    $file = [System.IO.File]::OpenRead($archive)
    $gzip = [System.IO.Compression.GZipStream]::new($file, [System.IO.Compression.CompressionMode]::Decompress)
    $tar = [System.Formats.Tar.TarReader]::new($gzip)
    try {
        while ($entry = $tar.GetNextEntry()) {
            if ($entry.Name -cne $member) { continue }
            $found++
            if ($found -ne 1 -or $entry.EntryType.ToString() -notin @('RegularFile', 'V7RegularFile')) { throw 'Expected one regular tar member' }
            $outputStream = [System.IO.File]::Create($reference)
            try { $entry.DataStream.CopyTo($outputStream) } finally { $outputStream.Dispose() }
        }
    } finally { $tar.Dispose(); $gzip.Dispose(); $file.Dispose() }
}
if ($found -ne 1) { throw 'Expected exactly one binary member' }
$referenceHash = (Get-FileHash -LiteralPath $reference -Algorithm SHA256).Hash.ToLowerInvariant()

$install = Join-Path $work 'install'
New-Item -ItemType Directory -Path $install -ErrorAction Stop | Out-Null
$version = $env:RELEASE_TAG.Substring(1)
# No token is passed here: this is the public consumer path, with discovery disabled.
Remove-Item Env:GH_TOKEN, Env:GITHUB_TOKEN -ErrorAction SilentlyContinue
$installerVersion = cargo-binstall binstall -V
# The pinned install-action decides this version: change both together.
if ($LASTEXITCODE -ne 0 -or $installerVersion -cne '1.31.0') { throw "Unexpected cargo-binstall version: $installerVersion" }
cargo binstall --git 'https://github.com/Ryan-AI-Studios/Ledgerful' --rev $env:RELEASE_SHA --version "=$version" --targets $env:TARGET --disable-strategies 'quick-install,compile' --disable-telemetry --no-discover-github-token --no-confirm --install-path $install ledgerful
if ($LASTEXITCODE -ne 0) { throw 'cargo binstall failed' }
$installed = Join-Path $install $binary
if (-not (Test-Path -LiteralPath $installed -PathType Leaf)) { throw 'Installed binary missing' }
$installedHash = (Get-FileHash -LiteralPath $installed -Algorithm SHA256).Hash.ToLowerInvariant()
if ($installedHash -cne $referenceHash) { throw 'Installed binary differs from verified archive member' }
$actualVersion = & $installed --version
if ($LASTEXITCODE -ne 0 -or $actualVersion -cne "ledgerful $version ($($env:RELEASE_SHA.Substring(0, 12)))") { throw "Unexpected installed version: $actualVersion" }
$receipt = @"
### Native cargo-binstall release smoke: PASS
- Runner: ``$($env:RUNNER_LABEL)`` ($($env:ACTUAL_RUNNER_ARCH))
- Target: ``$($env:TARGET)``
- Installer version: ``$installerVersion``
- Release tag: ``$($env:RELEASE_TAG)``
- Release commit: ``$($env:RELEASE_SHA)``
- Verified archive SHA-256: ``$archiveHash``
- Installed binary SHA-256: ``$installedHash`` (matches verified archive member)
- Exact version and native launch: passed
"@
$receipt | Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY
Write-Output $receipt
