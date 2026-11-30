. "$PSScriptRoot/Projection.ps1"

$Repository = 'Ryan-AI-Studios/Ledgerful'
$DiagnosticRef = 'refs/heads/diagnostics/engine-rss-697-v3'
# Bound to the post-rebase reviewed tree: main d9bd8e7 plus the single
# #697 commit (4ebb4b9). The rebased #697 head is not a synthetic merge, so the
# candidate commit and the PR head are the same object.
$Main = 'd9bd8e7531cb28abdabf460cbfbfd4bc817afbf0'
$Candidate = '4ebb4b9f60cbf84bfdd4520339e323d00247bc73'
$CandidateHead = '4ebb4b9f60cbf84bfdd4520339e323d00247bc73'
$FixtureTree = '9548c3ebd4aed1d9a80c22efdc4b2e2842c98abc'
$ProbeHash = '9af65010e9421a9079982a32267b247d8b153efbe41789114a357d0da6e2bf00'
$Overlay = [ordered]@{
    'Cargo.toml' = '4e10e746a28a881889fb38bf1662ea23797fc8501dc76cbad27b72b4967c1df8'
    'src/commands/bench.rs' = 'e53bbf4d8e74c57fa210d98fc0e3709be65feb5f2bb76778ee50d1c125efc315'
    'src/commands/bench_memory_witness.rs' = 'eb23e3fe9420cdeaead04dcea8256fa078b538739dd8dd69c0ec6a7888baec21'
    'src/exec/grouped.rs' = 'd52a9a5e0c7e6952bcae296e9947f31aebe07f5f4dcf79a897fd17420864dfa8'
}

function Get-Digest([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Read-Capture([string]$Path, [int]$Limit = 1048576) {
    Require ((Get-Item -LiteralPath $Path).Length -le $Limit)
    return [IO.File]::ReadAllText($Path, [Text.UTF8Encoding]::new($false, $true))
}

function Invoke-Captured([string]$Directory, [string]$Executable, [string[]]$Arguments, [int]$MaxSeconds) {
    $remaining = [int][Math]::Floor(($Deadline - [DateTime]::UtcNow).TotalSeconds)
    if ($remaining -le 0) { throw 'diagnostic time limit reached' }
    $timeout = [Math]::Min($MaxSeconds, $remaining)
    $sequence = ++$script:Sequence
    $stdout = Join-Path $Raw "$sequence.stdout"
    $stderr = Join-Path $Raw "$sequence.stderr"
    # Start-Process joins its argument array. Inputs are literals or constructed paths.
    $quoted = foreach ($argument in $Arguments) {
        Require (!$argument.Contains('"') -and !$argument.EndsWith('\'))
        '"' + $argument + '"'
    }
    $started = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $options = @{
        FilePath=$Executable; WorkingDirectory=$Directory; ArgumentList=$quoted
        RedirectStandardOutput=$stdout; RedirectStandardError=$stderr; NoNewWindow=$true; PassThru=$true
    }
    $child = Start-Process @options
    try {
        if ($CaptureStarted) { $null = & $CaptureStarted $sequence $child.Id $stdout $stderr }
        $creation = $null
        try { $creation = [uint64]$child.StartTime.ToFileTimeUtc() } catch [Exception] {}
        $timedOut = !$child.WaitForExit(1000 * $timeout)
        if ($timedOut) {
            try { $child.Kill($true) } catch [InvalidOperationException] {}
            $null = $child.WaitForExit(5000)
        }
        $exitCode = $null
        if ($child.HasExited) { $exitCode = $child.ExitCode }
        return @{
            sequence=$sequence; processId=$child.Id; creationFiletime=$creation
            startedMs=$started; endedMs=[DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
            wallMs=$clock.ElapsedMilliseconds; timedOut=$timedOut; exitCode=$exitCode
            stdout=$stdout; stderr=$stderr
        }
    }
    finally { $child.Dispose() }
}

function Invoke-Git([string]$Directory, [string[]]$Arguments) {
    $run = Invoke-Captured $Directory 'git.exe' $Arguments 180
    Require (!$run.timedOut -and $run.exitCode -eq 0)
    return (Read-Capture $run.stdout).Trim()
}

function New-DetachedClone([string]$Source, [string]$Destination, [string]$Revision) {
    $null = Invoke-Git $Source @('clone','--no-hardlinks','--no-checkout','-c','core.autocrlf=false','-c','core.longpaths=true','--',$Source,$Destination)
    $null = Invoke-Git $Destination @('checkout','--detach',$Revision)
    Require ((Invoke-Git $Destination @('rev-parse','HEAD')) -ceq $Revision)
    Require ((Invoke-Git $Destination @('status','--porcelain','--untracked-files=all')) -ceq '')
    Require ((Invoke-Git $Destination @('rev-parse','--is-shallow-repository')) -ceq 'false')
}

function Assert-Fixture([string]$Fixture) {
    Require ((Invoke-Git $Fixture @('rev-parse','HEAD^{tree}')) -ceq $FixtureTree)
    Require ((Invoke-Git $Fixture @('rev-list','--count','HEAD')) -ceq '693')
    Require ((Invoke-Git $Fixture @('rev-list','--max-parents=0','HEAD')) -ceq $FixtureRoot)
    [string[]]$files = (Invoke-Git $Fixture @('ls-tree','-rz','--name-only','HEAD')).Split(
        [char]0, [StringSplitOptions]::RemoveEmptyEntries)
    [Array]::Sort[string]($files, [StringComparer]::Ordinal)
    $lf = [string][char]10
    $hash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData(
        [Text.Encoding]::UTF8.GetBytes(($files -join $lf) + $lf))).ToLowerInvariant()
    Require ("$($files.Count):$($hash.Substring(0,12))" -ceq $FixtureId)
}


function New-FixtureParent([string]$Directory) {
    Require (!(Test-Path -LiteralPath $Directory))
    $parent = New-Item -ItemType Directory -Path $Directory
    Require (($parent.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0)
    Require (@(Get-ChildItem -LiteralPath $parent.FullName -Force).Count -eq 0)
    return $parent.FullName
}

function Assert-ArmLayout([string]$Fixture, [string[]]$IndexedSiblings = @()) {
    $parent = Get-Item -LiteralPath ([IO.Path]::GetDirectoryName($Fixture))
    Require ($parent.PSIsContainer -and ($parent.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0)
    $children = @(Get-ChildItem -LiteralPath $parent.FullName -Force)
    $expected = @($Fixture) + $IndexedSiblings
    Require ($children.Count -eq $expected.Count)
    foreach ($child in $children) {
        Require ($child.PSIsContainer -and ($child.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0 -and
            $expected -ccontains $child.FullName)
    }
}

function Invoke-BenchCapture($Build, [string]$Fixture, [string]$Workload, [int]$Runs, [string]$ReceiptPath, [bool]$Witness) {
    $benchArgs = @('bench','--fixture',$Fixture,'--workload',$Workload,'--runs',"$Runs",'--host-class',$HostClass,'--output',$ReceiptPath,'--json')
    try {
        if ($Witness) { $env:LEDGERFUL_BENCH_RSS_WITNESS = '1' }
        return (Invoke-Captured $Build.cwd $Build.binary $benchArgs $TimeLimits.workloadSeconds)
    }
    finally { $env:LEDGERFUL_BENCH_RSS_WITNESS = $null }
}

function Get-ProjectedReceipt($Run, [string]$ReceiptPath, [string]$Workload, [string]$Revision, [int]$Runs) {
    $rawReceipt = Read-Capture $ReceiptPath
    Require ($rawReceipt.Trim() -ceq (Read-Capture $Run.stdout).Trim())
    return (Project-Receipt (Read-StrictJson $rawReceipt) $Workload $Revision $Runs)
}

function Get-ProjectedWitness($Run, [bool]$Enabled, $Receipt, [int]$Runs, [uint64]$Ceiling, $Identities) {
    try { return (Project-Witness (Read-Capture $Run.stderr 4194304) $Enabled $Run $Receipt $Runs $Ceiling $Identities) }
    catch {
        $missing = @()
        if ($Enabled) { $missing = @(1..$Runs) }
        return [ordered]@{status='incomplete'; captureUnavailable=$true; rejectedLines=$null; missingSamples=$missing
            reconcilesReceipt=$null; episodes=@()}
    }
}
