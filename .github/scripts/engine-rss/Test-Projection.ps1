$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/Diagnostic.Common.ps1"

function Assert-Rejected([scriptblock]$Operation) {
    try { $null = & $Operation }
    catch { return }
    throw 'invalid diagnostic input was accepted'
}
$runner = Project-RunnerImage 'win25-vs2026' '20261123.321.1' ([version]'10.0.26100.1')
Require ($runner.image -ceq 'win25-vs2026')
Assert-Rejected { Project-RunnerImage 'win25-vs2026 private' '20261123.321.1' ([version]'10.0.26100.1') }

$invocation = @{processId=421234; creationFiletime=[uint64]133444735999999000; sequence=1}
$reading = @{creation=133444736000000002L; exit=133444736005500002L; anyJob=$true
    counters=@{workingSetBytes=0; peakWorkingSetBytes=70000000; privateCommitBytes=20; peakPagefileUsageBytes=40}}
$row = @{pid=421235; parent=421234; startSec=1700000000; sampledBytes=70000000; reading=$reading}
$observation = @{tick=2; poll=2; offsetUs=510000; sampledBytes=70000000; heldOutBytes=0; heldOutRows=0; rows=@($row)}
$episode = @{sample=1; sampleMs=550; ticks=2; refreshUs=3010
    episode=@{ceiling=67108864; rootPid=421234; rootCreation=133444735999999000L; polls=2
        overCeilingTicks=1; acquisitionUs=20; firstOver=$observation; highest=$observation}
    direct=@{pid=421235; reading=$reading}}
$revision = '90a3a0a072f791495607a4e77c188b512a223092'
$rawReceipt = '{"schemaVersion":1,"kind":"workloadBench","workload":"context-warm","buildSha":"90a3a0a072f7","gitHead":"90a3a0a072f7","n":1,"samplesMs":[550],"observedMs":[550],"p50Ms":550,"p95Ms":550,"startState":"warm","fixtureId":"1318:a633a5e8055c","fixtureFiles":1318,"fixtureCommits":693,"fixtureRootCommit":"85ace228532eb523a4840c34d2ae59850b6cb6ae","childArgs":["C:\\private\\secret"],"hostClass":"ci-windows-latest","peakRssBytes":70000000,"rssTicks":2,"rssMeasuredSamples":1,"samplerWallMs":3,"setupMs":100,"warmupMs":200,"os":"windows","targetTriple":"x86_64-pc-windows-msvc","comparable":false}'
$receipt = Project-Receipt (Read-StrictJson $rawReceipt) 'context-warm' $revision 1
function Check-Witness([string]$Capture, [bool]$Enabled = $true, $Original = $receipt, [int]$Count = 1) {
    Project-Witness $Capture $Enabled $invocation $Original $Count 67108864 @{}
}
function Frame-Line($Value) { return $WitnessPrefix + ($Value | ConvertTo-Json -Depth 12 -Compress) }
$line = Frame-Line $episode
$verified = Check-Witness $line
Require ($verified.status -ceq 'complete' -and $verified.reconcilesReceipt -and $verified.episodes.Count -eq 1)
$projected = $verified.episodes[0]
Require ($projected.direct.readAfterExit -and $projected.direct.creationOffset100ns -eq 1002 -and
    $projected.direct.counters.peakWorkingSetBytes -eq 70000000 -and
    $projected.highest.rows[0].id -eq $projected.direct.id -and $projected.highest.rows[0].sampledParentId -eq $projected.rootId -and
    $projected.highest.rows[0].identity -ceq 'held-child-match' -and $projected.firstOver.tick -eq 2)
Require ((Check-Witness 'private stderr' $false).status -ceq 'disabled')
Require ((Check-Witness $line $false).status -ceq 'incomplete')
Require ((Check-Witness '').missingSamples[0] -eq 1)
foreach ($bad in @(
    ($WitnessPrefix + '{'),
    $line.Replace('"sample":1','"sample":1,"extra":1'),
    $line.Replace('"sample":1','"sample":1,"sample":1'),
    $line.Replace('"heldOutBytes":0','"heldOutBytes":1'),
    $line.Replace('"heldOutRows":0','"heldOutRows":1'),
    $line.Replace('"offsetUs":510000','"offsetUs":510000,"path":"C:\\private\\secret"'),
    $line.Replace('"rootCreation":133444735999999000','"rootCreation":133444735999999001'),
    $line.Replace('"overCeilingTicks":1','"overCeilingTicks":2'),
    ($line + [Environment]::NewLine + $line)
)) {
    $badResult = Check-Witness $bad
    Require ($badResult.status -ceq 'incomplete' -and $badResult.episodes.Count -eq 0 -and $badResult.rejectedLines -gt 0)
}
$episode.sample = 2
$quarantined = Check-Witness ($line + [Environment]::NewLine + (Frame-Line $episode).Replace('"poll":2','"poll":3')) $true $null 2
Require ($quarantined.episodes.Count -eq 1 -and $quarantined.missingSamples[0] -eq 2 -and $quarantined.rejectedLines -eq 1)
$episode.sample = 1
$row.reading = @{creation=$null; exit=$null; anyJob=$null; counters=$null}
$missingRead = Check-Witness (Frame-Line $episode)
Require ($missingRead.reconcilesReceipt -and $missingRead.status -ceq 'incomplete' -and
    $missingRead.episodes[0].highest.rows[0].readingStatus -ceq 'unreadable' -and
    $missingRead.episodes[0].highest.rows[0].identity -ceq 'unknown' -and
    $null -eq $missingRead.episodes[0].highest.rows[0].predatesDirectChild)
$row.reading = $reading.Clone()
$row.reading.creation++
$wrongPidTime = Check-Witness (Frame-Line $episode)
Require ($wrongPidTime.reconcilesReceipt -and $wrongPidTime.status -ceq 'incomplete' -and
    $wrongPidTime.episodes[0].highest.rows[0].identity -ceq 'mismatch' -and
    $null -eq $wrongPidTime.episodes[0].highest.rows[0].counters)
$badAggregate = Check-Witness $line.Replace('"refreshUs":3010','"refreshUs":2001')
Require ($badAggregate.episodes.Count -eq 1 -and !$badAggregate.reconcilesReceipt -and $badAggregate.status -ceq 'incomplete')

$episode.direct.reading = $reading
$row.reading = $reading
$first = $observation.Clone()
$first.tick = 1
$first.poll = 1
$first.offsetUs = 260000
$episode.episode.firstOver = $first
$episode.episode.overCeilingTicks = 2
$separate = Check-Witness (Frame-Line $episode)
Require ($separate.status -ceq 'complete' -and $separate.episodes[0].firstOver.tick -eq 1 -and
    $separate.episodes[0].highest.tick -eq 2)

$episode.episode.firstOver = $observation
$episode.episode.overCeilingTicks = 1
$observation.heldOutRows = 1
$observation.heldOutBytes = 1
$extra = foreach ($id in 421300..421362) {
    @{pid=$id; parent=421234; startSec=$null; sampledBytes=0
        reading=@{creation=$null; exit=$null; anyJob=$null; counters=$null}}
}
$row.sampledBytes = 69999999
$observation.rows = @($row) + @($extra)
$capped = Check-Witness (Frame-Line $episode)
Require ($capped.reconcilesReceipt -and $capped.status -ceq 'incomplete' -and
    $capped.episodes[0].highest.heldOutBytes -eq 1 -and $capped.episodes[0].highest.rows.Count -eq 64)

foreach ($bad in @($rawReceipt.Replace('"n":1','"n":"1"'), $rawReceipt.Replace('"n":1','"n":1,"unknown":1'),
    $rawReceipt.Replace('"p95Ms":550','"p95Ms":1'), $rawReceipt.Replace('"p50Ms":550','"p50Ms":1'))) {
    Assert-Rejected { Project-Receipt (Read-StrictJson $bad) 'context-warm' $revision 1 }
}
$pair = $rawReceipt.Replace('"n":1','"n":2').Replace('"samplesMs":[550]','"samplesMs":[300,550]').Replace('"observedMs":[550]','"observedMs":[550,300]')
$null = Project-Receipt (Read-StrictJson $pair) 'context-warm' $revision 2
Assert-Rejected { Project-Receipt (Read-StrictJson $pair.Replace('"p50Ms":550','"p50Ms":300')) 'context-warm' $revision 2 }

$rawVerdict = '{"schemaVersion":1,"kind":"perfBudgetCheck","results":[{"workload":"context-warm","hostClass":"ci-windows-latest","receiptPath":"C:\\private\\secret","n":1,"p50Ms":550,"p95Ms":550,"p50BudgetMs":800,"p95BudgetMs":900,"peakRssBytes":70000000,"peakRssBudgetBytes":67108864,"interactiveTargetMs":null,"targetStatus":"no-target","status":"over-budget","reason":"secret"}],"status":"not-within-budget","violations":1,"unqualified":0}'
$receipts = [ordered]@{'context-warm'=$receipt}
$verdict = Project-Verdict (Read-StrictJson $rawVerdict) $receipts 1
Require ($verdict.exitCode -eq 1 -and $verdict.status -ceq 'not-within-budget' -and $verdict.results[0].status -ceq 'over-budget')
Assert-Rejected { Project-Verdict (Read-StrictJson $rawVerdict) $receipts 0 }
Assert-Rejected { Project-Verdict (Read-StrictJson $rawVerdict.Replace('"violations":1','"violations":0')) $receipts 1 }
$public = ConvertTo-Json -InputObject @{witness=$wrongPidTime; verdict=$verdict; receipt=$receipt} -Depth 16 -Compress
Require ($public -cnotmatch 'secret|private\\|42123[456]|13344473600000000[123]|receiptPath|childArgs|rootCreation')

$layoutFixture = Join-Path (Resolve-Path "$PSScriptRoot/../../..").Path ("engine-rss-layout-" + [guid]::NewGuid().ToString('N'))
try {
    $parent = New-FixtureParent $layoutFixture
    Assert-Rejected { New-FixtureParent $layoutFixture }
    $fixture = (New-Item -ItemType Directory -Path (Join-Path $parent 'fixture')).FullName
    Assert-ArmLayout $fixture
    $sibling = (New-Item -ItemType Directory -Path (Join-Path $parent 'indexed-sibling')).FullName
    Assert-Rejected { Assert-ArmLayout $fixture }
    Assert-ArmLayout $fixture @($sibling)
    Remove-Item -LiteralPath $sibling
    $spill = (New-Item -ItemType File -Path (Join-Path $parent 'stray-file')).FullName
    Assert-Rejected { Assert-ArmLayout $fixture }
    Remove-Item -LiteralPath $spill
    Remove-Item -LiteralPath $fixture
} finally {
    foreach ($name in 'stray-file','indexed-sibling','fixture') {
        $path = Join-Path $layoutFixture $name
        if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path -Confirm:$false }
    }
    if (Test-Path -LiteralPath $layoutFixture) { Remove-Item -LiteralPath $layoutFixture -Confirm:$false }
}
Write-Output 'Engine RSS v3 projection, quarantine, receipt/verdict and layout tests passed.'
