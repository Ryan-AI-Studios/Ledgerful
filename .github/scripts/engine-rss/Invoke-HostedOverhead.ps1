$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
. "$PSScriptRoot/Diagnostic.Common.ps1"

# Hosted counterpart of the local capture-on/off calibration. It keeps the
# predeclared protocol: eight fixed blocks, 25 review-warm samples per block,
# 100 samples per mode (200 total), the three unchanged overhead limits, and a
# minimum of 150 observed off ticks. review-warm is used because the hosted impact-warm
# workload runs near 0.5 s and yields only 1.3-1.8 nonzero ticks per sample,
# which left the previous impact check at 140 off ticks (inconclusive). The
# recorded hosted review-warm steady-state observed time is ~1.19 s with a
# measured 4.000 nonzero ticks per sample in every block of the previous run
# (run 46311146687: 20 ticks in each of 8 blocks, 80 on / 80 off over 20 samples
# per mode, off ticks 80 < 150 so that run was inconclusive by design). At that
# measured rate 100 off samples yield ~400 off ticks, 2.67x the 150 minimum, so
# one tick is ~0.25 percentage points. This measures overhead only; it never
# reinterprets the historical #697 red verdict and never promotes attribution.

$OverheadRef = 'refs/heads/diagnostics/engine-rss-697-v3-overhead'
$Runs = 25
$Order = @('on','off','off','on','off','on','on','off')
$Workload = 'review-warm'
$TimeLimits = [ordered]@{buildSeconds=1500; workloadSeconds=240}
$Threshold = [ordered]@{p50=10; refreshPerTick=25; absoluteTickChange=10}
$MinimumOffTicks = 150
$MeasuredAt = [DateTime]::UtcNow

function Save-Packet {
    $json = ConvertTo-Json -InputObject $Packet -Depth 16 -Compress
    $copy = ConvertFrom-Json -InputObject $json -AsHashtable -Depth 16 -DateKind String
    Require ((ConvertTo-Json -InputObject $copy -Depth 16 -Compress) -ceq $json)
    $temporary = Join-Path $Raw 'overhead.json'
    [IO.File]::WriteAllText($temporary, $json)
    [IO.File]::Move($temporary, (Join-Path $Public 'overhead.json'), $true)
}

function Measure-Mode($Records) {
    Require ($Records.Count -eq 4)
    $samples = @($Records | ForEach-Object { $_.receipt.observedMs } | Sort-Object)
    Require ($samples.Count -eq ($Records.Count * $Runs))
    $rank = [int][Math]::Round(0.5 * ($samples.Count - 1), [MidpointRounding]::AwayFromZero)
    $sumTicks = ($Records.receipt.rssTicks | Measure-Object -Sum).Sum
    $sumRefresh = ($Records.receipt.samplerWallMs | Measure-Object -Sum).Sum
    # Zero nonzero ticks is an inconclusive result, not an execution failure.
    Require ($sumTicks -ge 0 -and $sumRefresh -ge 0 -and $samples[$rank] -gt 0)
    return [ordered]@{samples=$samples; p50=$samples[$rank]; ticks=$sumTicks; refreshMs=$sumRefresh}
}

# Integer cross-products enforce the unchanged inclusive limits.
function Test-OverheadLimits($On, $Off, $Limits) {
    $latencyOk = 100 * [decimal]$On.p50 -le (100 + $Limits.p50) * [decimal]$Off.p50
    $refreshOk = 100 * [decimal]$On.refreshMs * $Off.ticks -le
        (100 + $Limits.refreshPerTick) * [decimal]$Off.refreshMs * $On.ticks
    $tickOk = 100 * [Math]::Abs(([decimal]$On.ticks - [decimal]$Off.ticks)) -le
        $Limits.absoluteTickChange * [decimal]$Off.ticks
    return ($latencyOk -and $refreshOk -and $tickOk)
}

$Stage = 'guard'
$failure = $true
$Raw = $null
$Public = $null
$Packet = $null
$tempRoot = $null
$env:LEDGERFUL_BENCH_RSS_WITNESS = $null
$env:LEDGERFUL_BENCH_RSS_CANARY = $null
$env:GIT_TERMINAL_PROMPT = '0'
$env:GIT_NO_REPLACE_OBJECTS = '1'
try {
    Require ($IsWindows -and $env:GITHUB_ACTIONS -ceq 'true' -and
        $env:GITHUB_REPOSITORY -ceq $Repository -and $env:GITHUB_REF -ceq $OverheadRef -and
        $env:GITHUB_EVENT_NAME -ceq 'push' -and $env:RUNNER_OS -ceq 'Windows' -and
        $env:RUNNER_ARCH -ceq 'X64' -and
        $env:GITHUB_SHA -cmatch '\A[0-9a-f]{40}\z' -and
        $env:GITHUB_RUN_ATTEMPT -ceq '1' -and
        $PSVersionTable.PSVersion -ge [version]'7.5')
    $Source = (Resolve-Path $env:GITHUB_WORKSPACE).Path
    $tempRoot = (Resolve-Path $env:RUNNER_TEMP).Path
    $Raw = Join-Path $tempRoot ('engine-rss-overhead-' + [guid]::NewGuid().ToString('N'))
    $Public = Join-Path $Source 'engine-rss-overhead'
    Require (!(Test-Path -LiteralPath $Public))
    $null = New-Item -ItemType Directory -Path $Raw, $Public
    $Deadline = [DateTime]::UtcNow.AddMinutes(50)
    $Sequence = 0
    $identities = @{}
    $Packet = [ordered]@{
        schemaVersion = 1
        kind = 'hosted-review-capture-overhead'
        rationale = 'review-warm selected for hosted tick resolution: hosted impact-warm yields ~1.3-1.8 nonzero ticks/sample and left the prior check at 140 off ticks (inconclusive). The predecessor run 46311146687 measured 4.000 nonzero ticks per sample in every block (20 ticks in each of 8 blocks; 80 off ticks from 20 off samples), so 100 off samples yield ~400 off ticks against the unchanged 150 minimum and one tick is ~0.25 percentage points. Sample count was raised from 5 to 25 per block before this run; no tolerance, budget or threshold changed.'
        collectorRevision = $env:GITHUB_SHA
        runId = $env:GITHUB_RUN_ID
        runAttempt = $env:GITHUB_RUN_ATTEMPT
        status = 'partial'
        failure = $null
        scope = 'measurement overhead only; not an attribution or historical-verdict claim'
        measuredAtUtc = $MeasuredAt.ToString('o')
        main = $Main
        candidate = $Candidate
        candidateHead = $CandidateHead
        fixture = [ordered]@{revision=$Candidate; tree=$FixtureTree; id=$FixtureId; root=$FixtureRoot; verified=$false}
        probeSha256 = $ProbeHash
        hostClass = $HostClass
        targetTriple = $TargetTriple
        runsPerBlock = $Runs
        order = $Order
        workloads = @($Workload)
        minimumOffTicks = $MinimumOffTicks
        threshold = $Threshold
        timeLimits = $TimeLimits
        runner = $null
        toolchain = [ordered]@{}
        build = $null
        blocks = @()
        comparisons = [ordered]@{}
    }
    Save-Packet

    $Stage = 'provenance'
    Require ((Invoke-Git $Source @('rev-parse','--is-shallow-repository')) -ceq 'false')
    Require ((Invoke-Git $Source @('rev-parse','HEAD')) -ceq $env:GITHUB_SHA)
    Require ((Invoke-Git $Source @('show','-s','--format=%P','HEAD')) -ceq $Candidate)
    # The rebased #697 tree is a single commit on main rather than a synthetic
    # merge, so the candidate has exactly one parent. Pinning that parent to
    # $Main, the candidate tree to $FixtureTree, and the control tree apart from
    # $FixtureTree preserves the guarantee the old two-parent assertion gave and
    # additionally pins the measured tree content by hash.
    Require ((Invoke-Git $Source @('show','-s','--format=%P',$Candidate)) -ceq $Main)
    Require ((Invoke-Git $Source @('rev-parse',"$CandidateHead^{commit}")) -ceq $Candidate)
    Require ((Invoke-Git $Source @('rev-parse',"$Candidate^{tree}")) -ceq $FixtureTree)
    Require ((Invoke-Git $Source @('rev-parse',"$Main^{tree}")) -cne $FixtureTree)
    $Packet.runner = Project-RunnerImage $env:ImageOS $env:ImageVersion ([Environment]::OSVersion.Version)

    $Stage = 'overlay'
    $patch = Join-Path $Raw 'probe.patch'
    $patchText = [IO.File]::ReadAllText("$PSScriptRoot/probe.patch").Replace(
        [string][char]13 + [char]10, [string][char]10)
    [IO.File]::WriteAllText($patch, $patchText)
    Require ((Get-Digest $patch) -ceq $ProbeHash)

    $Stage = 'rust-install'
    $env:CARGO_HOME = Join-Path $Raw 'cargo'
    $install = Invoke-Captured $Raw 'rustup.exe' @('toolchain','install','1.98.1','--profile','minimal') 360
    $Packet.toolchain.install = [ordered]@{exitCode=$install.exitCode; timedOut=$install.timedOut; wallMs=$install.wallMs}
    Save-Packet
    Require (!$install.timedOut -and $install.exitCode -eq 0)

    $Stage = 'toolchain-version'
    foreach ($tool in 'rustc','cargo') {
        $version = Invoke-Captured $Raw "$tool.exe" @('+1.98.1','--version') 30
        Require (!$version.timedOut -and $version.exitCode -eq 0 -and
            (Read-Capture $version.stdout) -cmatch "\A$tool (1\.98\.1) \(([0-9a-f]{9,40}) ([0-9-]{10})\)\s*\z")
        $Packet.toolchain[$tool] = [ordered]@{version=$Matches[1]; commit=$Matches[2]; date=$Matches[3]}
    }

    $Stage = 'build-candidate'
    $buildDir = Join-Path $Raw 'candidate'
    New-DetachedClone $Source $buildDir $Candidate
    $tree = Invoke-Git $buildDir @('rev-parse','HEAD^{tree}')
    $lock = Get-Digest "$buildDir/Cargo.lock"
    $before = [ordered]@{}
    foreach ($relative in $Overlay.Keys) {
        $before[$relative] = $null
        if (Test-Path -LiteralPath "$buildDir/$relative") { $before[$relative] = Get-Digest "$buildDir/$relative" }
    }
    $null = Invoke-Git $buildDir @('apply','--check',$patch)
    $null = Invoke-Git $buildDir @('apply',$patch)
    foreach ($relative in $Overlay.Keys) { Require ((Get-Digest "$buildDir/$relative") -ceq $Overlay[$relative]) }
    $target = Join-Path $Raw 'target'
    $compile = Invoke-Captured $buildDir 'cargo.exe' @(
        '+1.98.1','build','--locked','--release','--bin','ledgerful','--target',$TargetTriple,'--target-dir',$target
    ) $TimeLimits.buildSeconds
    $binary = Join-Path $target "$TargetTriple/release/ledgerful.exe"
    $Packet.build = [ordered]@{
        revision=$Candidate; tree=$tree; lockSha256=$lock; preOverlaySha256=$before
        postOverlaySha256=$Overlay; wallMs=$compile.wallMs; exitCode=$compile.exitCode
        timedOut=$compile.timedOut; binarySha256=$null
    }
    Save-Packet
    Require (!$compile.timedOut -and $compile.exitCode -eq 0)
    Require ((Get-Digest "$buildDir/Cargo.lock") -ceq $lock)
    $Packet.build.binarySha256 = Get-Digest $binary
    Save-Packet
    $build = @{cwd=$buildDir; binary=$binary}

    $Stage = 'version'
    $version = Invoke-Captured $buildDir $binary @('--version') 20
    Require ($version.exitCode -eq 0 -and
        (Read-Capture $version.stdout).Contains($Candidate.Substring(0,12)))

    for ($n = 1; $n -le $Order.Count; $n++) {
        $mode = $Order[$n-1]
        $enabled = $mode -ceq 'on'
        $Stage = "block-$n-fixture"
        $Packet.fixture.verified = $false
        $parent = New-FixtureParent (Join-Path $Raw "block-$n")
        $fixture = Join-Path $parent 'fixture'
        New-DetachedClone $Source $fixture $Candidate
        Assert-ArmLayout $fixture
        Assert-Fixture $fixture
        $Packet.fixture.verified = $true
        $Stage = "block-$n-measure"
        Require ((Get-Digest $binary) -ceq $Packet.build.binarySha256)
        $receiptPath = Join-Path $Raw "receipt-$n-$mode.json"
        $run = Invoke-BenchCapture $build $fixture $Workload $Runs $receiptPath $enabled
        $record = [ordered]@{
            number = $n; mode = $mode; exitCode = $run.exitCode; timedOut = $run.timedOut
            sequence = $run.sequence; wallMs = $run.wallMs; receipt = $null; witness = $null
        }
        $Packet.blocks += @($record)
        Save-Packet
        Require (!$run.timedOut -and $run.exitCode -eq 0)
        $receipt = Get-ProjectedReceipt $run $receiptPath $Workload $Candidate $Runs
        $witness = Get-ProjectedWitness $run $enabled $receipt $Runs ([uint64]$WitnessCeilings[$Workload]) $identities
        $record.receipt = $receipt
        $record.witness = $witness
        Save-Packet
        if ($enabled) { Require ($witness.reconcilesReceipt -eq $true) }
        else { Require ($witness.status -ceq 'disabled') }
        Assert-ArmLayout $fixture
    }

    $Stage = 'comparison'
    $on = Measure-Mode @($Packet.blocks | Where-Object mode -CEQ 'on' | ForEach-Object { $_ })
    $off = Measure-Mode @($Packet.blocks | Where-Object mode -CEQ 'off' | ForEach-Object { $_ })
    $onTicks = [decimal]$on.ticks
    $offTicks = [decimal]$off.ticks
    $tickResolution = ($onTicks -gt 0 -and $offTicks -gt 0)
    $refreshResolvable = ($tickResolution -and $off.refreshMs -gt 0)
    $p50 = 100 * ($on.p50 / $off.p50 - 1)
    $refresh = $null
    $ticks = $null
    if ($tickResolution) {
        $ticks = [double](100 * [Math]::Abs($onTicks / $offTicks - 1))
    }
    if ($refreshResolvable) {
        $refresh = [double](100 * (($on.refreshMs / $onTicks) / ($off.refreshMs / $offTicks) - 1))
    }
    $sufficient = $tickResolution -and $refreshResolvable -and ($offTicks -ge $MinimumOffTicks)
    $within = $false
    if ($sufficient) { $within = Test-OverheadLimits $on $off $Threshold }
    $Packet.comparisons[$Workload] = [ordered]@{
        on = $on; off = $off; p50IncreasePct = $p50
        refreshPerNonzeroTickIncreasePct = $refresh
        absoluteTickChangePct = $ticks
        singleTickPercentagePoints = $(if ($offTicks -gt 0) { [double](100 / $offTicks) } else { $null })
        sufficientTickResolution = $sufficient
        withinTolerance = $within
    }
    if (-not $sufficient) { $Packet.status = 'inconclusive' }
    elseif (-not $within) { $Packet.status = 'overhead-miss' }
    else { $Packet.status = 'complete' }
    $Packet.failure = $null
    Save-Packet
    $failure = $false
    if (-not $sufficient) { exit 3 }
    if (-not $within) { exit 2 }
    exit 0
}
catch {
    $failure = $true
    if ($null -ne $Packet) {
        $Packet.status = 'partial'
        $Packet.failure = $Stage
        try { Save-Packet } catch {}
    }
    [Console]::Error.WriteLine("Engine RSS overhead check stopped ($Stage).")
}
finally {
    if ($Raw -and $tempRoot -and
        [IO.Path]::GetDirectoryName($Raw) -eq $tempRoot -and
        [IO.Path]::GetFileName($Raw) -cmatch '\Aengine-rss-overhead-[0-9a-f]{32}\z') {
        try { Remove-Item -LiteralPath $Raw -Recurse -Force -ErrorAction Stop }
        catch {
            $failure = $true
            [Console]::Error.WriteLine('Engine RSS overhead temporary cleanup failed.')
        }
    }
}
if ($failure) { exit 1 }
exit 0
