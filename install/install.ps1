param(
    [string]$Repo = "Ryan-AI-Studios/Ledgerful",
    [string]$Version = "latest",
    [string]$InstallDir = "$HOME\.ledgerful",
    [switch]$NoPathUpdate,
    [switch]$BuildFromSource,
    [switch]$Daemon
)

$ErrorActionPreference = "Stop"

function Write-Step($Message) {
    Write-Host "==> $Message"
}

function Test-Command($Name) {
    $null -ne (Get-Command $Name -ErrorAction SilentlyContinue)
}

function Add-UserPath($PathToAdd) {
    $current = [Environment]::GetEnvironmentVariable("Path", "User")
    $parts = @()
    if ($current) {
        $parts = $current -split ';' | Where-Object { $_ }
    }

    if ($parts -notcontains $PathToAdd) {
        $newPath = if ($current) { "$current;$PathToAdd" } else { $PathToAdd }
        [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
        $env:Path = "$env:Path;$PathToAdd"
        Write-Step "Added $PathToAdd to the user PATH. Open a new terminal for other sessions."
    }
}

function Resolve-ReleaseTag {
    $tag = $Version
    if ($tag -ceq "latest") {
        Add-Type -AssemblyName System.Net.Http
        $handler = [System.Net.Http.HttpClientHandler]::new()
        $handler.AllowAutoRedirect = $false
        $client = [System.Net.Http.HttpClient]::new($handler)
        try {
            $releases = "https://github.com/$Repo/releases"
            $response = $client.GetAsync("$releases/latest").GetAwaiter().GetResult()
            try {
                $location = $response.Headers.Location
                $prefix = "$releases/tag/"
                if ([int]$response.StatusCode -ne 302 -or $null -eq $location -or
                    -not $location.OriginalString.StartsWith($prefix, [StringComparison]::Ordinal)) {
                    throw "Could not resolve the latest Ledgerful release. Retry or use -Version vX.Y.Z."
                }
                $tag = $location.OriginalString.Substring($prefix.Length)
            } finally {
                $response.Dispose()
            }
        } finally {
            $client.Dispose()
        }
    }
    if ($tag -cnotmatch '\Av[0-9]+\.[0-9]+\.[0-9]+(-[A-Za-z0-9.-]+)?(\+[A-Za-z0-9.-]+)?\z') {
        throw "An exact Ledgerful release tag is required. Use -Version vX.Y.Z."
    }
    return $tag
}

function Install-FromRelease {
    if ($Repo -cne "Ryan-AI-Studios/Ledgerful") {
        throw "Direct archive verification is available for Ryan-AI-Studios/Ledgerful releases."
    }
    $cosign = Get-Command cosign -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    $installedVersion = $null
    if ($cosign) {
        try {
            $versionLines = @(& $cosign.Path version | Where-Object { $_ -cmatch '^GitVersion:' })
            if ($LASTEXITCODE -eq 0 -and $versionLines.Count -eq 1 -and
                $versionLines[0] -cmatch '\AGitVersion:[ \t]+v((?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*))(?:\+[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*)?[ \t]*\z') {
                [void][Version]::TryParse($Matches[1], [ref]$installedVersion)
            }
        } catch {
            $installedVersion = $null
        }
    }
    if ($null -eq $installedVersion -or $installedVersion -lt [Version]'3.1.3') {
        throw "Direct Ledgerful archives require stable Cosign v3.1.3 or newer on PATH. Install it through a trusted package manager or follow https://docs.sigstore.dev/cosign/system_config/installation/, then rerun."
    }
    $tag = Resolve-ReleaseTag
    $asset = "ledgerful-x86_64-pc-windows-msvc.zip"
    $url = "https://github.com/$Repo/releases/download/$tag/$asset"
    $signer = "https://github.com/Ryan-AI-Studios/Ledgerful/.github/workflows/release.yml@refs/tags/$tag"
    $scratch = Join-Path ([IO.Path]::GetTempPath()) "ledgerful-$([Guid]::NewGuid())"
    if (Test-Path -LiteralPath $scratch) {
        throw "Could not allocate a new directory for verifying the Ledgerful release."
    }
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    try {
        $acl = [Security.AccessControl.DirectorySecurity]::new()
        $acl.SetAccessRuleProtection($true, $false)
        $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
            $identity.User, "FullControl", "ContainerInherit,ObjectInherit", "None", "Allow"))
    } finally {
        $identity.Dispose()
    }
    if ($PSVersionTable.PSEdition -eq "Desktop") {
        [IO.Directory]::CreateDirectory($scratch, $acl) | Out-Null
    } else {
        [IO.FileSystemAclExtensions]::CreateDirectory($acl, $scratch) | Out-Null
    }

    try {
        $archive = Join-Path $scratch $asset
        $bundle = "$archive.bundle"
        $extractDir = Join-Path $scratch "extracted"
        Write-Step "Downloading $url"
        Invoke-WebRequest -Uri $url -OutFile $archive -UseBasicParsing
        Invoke-WebRequest -Uri "$url.bundle" -OutFile $bundle -UseBasicParsing
        # Hold the ZIP against writers, replacement and deletion through expansion.
        $archiveRead = [IO.File]::Open($archive, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
        try {
            $verifyArgs = @("verify-blob", "--bundle", $bundle, "--certificate-identity", $signer,
                "--certificate-oidc-issuer", "https://token.actions.githubusercontent.com", $archive)
            & $cosign.Path @verifyArgs
            if ($LASTEXITCODE -ne 0) {
                throw "Ledgerful signature verification failed for $tag ($asset)."
            }
            Expand-Archive -LiteralPath $archive -DestinationPath $extractDir
        } finally {
            $archiveRead.Dispose()
        }

        $exe = Join-Path $extractDir "ledgerful.exe"
        if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
            throw "Verified release archive did not contain ledgerful.exe."
        }
        $binDir = Join-Path $InstallDir "bin"
        New-Item -ItemType Directory -Force -Path $binDir | Out-Null
        Copy-Item -LiteralPath $exe -Destination (Join-Path $binDir "ledgerful.exe") -Force
    } finally {
        Remove-Item -LiteralPath $scratch -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Install-FromCargo {
    Write-Output "Source build does not embed the dashboard. ledgerful web needs --spa-dir, or use a GitHub release asset."
    if (-not (Test-Command "cargo")) {
        throw "Rust cargo was not found. Install Rust from https://rustup.rs or publish a Ledgerful release asset, then rerun this installer."
    }

    $features = @()
    if ($Daemon) {
        $features = @("--features", "daemon")
    }

    if ((Test-Path "Cargo.toml") -and ((Get-Content "Cargo.toml" -Raw) -match 'name\s*=\s*"ledgerful"')) {
        Write-Step "Installing Ledgerful from the current checkout"
        cargo install --path . --locked --root $InstallDir @features
    } else {
        Write-Step "Installing Ledgerful from https://github.com/$Repo"
        cargo install ledgerful --git "https://github.com/$Repo" --branch main --locked --root $InstallDir @features
    }
}

function Install-DefaultConfig {
    $configDir = Join-Path $HOME ".ledgerful"
    $defaultConfig = Join-Path $configDir "default-config.toml"

    New-Item -ItemType Directory -Force -Path $configDir | Out-Null

    if (Test-Path $defaultConfig) {
        Write-Step "Default init config already exists at $defaultConfig"
        return
    }

    $checkoutConfig = Join-Path (Get-Location) ".ledgerful\config.toml"
    $exampleConfig = Join-Path (Get-Location) "docs\examples\config.toml"

    if (Test-Path $checkoutConfig) {
        Copy-Item -Path $checkoutConfig -Destination $defaultConfig -Force
        Write-Step "Seeded default init config from current checkout: $defaultConfig"
        return
    }

    if (Test-Path $exampleConfig) {
        Copy-Item -Path $exampleConfig -Destination $defaultConfig -Force
        Write-Step "Seeded default init config from docs example: $defaultConfig"
        return
    }

    @'
[core]
strict = false
auto_fix = false

[watch]
debounce_ms = 1000
ignore_patterns = ["target/**", ".git/**", "node_modules/**", ".ledgerful", ".ledgerful/**"]

[temporal]
max_commits = 1000
max_files_per_commit = 50
coupling_threshold = 0.75
min_shared_commits = 3
min_revisions = 5
decay_half_life = 100

[hotspots]
max_commits = 500
limit = 10

# [verify]
# default_timeout_secs = 300
# Steps to run when `ledgerful verify` is invoked without -c.
# Each step has a description, command, and optional timeout_secs (defaults to 300).
# [[verify.steps]]
# description = "Run project tests"
# command = "cargo test -j 1 -- --test-threads=1"
# timeout_secs = 300
# [[verify.steps]]
# description = "Check formatting"
# command = "cargo fmt --check"

[gemini]
# Prefer GEMINI_API_KEY in the environment or local .env.
# api_key = "..."
# Optional override for every ask mode:
# model = "gemini-3.1-pro"
fast_model = "gemini-3.1-flash-lite"
deep_model = "gemini-3.1-pro"
timeout_secs = 120
context_window = 128000
'@ | Set-Content -Path $defaultConfig -Encoding UTF8

    Write-Step "Seeded starter default init config: $defaultConfig"
}

$binDir = Join-Path $InstallDir "bin"

if ($BuildFromSource) {
    Install-FromCargo
} else {
    Install-FromRelease
}

Install-DefaultConfig

if (-not $NoPathUpdate) {
    Add-UserPath $binDir
}

Write-Step "Verifying installation"
foreach ($name in @("ledgerful.exe")) {
    $command = Join-Path $binDir $name
    if (-not (Test-Path $command)) {
        throw "Installed command was not found: $command"
    }
    & $command --version | Select-Object -First 1
}

Write-Host ""
Write-Host "Ledgerful installed. AI agents can now run: ledgerful doctor"
Write-Host "Default init config: $HOME\.ledgerful\default-config.toml"
