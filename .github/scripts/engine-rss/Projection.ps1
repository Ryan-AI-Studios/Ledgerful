$Workloads = @('status-warm','search-warm','context-warm','doctor-warm','hotspots-warm','impact-warm','review-warm')
$FixtureId = '1318:a633a5e8055c'
$FixtureRoot = '85ace228532eb523a4840c34d2ae59850b6cb6ae'
$HostClass = 'ci-windows-latest'
$TargetTriple = 'x86_64-pc-windows-msvc'

function Require($Condition) {
    if (!$Condition) { throw 'diagnostic validation failed' }
}

function Read-JsonNode($Node) {
    switch ($Node.ValueKind.ToString()) {
        Object {
            $map = [System.Collections.Generic.Dictionary[string,object]]::new([StringComparer]::Ordinal)
            foreach ($property in $Node.EnumerateObject()) {
                Require (!$map.ContainsKey($property.Name))
                $map.Add($property.Name, (Read-JsonNode $property.Value))
            }
            return ,$map
        }
        Array {
            $items = [System.Collections.Generic.List[object]]::new()
            foreach ($item in $Node.EnumerateArray()) { $items.Add((Read-JsonNode $item)) }
            return ,($items.ToArray())
        }
        Number { return $Node.GetUInt64() }
        String { return $Node.GetString() }
        True { return $true }
        False { return $false }
        Null { return $null }
        default { throw 'unsupported JSON value' }
    }
}

function Read-StrictJson([string]$Json) {
    Require ($Json.Length -le 1048576)
    $document = [System.Text.Json.JsonDocument]::Parse($Json, [System.Text.Json.JsonDocumentOptions]@{MaxDepth=12})
    try { return ,(Read-JsonNode $document.RootElement) }
    finally { $document.Dispose() }
}

function Require-Keys($Object, [string]$Keys) {
    $names = $Keys.Split(' ')
    Require ($Object -is [System.Collections.Generic.Dictionary[string,object]] -and $Object.Count -eq $names.Count)
    foreach ($name in $names) { Require ($Object.ContainsKey($name)) }
}

function Read-UInt($Value, [uint64]$Min = 0, [uint64]$Max = [uint64]::MaxValue) {
    Require ($Value -is [uint64] -and $Value -ge $Min -and $Value -le $Max)
    return $Value
}

function Read-OptionalUInt($Value) {
    if ($null -ne $Value) { return (Read-UInt $Value) }
}

function Read-Enum($Value, [string[]]$Allowed) {
    Require ($Value -is [string] -and $Allowed -ccontains $Value)
    return $Value
}

function Project-RunnerImage([string]$Image, [string]$Version, [version]$OsVersion) {
    $imageName = Read-Enum $Image @('win22','win25','win25-vs2026')
    Require ($Version -cmatch '\A[0-9]{4,8}(?:\.[0-9]{1,8}){1,4}\z' -and $null -ne $OsVersion)
    return [ordered]@{
        image=$imageName; imageVersion=$Version
        osVersion=@($OsVersion.Major,$OsVersion.Minor,$OsVersion.Build,$OsVersion.Revision)
    }
}

function Project-Receipt($Raw, [string]$Workload, [string]$Revision, [int]$Runs) {
    Require-Keys $Raw 'schemaVersion kind workload buildSha gitHead n samplesMs observedMs p50Ms p95Ms startState fixtureId fixtureFiles fixtureCommits fixtureRootCommit childArgs hostClass peakRssBytes rssTicks rssMeasuredSamples samplerWallMs setupMs warmupMs os targetTriple comparable'
    $null = Read-UInt $Raw.schemaVersion 1 1
    $null = Read-Enum $Raw.kind 'workloadBench'
    $null = Read-Enum $Raw.workload $Workload
    $null = Read-Enum $Raw.buildSha $Revision.Substring(0,12)
    $null = Read-Enum $Raw.gitHead $Revision.Substring(0,12)
    $null = Read-Enum $Raw.startState 'warm'
    $null = Read-Enum $Raw.fixtureId $FixtureId
    $null = Read-UInt $Raw.fixtureFiles 1318 1318
    $null = Read-UInt $Raw.fixtureCommits 693 693
    $null = Read-Enum $Raw.fixtureRootCommit $FixtureRoot
    $null = Read-Enum $Raw.hostClass $HostClass
    $null = Read-Enum $Raw.os 'windows'
    $null = Read-Enum $Raw.targetTriple $TargetTriple
    $null = Read-UInt $Raw.n $Runs $Runs
    Require ($Raw.comparable -is [bool] -and $Raw.comparable -eq ($Runs -ge 3))
    Require ($Raw.childArgs -is [array] -and $Raw.childArgs.Count -le 32)
    foreach ($arg in $Raw.childArgs) { Require ($arg -is [string] -and $arg.Length -le 256) }
    foreach ($series in 'samplesMs','observedMs') {
        Require ($Raw[$series] -is [array] -and $Raw[$series].Count -eq $Runs)
        foreach ($item in $Raw[$series]) { $null = Read-UInt $item 0 180000 }
    }
    Require (($Raw.samplesMs -join ',') -ceq (($Raw.observedMs | Sort-Object) -join ','))
    # Rust percentile_sorted rounds nonnegative ranks away from zero.
    $rank50 = [int][Math]::Round(0.50 * ($Runs - 1), [MidpointRounding]::AwayFromZero)
    $rank95 = [int][Math]::Round(0.95 * ($Runs - 1), [MidpointRounding]::AwayFromZero)
    $p50 = Read-UInt $Raw.p50Ms 0 180000
    $p95 = Read-UInt $Raw.p95Ms 0 180000
    Require ($p50 -eq $Raw.samplesMs[$rank50] -and $p95 -eq $Raw.samplesMs[$rank95])
    $peak = Read-OptionalUInt $Raw.peakRssBytes
    $ticks = Read-UInt $Raw.rssTicks 0 ($Runs * 1000)
    $measured = Read-UInt $Raw.rssMeasuredSamples 0 $Runs
    Require ($ticks -ge $measured -and ($ticks -eq 0) -eq ($measured -eq 0) -and
        ($null -eq $peak) -eq ($measured -eq 0) -and ($null -eq $peak -or $peak -gt 0))
    return [ordered]@{
        workload = $Workload; n = $Runs; observedMs = $Raw.observedMs
        p50Ms = $p50
        p95Ms = $p95
        peakRssBytes = $peak; rssTicks = $ticks; rssMeasuredSamples = $measured
        samplerWallMs = Read-UInt $Raw.samplerWallMs 0 ($Runs * 180000)
        setupMs = Read-UInt $Raw.setupMs 0 180000
        warmupMs = Read-UInt $Raw.warmupMs 0 180000
    }
}

$WitnessCeilings = [ordered]@{
    'context-warm'=67108864; 'impact-warm'=67108864; 'review-warm'=218103808
}
$WitnessPrefix = 'LEDGERFUL_RSS_WITNESS_V3 '
$FiletimeEpoch = [uint64]116444736000000000
$FiletimeSecond = [uint64]10000000

function Read-ProcessReading($Raw) {
    Require-Keys $Raw 'creation exit anyJob counters'
    $creation = Read-OptionalUInt $Raw.creation
    $exit = Read-OptionalUInt $Raw.exit
    Require ($null -eq $creation -or ($creation -ge $FiletimeEpoch -and $creation -le [long]::MaxValue))
    Require ($null -eq $exit -or ($null -ne $creation -and $exit -ge $creation))
    Require ($null -eq $Raw.anyJob -or $Raw.anyJob -is [bool])
    $counters = $null
    if ($null -ne $Raw.counters) {
        Require-Keys $Raw.counters 'workingSetBytes peakWorkingSetBytes privateCommitBytes peakPagefileUsageBytes'
        $counters = [ordered]@{}
        foreach ($name in 'workingSetBytes','peakWorkingSetBytes','privateCommitBytes','peakPagefileUsageBytes') {
            $counters[$name] = Read-UInt $Raw.counters[$name]
        }
    }
    $status = 'partial'
    if ($null -eq $creation -and $null -eq $Raw.anyJob -and $null -eq $counters) { $status = 'unreadable' }
    if ($null -ne $creation -and $null -ne $Raw.anyJob -and $null -ne $counters) { $status = 'complete' }
    return @{creation=$creation; exit=$exit; anyJob=$Raw.anyJob; counters=$counters; status=$status}
}

function Get-ProcessIdToken($Identities, [uint64]$PidValue, $Creation) {
    # Publication aliases the PID + full creation FILETIME. Unknown identities
    # have an episode-local key, never a cross-invocation alias.
    $key = "$PidValue/$Creation"
    if (!$Identities.ContainsKey($key)) { $Identities[$key] = 1 + $Identities.Count }
    return $Identities[$key]
}

function Project-Observation($Raw, $Polls, $Ticks, $Scope, $RootPid, $RootId, $RootCreation, $DirectPid, $Direct, $Identities) {
    Require-Keys $Raw 'tick poll offsetUs sampledBytes heldOutBytes heldOutRows rows'
    $tick = Read-UInt $Raw.tick 1 $Ticks
    $poll = Read-UInt $Raw.poll $tick $Polls
    $offset = Read-UInt $Raw.offsetUs 0 180000000
    $total = Read-UInt $Raw.sampledBytes 1
    $heldBytes = Read-UInt $Raw.heldOutBytes 0 $total
    $heldRows = Read-UInt $Raw.heldOutRows 0 ([uint32]::MaxValue)
    Require ($Raw.rows -is [array] -and $Raw.rows.Count -ge 1 -and $Raw.rows.Count -le 64)
    Require (($heldRows -gt 0 -or $heldBytes -eq 0) -and ($heldRows -eq 0 -or $Raw.rows.Count -eq 64))
    $rows = [ordered]@{}
    [decimal]$sum = $heldBytes
    foreach ($row in $Raw.rows) {
        Require-Keys $row 'pid parent startSec sampledBytes reading'
        $pidValue = Read-UInt $row.pid 1 ([uint32]::MaxValue)
        $parent = Read-UInt $row.parent 1 ([uint32]::MaxValue)
        Require ($pidValue -ne $RootPid -and $pidValue -ne $parent -and !$rows.Contains("$pidValue"))
        $bytes = Read-UInt $row.sampledBytes 0 $total
        $sum += $bytes
        $start = Read-OptionalUInt $row.startSec
        if ($null -ne $start) { Require ($start -gt 0 -and $start -le 10000000000) }
        $reading = Read-ProcessReading $row.reading
        $identity = 'unknown'
        if ($null -ne $start -and $null -ne $reading.creation) {
            $nativeSecond = [decimal]::Floor(([decimal]$reading.creation - $FiletimeEpoch) / $FiletimeSecond)
            if ($nativeSecond -eq $start) { $identity = 'second-consistent' }
            else { $identity = 'mismatch' }
        }
        if ($pidValue -eq $DirectPid -and $null -ne $Direct.creation -and $null -ne $reading.creation) {
            if ($reading.creation -ne $Direct.creation) { $identity = 'mismatch' }
            elseif ($identity -ceq 'second-consistent') { $identity = 'held-child-match' }
        }
        $joined = $identity -in 'held-child-match','second-consistent'
        $creation = $null
        if ($joined) { $creation = $reading.creation }
        $id = Get-ProcessIdToken $Identities $pidValue ($creation ?? $Scope)
        $rows["$pidValue"] = @{
            pidValue=$pidValue; parent=$parent; start=$start; id=$id; creation=$creation
            sampledBytes=$bytes; reading=$reading; identity=$identity; joined=$joined
        }
    }
    Require ($sum -eq [decimal]$total)
    $incomplete = $heldRows -gt 0
    $projected = foreach ($row in $rows.Values) {
        $parent = $rows["$($row.parent)"]
        $parentId = Get-ProcessIdToken $Identities $row.parent $Scope
        $parentCreation = $null
        if ($row.parent -eq $RootPid) {
            $parentId = $RootId
            $parentCreation = $RootCreation
        } elseif ($null -ne $parent) {
            $parentId = $parent.id
            $parentCreation = $parent.creation
        }
        $relation = 'unknown'
        if ($null -ne $parentCreation -and $null -ne $row.creation) {
            if ($row.creation -lt $parentCreation) { $relation = 'parent-younger' }
            elseif ($row.parent -eq $RootPid -and $row.identity -ceq 'held-child-match') { $relation = 'direct-child' }
            else { $relation = 'creation-order-consistent' }
        }
        $predates = $null
        if ($null -ne $Direct.creation) {
            if ($null -ne $row.creation) { $predates = $row.creation -lt $Direct.creation }
            elseif ($null -ne $row.start) {
                $childSecond = [decimal]::Floor(([decimal]$Direct.creation - $FiletimeEpoch) / $FiletimeSecond)
                if ($row.start -ne $childSecond) { $predates = $row.start -lt $childSecond }
            }
        }
        $sameProcess = $row.joined
        if (!$sameProcess -or $row.reading.status -cne 'complete' -or $relation -ceq 'unknown') { $incomplete = $true }
        $counters = $null
        $anyJob = $null
        if ($sameProcess) {
            $counters = $row.reading.counters
            $anyJob = $row.reading.anyJob
        }
        $creationOffset = $null
        if ($sameProcess -and $null -ne $RootCreation) {
            $creationOffset = [long]$row.creation - [long]$RootCreation
        }
        [ordered]@{
            id=$row.id; creationOffset100ns=$creationOffset; sampledParentId=$parentId; parentRelation=$relation
            identity=$row.identity; predatesDirectChild=$predates
            sampledBytes=$row.sampledBytes; readingStatus=$row.reading.status
            counters=$counters; anyJob=$anyJob
        }
    }
    return [ordered]@{
        tick=$tick; poll=$poll; offsetUs=$offset; sampledBytes=$total
        heldOutBytes=$heldBytes; heldOutRows=$heldRows
        incomplete=$incomplete; rows=@($projected)
    }
}

function Project-Episode($Raw, $Invocation, $Receipt, [int]$Runs, [uint64]$Ceiling, $Identities) {
    Require-Keys $Raw 'sample sampleMs ticks refreshUs episode direct'
    $sample = Read-UInt $Raw.sample 1 $Runs
    $sampleMs = Read-UInt $Raw.sampleMs 0 180000
    if ($null -ne $Receipt) { Require ($sampleMs -eq $Receipt.observedMs[$sample - 1]) }
    $ticks = Read-UInt $Raw.ticks 0 1000
    $refresh = Read-UInt $Raw.refreshUs 0 180000000
    $episode = $Raw.episode
    Require-Keys $episode 'ceiling rootPid rootCreation polls overCeilingTicks acquisitionUs firstOver highest'
    $null = Read-UInt $episode.ceiling $Ceiling $Ceiling
    $null = Read-UInt $episode.rootPid $Invocation.processId $Invocation.processId
    $rootCreation = Read-OptionalUInt $episode.rootCreation
    Require ($null -eq $rootCreation -or ($rootCreation -ge $FiletimeEpoch -and $rootCreation -le [long]::MaxValue))
    if ($null -ne $rootCreation -and $null -ne $Invocation.creationFiletime) {
        Require ($rootCreation -eq $Invocation.creationFiletime)
    }
    $rootKnown = $null -ne $rootCreation -and $null -ne $Invocation.creationFiletime
    $polls = Read-UInt $episode.polls $ticks 1000
    $over = Read-UInt $episode.overCeilingTicks 0 $ticks
    $acquisition = Read-UInt $episode.acquisitionUs 0 180000000
    Require-Keys $Raw.direct 'pid reading'
    $directPid = Read-OptionalUInt $Raw.direct.pid
    Require ($null -eq $directPid -or $directPid -ge 1 -and $directPid -le [uint32]::MaxValue -and $directPid -ne $episode.rootPid)
    $direct = Read-ProcessReading $Raw.direct.reading
    $scope = "$($Invocation.sequence)/$sample"
    $rootId = Get-ProcessIdToken $Identities $episode.rootPid ($rootCreation ?? $scope)
    $directId = $null
    if ($null -ne $directPid) { $directId = Get-ProcessIdToken $Identities $directPid ($direct.creation ?? $scope) }
    $max = $null
    $first = $null
    Require (($null -eq $episode.highest) -eq ($ticks -eq 0))
    Require (($null -eq $episode.firstOver) -eq ($over -eq 0))
    if ($ticks -gt 0) {
        $max = Project-Observation $episode.highest $polls $ticks "$scope/$($episode.highest.poll)" $episode.rootPid $rootId $rootCreation $directPid $direct $Identities
        Require (($max.sampledBytes -gt $Ceiling) -eq ($over -gt 0))
    }
    if ($over -gt 0) {
        $first = Project-Observation $episode.firstOver $polls $ticks "$scope/$($episode.firstOver.poll)" $episode.rootPid $rootId $rootCreation $directPid $direct $Identities
        Require ($first.sampledBytes -gt $Ceiling -and $first.tick -le $max.tick -and $first.poll -le $max.poll -and
            $first.offsetUs -le $max.offsetUs -and $first.sampledBytes -le $max.sampledBytes -and $over -le ($ticks - $first.tick + 1))
        if ($first.tick -eq $max.tick) {
            Require (($first | ConvertTo-Json -Depth 12 -Compress) -ceq ($max | ConvertTo-Json -Depth 12 -Compress))
        }
    }
    $directOffset = $null
    if ($null -ne $direct.creation -and $null -ne $rootCreation) {
        $directOffset = [long]$direct.creation - [long]$rootCreation
    }
    $directComplete = $null -ne $directPid -and $null -ne $direct.exit -and $direct.status -ceq 'complete' -and
        $direct.counters.peakWorkingSetBytes -gt 0
    return [ordered]@{
        sample=$sample; sampleMs=$sampleMs; nonzeroTicks=$ticks; polls=$polls
        overCeilingTicks=$over; refreshUs=$refresh; acquisitionUs=$acquisition
        rootId=$rootId; rootIdentityConfirmed=$rootKnown
        direct=[ordered]@{id=$directId; creationOffset100ns=$directOffset; parentIsRunner=$null -ne $directId; readingStatus=$direct.status
            readAfterExit=$null -ne $direct.exit; anyJob=$direct.anyJob; counters=$direct.counters}
        highest=$max; firstOver=$first
        incomplete=(!$rootKnown -or !$directComplete -or $max.incomplete -or $first.incomplete)
    }
}

function Project-Witness([string]$Stderr, [bool]$Enabled, $Invocation, $Receipt, [int]$Runs, [uint64]$Ceiling, $Identities) {
    Require ($Stderr.Length -le 4194304)
    $episodes = @{}
    $rejectedSamples = @{}
    $rejectedLines = 0
    foreach ($line in ($Stderr -split '\r?\n')) {
        if (!$line.Contains('LEDGERFUL_RSS_WITNESS')) { continue }
        if (!$Enabled -or !$line.StartsWith($WitnessPrefix, [StringComparison]::Ordinal)) { $rejectedLines++; continue }
        $number = $null
        try {
            $raw = Read-StrictJson $line.Substring($WitnessPrefix.Length)
            $number = [int](Read-UInt $raw.sample 1 $Runs)
            Require (!$episodes.ContainsKey($number) -and !$rejectedSamples.ContainsKey($number))
            $episodes[$number] = Project-Episode $raw $Invocation $Receipt $Runs $Ceiling $Identities
        } catch {
            $rejectedLines++
            if ($null -ne $number) {
                $episodes.Remove($number)
                $rejectedSamples[$number] = $true
            }
        }
    }
    $ordered = @($episodes.Values | Sort-Object { $_.sample })
    $missing = @()
    $reconciled = $null
    if ($Enabled) {
        $missing = @(1..$Runs | Where-Object { !$episodes.ContainsKey($_) })
        if ($null -ne $Receipt -and $missing.Count -eq 0) {
            $ticks = ($ordered | ForEach-Object nonzeroTicks | Measure-Object -Sum).Sum
            $refresh = ($ordered | ForEach-Object refreshUs | Measure-Object -Sum).Sum
            $measured = @($ordered | Where-Object { $_.nonzeroTicks -gt 0 })
            $peak = $null
            if ($measured.Count -gt 0) {
                $peak = ($measured | ForEach-Object { $_.highest.sampledBytes } | Sort-Object -Descending | Select-Object -First 1)
            }
            $reconciled = $ticks -eq $Receipt.rssTicks -and $measured.Count -eq $Receipt.rssMeasuredSamples -and
                $peak -eq $Receipt.peakRssBytes -and [Math]::Floor($refresh / 1000) -eq $Receipt.samplerWallMs
        }
    }
    $status = 'disabled'
    if ($Enabled) { $status = 'complete' }
    if ($rejectedLines -gt 0 -or ($Enabled -and ($reconciled -ne $true -or @($ordered | Where-Object incomplete).Count -gt 0))) {
        $status = 'incomplete'
    }
    return [ordered]@{status=$status; rejectedLines=$rejectedLines; missingSamples=$missing
        reconcilesReceipt=$reconciled; episodes=$ordered}
}


function Project-Verdict($Raw, $Receipts, [int]$ExitCode) {
    Require-Keys $Raw 'schemaVersion kind results status violations unqualified'
    $null = Read-UInt $Raw.schemaVersion 1 1
    $null = Read-Enum $Raw.kind 'perfBudgetCheck'
    $status = Read-Enum $Raw.status @('within-budget','not-within-budget')
    Require ($Raw.results -is [array] -and $Raw.results.Count -eq $Receipts.Count)
    $seen = @{}
    $results = foreach ($result in $Raw.results) {
        Require-Keys $result 'workload hostClass receiptPath n p50Ms p95Ms p50BudgetMs p95BudgetMs interactiveTargetMs peakRssBytes peakRssBudgetBytes targetStatus status reason'
        $workload = Read-Enum $result.workload $Workloads
        Require (!$seen.ContainsKey($workload) -and $Receipts.Contains($workload))
        $seen[$workload] = $true
        $receipt = $Receipts[$workload]
        $null = Read-Enum $result.hostClass $HostClass
        Require ($result.receiptPath -is [string] -and ($null -eq $result.reason -or $result.reason -is [string]))
        foreach ($name in 'n','p50Ms','p95Ms','peakRssBytes') {
            Require ((Read-OptionalUInt $result[$name]) -eq $receipt[$name])
        }
        [ordered]@{
            workload = $workload
            status = Read-Enum $result.status @(
                'within-budget','over-budget','insufficient-samples','fixture-out-of-band','unqualified-host',
                'unqualified-workload','unmeasured-resource','foreign-build','duplicate-receipt','invalid-receipt')
            targetStatus = Read-Enum $result.targetStatus @('met','not-met','no-target')
            p50BudgetMs = Read-OptionalUInt $result.p50BudgetMs
            p95BudgetMs = Read-OptionalUInt $result.p95BudgetMs
            interactiveTargetMs = Read-OptionalUInt $result.interactiveTargetMs
            peakRssBudgetBytes = Read-OptionalUInt $result.peakRssBudgetBytes
        }
    }
    $violations = Read-UInt $Raw.violations 0 $results.Count
    $unqualified = Read-UInt $Raw.unqualified 0 $results.Count
    Require ($violations -eq @($results | Where-Object status -CEQ 'over-budget').Count)
    Require ($unqualified -eq @($results | Where-Object { $_.status -cnotin 'over-budget','within-budget' }).Count)
    Require (($status -ceq 'within-budget') -eq (($violations + $unqualified) -eq 0) -and
        ($status -ceq 'within-budget') -eq ($ExitCode -eq 0))
    return [ordered]@{ status=$status; exitCode=$ExitCode; violations=$violations; unqualified=$unqualified; results=@($results) }
}
