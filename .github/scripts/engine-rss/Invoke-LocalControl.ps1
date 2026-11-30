param(
    [Parameter(Mandatory)][string]$BuildDirectory,
    [Parameter(Mandatory)][string]$Binary,
    [Parameter(Mandatory)][string]$OutputDirectory,
    [ValidateRange(1, 3)][int]$Runs = 2
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
. "$PSScriptRoot/Diagnostic.Common.ps1"

$source = (Resolve-Path "$PSScriptRoot/../../..").Path
$output = [IO.Path]::GetFullPath($OutputDirectory, (Get-Location).Path)
Require ($IsWindows -and !$env:GITHUB_ACTIONS -and
    $output.StartsWith((Join-Path $source 'output') + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) -and
    !(Test-Path -LiteralPath $output))
$build = @{cwd=(Resolve-Path $BuildDirectory).Path; binary=(Resolve-Path $Binary).Path}
foreach ($path in $build.Values) {
    Require ($path.StartsWith($source + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase))
}
$env:GIT_NO_REPLACE_OBJECTS = '1'
$env:GIT_TERMINAL_PROMPT = '0'
$env:LEDGERFUL_BENCH_RSS_WITNESS = $null
$env:LEDGERFUL_BENCH_RSS_CANARY = $null
$env:LEDGERFUL_NO_NETWORK = '1'
$raw = (New-Item -ItemType Directory -Path "$output/raw").FullName
$null = New-Item -ItemType Directory -Path "$output/receipts"
$timeLimits = @{workloadSeconds=240}
$deadline = [DateTime]::UtcNow.AddMinutes(28)
$sequence = 0
$identities = @{}
$stage = 'provenance'
$CaptureStarted = {
    param($Number, $ProcessId, $Stdout, $Stderr)
    $entry = [ordered]@{utc=[DateTime]::UtcNow.ToString('o'); stage=$stage; sequence=$Number; pid=$ProcessId
        stdout=[IO.Path]::GetFileName($Stdout); stderr=[IO.Path]::GetFileName($Stderr)}
    Add-Content -LiteralPath "$output/processes.jsonl" -Value ($entry | ConvertTo-Json -Compress)
    Write-Host "$($entry.utc) $stage PID $ProcessId capture $Number"
}
$plan = [ordered]@{
    'clean-on'=@('impact-warm','review-warm')
    'crowded-on'=@('review-warm','impact-warm')
    'clean-off'=@('review-warm','impact-warm')
}
$threshold = [ordered]@{maxP50IncreasePct=10; maxRefreshPerNonzeroTickIncreasePct=25; maxNonzeroTickChangePct=10}
$result = [ordered]@{kind='local-controls'; status='partial'; revision=$Candidate; fixtureId=$FixtureId
    probeSha256=$ProbeHash; binarySha256=(Get-Digest $build.binary); runs=$Runs
    receiptLayout='receipts/<condition>/<workload>.json'; wrapperJobCounters='unavailable'
    order=$plan; sameHostOverheadTolerance=$threshold; siblings=@(); conditions=[ordered]@{}
    paired=[ordered]@{}; failureStage=$null}

function Save-Control {
    $result | ConvertTo-Json -Depth 16 | Set-Content -LiteralPath "$output/control.tmp" -Encoding utf8NoBOM
    [IO.File]::Move("$output/control.tmp", "$output/control.json", $true)
}

function Invoke-ControlWorkload([string]$Fixture, [string]$Workload, [int]$Count, [string]$Path, [bool]$Enabled) {
    $run = Invoke-BenchCapture $build $Fixture $Workload $Count $Path $Enabled
    $record = [ordered]@{sequence=$run.sequence; pid=$run.processId; exitCode=$run.exitCode; timedOut=$run.timedOut
        wallMs=$run.wallMs; receipt=$null; witness=$null; validation='pending'}
    if ($run.exitCode -eq 0 -and !$run.timedOut) {
        try {
            $record.receipt = Get-ProjectedReceipt $run $Path $Workload $Candidate $Count
            $record.validation = 'receipt-verified'
        } catch { $record.validation = 'receipt-validation-failed' }
    } else { $record.validation = 'process-failed' }
    $record.witness = Get-ProjectedWitness $run $Enabled $record.receipt $Count ([uint64]$WitnessCeilings[$Workload]) $identities
    return $record
}

try {
    Save-Control
    Require ((Invoke-Git $build.cwd @('rev-parse','HEAD')) -ceq $Candidate)
    Require ((Get-Digest "$PSScriptRoot/probe.patch") -ceq $ProbeHash)
    foreach ($relative in $Overlay.Keys) {
        Require ((Get-Digest (Join-Path $build.cwd $relative)) -ceq $Overlay[$relative])
    }
    foreach ($condition in $plan.Keys) {
        $stage = "$condition-fixture"
        $parent = New-FixtureParent (Join-Path $output "$condition-parent")
        $fixture = Join-Path $parent 'fixture'
        New-DetachedClone $source $fixture $Candidate
        Assert-ArmLayout $fixture
        Assert-Fixture $fixture
        $receiptDir = (New-Item -ItemType Directory -Path "$output/receipts/$condition").FullName
        $siblings = @()
        if ($condition -ceq 'crowded-on') {
            foreach ($i in 1..3) {
                $stage = "crowded-on-prior-index-$i"
                $sibling = Join-Path $parent "prior-$i"
                New-DetachedClone $source $sibling $Candidate
                Assert-Fixture $sibling
                $siblings += $sibling
                Assert-ArmLayout $fixture $siblings
                $index = Invoke-ControlWorkload $sibling 'status-warm' 1 (Join-Path $receiptDir "prior-$i.json") $false
                $hasDb = Test-Path -LiteralPath "$sibling/.ledgerful/state/ledger.db" -PathType Leaf
                $hasSchema = Test-Path -LiteralPath "$sibling/.ledgerful/state/schema.json" -PathType Leaf
                $result.siblings += [ordered]@{number=$i; invocation=$index; ledgerDb=$hasDb; schema=$hasSchema}
                Save-Control
                Require ($null -ne $index.receipt -and $hasDb)
            }
        }
        $enabled = $condition -cne 'clean-off'
        $record = [ordered]@{layout=$condition; indexedSiblings=$siblings.Count; witnessEnabled=$enabled; workloads=[ordered]@{}}
        $result.conditions[$condition] = $record
        foreach ($workload in $plan[$condition]) {
            $stage = "$condition-$workload"
            Assert-ArmLayout $fixture $siblings
            Require ((Get-Digest $build.binary) -ceq $result.binarySha256)
            $record.workloads[$workload] = Invoke-ControlWorkload $fixture $workload $Runs (Join-Path $receiptDir "$workload.json") $enabled
            Save-Control
        }
        Assert-ArmLayout $fixture $siblings
    }

    $stage = 'paired-comparison'
    foreach ($workload in $plan['clean-on']) {
        $onRun = $result.conditions['clean-on'].workloads[$workload]
        $crowdRun = $result.conditions['crowded-on'].workloads[$workload]
        $offRun = $result.conditions['clean-off'].workloads[$workload]
        $comparison = [ordered]@{layoutStatus='unavailable'; overheadStatus='unavailable'}
        $result.paired[$workload] = $comparison
        $on, $crowd, $off = $onRun.receipt, $crowdRun.receipt, $offRun.receipt
        if ($null -ne $on -and $null -ne $crowd) {
            $comparison.layoutStatus = 'measured'
            $comparison.crowdedMinusCleanP50Ms = [long]$crowd.p50Ms - [long]$on.p50Ms
            $comparison.crowdedMinusCleanPeakBytes = $null
            if ($null -ne $crowd.peakRssBytes -and $null -ne $on.peakRssBytes) {
                $comparison.crowdedMinusCleanPeakBytes = [long]$crowd.peakRssBytes - [long]$on.peakRssBytes
            }
        }
        if ($onRun.witness.reconcilesReceipt -and $offRun.witness.status -ceq 'disabled' -and
            $on.rssTicks -gt 0 -and $off.rssTicks -gt 0 -and $off.p50Ms -gt 0 -and $off.samplerWallMs -gt 0) {
            $comparison.p50IncreasePct = 100 * ($on.p50Ms / $off.p50Ms - 1)
            $comparison.refreshPerNonzeroTickIncreasePct = 100 * (($on.samplerWallMs / $on.rssTicks) /
                ($off.samplerWallMs / $off.rssTicks) - 1)
            $comparison.nonzeroTickChangePct = 100 * [Math]::Abs($on.rssTicks / $off.rssTicks - 1)
            $comparison.overheadStatus = 'within-tolerance'
            if ($comparison.p50IncreasePct -gt $threshold.maxP50IncreasePct -or
                $comparison.refreshPerNonzeroTickIncreasePct -gt $threshold.maxRefreshPerNonzeroTickIncreasePct -or
                $comparison.nonzeroTickChangePct -gt $threshold.maxNonzeroTickChangePct) {
                $comparison.overheadStatus = 'outside-tolerance'
            }
        }
    }
    $allRuns = @($result.conditions.Values | ForEach-Object { $_.workloads.Values })
    $result.status = 'measured'
    if (@($allRuns | Where-Object { $null -eq $_.receipt -or $_.witness.status -ceq 'incomplete' }).Count -gt 0 -or
        @($result.paired.Values | Where-Object overheadStatus -CEQ 'unavailable').Count -gt 0) {
        $result.status = 'partial'
    }
    Save-Control
    if ($result.status -ceq 'partial') { exit 1 }
    if (@($result.paired.Values | Where-Object overheadStatus -CEQ 'outside-tolerance').Count -gt 0) { exit 2 }
}
catch {
    $result.failureStage = $stage
    Save-Control
    throw
}
