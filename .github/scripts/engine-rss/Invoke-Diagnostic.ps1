$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
. "$PSScriptRoot/Diagnostic.Common.ps1"

$Runs = 20
$TimeLimits = [ordered]@{diagnosticSeconds=6480; buildSeconds=1500; workloadSeconds=360; budgetSeconds=60}

function Save-Packet {
    $json = ConvertTo-Json -InputObject $Packet -Depth 16 -Compress
    $copy = ConvertFrom-Json -InputObject $json -AsHashtable -Depth 16
    Require ((ConvertTo-Json -InputObject $copy -Depth 16 -Compress) -ceq $json)
    $temporary = Join-Path $Raw 'projection.json'
    [IO.File]::WriteAllText($temporary, $json)
    [IO.File]::Move($temporary, (Join-Path $Public 'diagnostic.json'), $true)
}

function Invoke-Build([string]$Label, [string]$Revision, [string]$Patch) {
    $script:Stage = "build-$Label-overlay"
    $build = Join-Path $Raw $Label
    New-DetachedClone $Source $build $Revision
    $tree = Invoke-Git $build @('rev-parse','HEAD^{tree}')
    Require ($tree -cmatch '\A[0-9a-f]{40}\z')
    $lock = Get-Digest "$build/Cargo.lock"
    $before = [ordered]@{}
    foreach ($path in $Overlay.Keys) {
        $before[$path] = $null
        if (Test-Path -LiteralPath "$build/$path") { $before[$path] = Get-Digest "$build/$path" }
    }
    $null = Invoke-Git $build @('apply','--check',$Patch)
    $null = Invoke-Git $build @('apply',$Patch)
    foreach ($path in $Overlay.Keys) { Require ((Get-Digest "$build/$path") -ceq $Overlay[$path]) }
    $script:Stage = "build-$Label-compile"
    $target = Join-Path $Raw "target-$Label"
    $compileArgs = @('+1.98.1','build','--locked','--release','--bin','ledgerful','--target',$TargetTriple,'--target-dir',$target)
    $compilation = Invoke-Captured $build 'cargo.exe' $compileArgs $TimeLimits.buildSeconds
    $record = [ordered]@{
        revision=$Revision; tree=$tree; lockSha256=$lock; preOverlaySha256=$before; postOverlaySha256=$Overlay
        wallMs=$compilation.wallMs; exitCode=$compilation.exitCode; timedOut=$compilation.timedOut; binarySha256=$null
    }
    $Packet.builds[$Label] = $record
    Save-Packet
    Require (!$compilation.timedOut -and $compilation.exitCode -eq 0)
    Require ((Get-Digest "$build/Cargo.lock") -ceq $lock)
    $binary = Join-Path $target "$TargetTriple/release/ledgerful.exe"
    $record.binarySha256 = Get-Digest $binary
    Save-Packet
    return @{binary=$binary; cwd=$build}
}

function Invoke-Arm([string]$Arm) {
    $script:Stage = 'arm-fixture'
    $label = ($Arm -split '-')[0]
    $parent = New-FixtureParent (Join-Path $Raw "$Arm-fixture-parent")
    $fixture = Join-Path $parent 'fixture'
    New-DetachedClone $fixtureSeed $fixture $Candidate
    Assert-ArmLayout $fixture
    Assert-Fixture $fixture
    $output = Join-Path $Raw "$Arm-receipts"
    $null = New-Item -ItemType Directory -Path $output
    $build = $builds[$label]
    Require ((Get-Digest $build.binary) -ceq $Packet.builds[$label].binarySha256)
    $record = [ordered]@{
        revision=$revisions[$label]; fixtureId=$FixtureId; layout='fixture-only-parent'; indexedSiblings=0
        binarySha256=$Packet.builds[$label].binarySha256; status='partial'; attributionStatus='incomplete'
        receipts=[ordered]@{}; invocations=[ordered]@{}; witness=[ordered]@{}; budget=$null
    }
    $Packet.arms[$Arm] = $record
    Save-Packet
    $receiptPaths = [System.Collections.Generic.List[string]]::new()
    foreach ($workload in $Workloads) {
        $script:Stage = 'bench-invoke'
        Assert-ArmLayout $fixture
        $enabled = $WitnessCeilings.Contains($workload)
        $receiptPath = Join-Path $output "$workload.json"
        $run = Invoke-BenchCapture $build $fixture $workload $Runs $receiptPath $enabled
        $record.invocations[$workload] = [ordered]@{
            exitCode=$run.exitCode; timedOut=$run.timedOut; wallMs=$run.wallMs; status='validating'
        }
        $receipt = $null
        try {
            if (!$run.timedOut -and $run.exitCode -eq 0) {
                $receipt = Get-ProjectedReceipt $run $receiptPath $workload $revisions[$label] $Runs
            }
        } catch { $record.invocations[$workload].status = 'receipt-validation-failed' }
        $witness = Get-ProjectedWitness $run $enabled $receipt $Runs ([uint64]$WitnessCeilings[$workload]) $identities
        if ($enabled -or $witness.status -ceq 'incomplete') { $record.witness[$workload] = $witness }
        if ($null -eq $receipt) {
            if ($run.timedOut) { $record.invocations[$workload].status = 'timed-out' }
            elseif ($run.exitCode -ne 0) { $record.invocations[$workload].status = 'child-exit' }
            Save-Packet
            continue
        }
        $record.receipts[$workload] = $receipt
        $record.invocations[$workload].status = 'complete'
        $receiptPaths.Add($receiptPath)
        Save-Packet
    }
    Assert-ArmLayout $fixture
    if ($receiptPaths.Count -ne $Workloads.Count) { return $false }
    $script:Stage = 'budget-invoke'
    $check = Invoke-Captured $build.cwd $build.binary (@('bench','--json','--check') + $receiptPaths.ToArray()) $TimeLimits.budgetSeconds
    $record.budget = [ordered]@{status='unvalidated'; exitCode=$check.exitCode; timedOut=$check.timedOut}
    Save-Packet
    $script:Stage = 'budget-validation'
    Require (!$check.timedOut)
    $record.budget = Project-Verdict (Read-StrictJson (Read-Capture $check.stdout)) $record.receipts $check.exitCode
    $unexpected = Get-ProjectedWitness $check $false $null $Runs 0 $identities
    if ($unexpected.status -ceq 'incomplete') { $record.witness['budget-check'] = $unexpected }
    foreach ($result in $record.budget.results) {
        if ($WitnessCeilings.Contains($result.workload) -and $result.peakRssBudgetBytes -ne $WitnessCeilings[$result.workload]) {
            $record.witness[$result.workload].status = 'incomplete'
            $record.witness[$result.workload].ceilingDisagreesWithVerdict = $true
        }
    }
    if (@($record.witness.Values | Where-Object status -CEQ 'incomplete').Count -eq 0) {
        $record.attributionStatus = 'complete'
    }
    $record.status = 'complete'
    Save-Packet
    return ($check.exitCode -eq 0 -and $record.attributionStatus -ceq 'complete')
}


$Stage = 'guard'
$failure = $false
$Raw = $null
$Public = $null
$Packet = $null
$env:LEDGERFUL_BENCH_RSS_WITNESS = $null
$env:LEDGERFUL_BENCH_RSS_CANARY = $null
$env:GIT_TERMINAL_PROMPT = '0'
$env:GIT_NO_REPLACE_OBJECTS = '1'
try {
    Require ($IsWindows -and $env:GITHUB_ACTIONS -ceq 'true' -and
        $env:GITHUB_REPOSITORY -ceq $Repository -and $env:GITHUB_REF -ceq $DiagnosticRef -and
        $env:GITHUB_EVENT_NAME -ceq 'push' -and $env:RUNNER_OS -ceq 'Windows' -and $env:RUNNER_ARCH -ceq 'X64' -and
        $env:GITHUB_SHA -cmatch '\A[0-9a-f]{40}\z')
    $Source = (Resolve-Path $env:GITHUB_WORKSPACE).Path
    $tempRoot = (Resolve-Path $env:RUNNER_TEMP).Path
    $Raw = Join-Path $tempRoot ("engine-rss-raw-" + [guid]::NewGuid().ToString('N'))
    $Public = Join-Path $Source 'engine-rss-public'
    Require (!(Test-Path -LiteralPath $Public))
    $null = New-Item -ItemType Directory -Path $Raw,$Public
    # Two builds and four batteries at the recorded original timings already
    # consume about 77 minutes, before toolchain, cloning, and probe overhead.
    # The extra orchestration time does not change any benchmark threshold.
    $Deadline = [DateTime]::UtcNow.AddSeconds($TimeLimits.diagnosticSeconds)
    $Sequence = 0
    $identities = @{}
    $Packet = [ordered]@{
        schemaVersion=3; collectorRevision=$env:GITHUB_SHA; status='partial'; failure=$null; fixture=[ordered]@{
            revision=$Candidate; tree=$FixtureTree; id=$FixtureId; files=1318; commits=693; root=$FixtureRoot
            verified=$false
        }
        probeSha256=$ProbeHash; hostClass=$HostClass; targetTriple=$TargetTriple
        dependencies='fresh-job-no-actions-cache'; workloads=$Workloads; runs=$Runs
        timeLimits=$TimeLimits
        plannedOrder=@('main-1','candidate-1','candidate-2','main-2')
        orderSelection='prechosen from even final hex digit of v2 tip 93e7e2931fea4c187131cd3de7e043a23bd4949a'
        layout='one fresh fixture-only parent per arm'; receiptLayout='arms.<arm>.receipts.<workload> and arms.<arm>.witness.<workload>'
        witnessCeilings=$WitnessCeilings; wrapperJobCounters='unavailable'; rowJobMembershipScope='any-job'
        historical=[ordered]@{run=46114416983; verdict='not-within-budget'; impactPeakBytes=2581704704; reviewPeakBytes=2536165376}
        runner=$null; toolchain=[ordered]@{}; builds=[ordered]@{}; arms=[ordered]@{}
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
    $fixtureSeed = Join-Path $Raw 'fixture-seed'
    New-DetachedClone $Source $fixtureSeed $Candidate
    Assert-Fixture $fixtureSeed
    $Packet.fixture.verified = $true
    Save-Packet

    $Stage = 'overlay'
    $patch = Join-Path $Raw 'probe.patch'
    $patchText = [IO.File]::ReadAllText("$PSScriptRoot/probe.patch").Replace([string][char]13 + [char]10, [string][char]10)
    [IO.File]::WriteAllText($patch, $patchText)
    Require ((Get-Digest $patch) -ceq $ProbeHash)
    $Stage = 'runner-metadata'
    $Packet.runner = Project-RunnerImage $env:ImageOS $env:ImageVersion ([Environment]::OSVersion.Version)
    Save-Packet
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
    Save-Packet
    $revisions = [ordered]@{main=$Main; candidate=$Candidate}
    $builds = @{}
    foreach ($label in $revisions.Keys) { $builds[$label] = Invoke-Build $label $revisions[$label] $patch }
    foreach ($arm in $Packet.plannedOrder) {
        if (!(Invoke-Arm $arm)) { $failure = $true }
    }

    if (@($Packet.arms.Values | Where-Object { $_.status -ceq 'complete' }).Count -eq 4) {
        $Packet.status = 'complete'
        $Packet.attributionStatus = 'complete'
        if (@($Packet.arms.Values | Where-Object attributionStatus -CEQ 'incomplete').Count -gt 0) {
            $Packet.attributionStatus = 'incomplete'
        }
    } else { $Packet.failure = 'incomplete-battery' }
    Save-Packet
}
catch {
    $failure = $true
    if ($null -ne $Packet) {
        $Packet.status = 'partial'
        $Packet.failure = $Stage
        try { Save-Packet } catch {}
    }
    [Console]::Error.WriteLine("Engine RSS diagnostic stopped ($Stage).")
}
finally {
    if ($Raw -and [IO.Path]::GetDirectoryName($Raw) -eq $tempRoot -and
        [IO.Path]::GetFileName($Raw) -cmatch '\Aengine-rss-raw-[0-9a-f]{32}\z') {
        try { Remove-Item -LiteralPath $Raw -Recurse -Force -ErrorAction Stop }
        catch {
            $failure = $true
            [Console]::Error.WriteLine('Engine RSS diagnostic temporary cleanup failed.')
        }
    }
}
if ($failure) { exit 1 }
exit 0
