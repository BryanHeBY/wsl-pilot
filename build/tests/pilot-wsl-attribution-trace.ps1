# SPDX-License-Identifier: GPL-3.0-only

function Write-PilotAttributionMarker([string]$Label, [hashtable]$Data = @{}) {
    Write-Host ("{0:o} MARKER {1} {2}" -f [DateTime]::UtcNow, $Label, ($Data | ConvertTo-Json -Compress))
}

function Start-PilotAttributionTrace([string]$Directory, [string]$Fixture) {
    if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
        throw 'The attribution trace requires a disposable GitHub-hosted runner.'
    }
    $script:pilotTracePath = Join-Path $Directory 'pilot-processes.etl'
    $script:pilotTraceFixture = $Fixture
    $script:pilotTraceSnapshot = @(Get-CimInstance Win32_Process |
        Select-Object ProcessId, ParentProcessId, Name, CreationDate)
    # The classic kernel process event includes argv. The manifest-based process event does not.
    $log = & logman.exe start 'NT Kernel Logger' -p '{9E814AAD-3204-11D2-9A82-006008A86939}' '(process)' -o $script:pilotTracePath -ets
    if ($LASTEXITCODE -ne 0) { throw "Could not start the process attribution trace: $log" }
    $script:pilotTraceStarted = $true
    Write-PilotAttributionMarker 'trace-start' @{ fixture = $Fixture; shell_pid = $PID }
}

function ConvertFrom-PilotProcessId([string]$Value) {
    if ($Value -match '^0x[0-9a-f]+$') { return [Convert]::ToUInt32($Value.Substring(2), 16) }
    if ($Value -match '^\d+$') { return [uint32]$Value }
    return $null
}

function ConvertFrom-PilotTraceEvent([System.Xml.XmlElement]$Event) {
    $system = $Event.SelectSingleNode('./*[local-name()="System"]')
    if (!$system) { return $null }
    $provider = $system.SelectSingleNode('./*[local-name()="Provider"]')
    $eventGuid = $Event.SelectSingleNode('./*[local-name()="ExtendedTracingInfo"]/*[local-name()="EventGuid"]')
    $processGuid = '{3D6FA8D0-FE05-11D0-9DDA-00C04FD7BA7C}'
    $kernelGuid = '{9E814AAD-3204-11D2-9A82-006008A86939}'
    if (!$provider -or ($provider.GetAttribute('Guid') -notin @($processGuid, $kernelGuid)) -or
        ($eventGuid -and $eventGuid.InnerText -ne $processGuid)) { return $null }
    $opcode = $system.SelectSingleNode('./*[local-name()="Opcode"]')
    if (!$opcode -or $opcode.InnerText -notin @('1', '3')) { return $null }

    $fields = @{}
    foreach ($field in $Event.SelectNodes('./*[local-name()="EventData"]/*[local-name()="Data"]')) {
        if ($field.HasAttribute('Name')) { $fields[$field.GetAttribute('Name')] = $field.InnerText }
    }
    foreach ($field in $Event.SelectNodes('./*[local-name()="UserData"]//*[not(*)]')) {
        $fields[$field.LocalName] = $field.InnerText
    }
    $child = ConvertFrom-PilotProcessId $fields.ProcessId
    $parent = ConvertFrom-PilotProcessId $fields.ParentId
    $stamp = $system.SelectSingleNode('./*[local-name()="TimeCreated"]')
    $execution = $system.SelectSingleNode('./*[local-name()="Execution"]')
    if ($null -eq $child -or $null -eq $parent -or !$stamp -or !$fields.ImageFileName) { return $null }
    $eventProcessId = $null
    if ($execution) { $eventProcessId = ConvertFrom-PilotProcessId ($execution.GetAttribute('ProcessID')) }
    [pscustomobject]@{
        Utc = [DateTimeOffset]::Parse($stamp.GetAttribute('SystemTime')).UtcDateTime
        ProcessId = $child
        ParentId = $parent
        EventProcessId = $eventProcessId
        Image = [IO.Path]::GetFileName([string]$fields.ImageFileName)
        CommandLine = $fields.CommandLine
        Rundown = $opcode.InnerText -eq '3'
    }
}

function Format-PilotAttributionCommand([string]$Image, [string]$CommandLine, [string]$Fixture) {
    if (!$CommandLine) { return 'argv-unavailable' }
    $arguments = ($CommandLine.Trim() -replace '^(?:"[^"]*"|\S+)\s*', '').Trim()
    if ($Image -ieq 'wsl.exe') {
        if (!$arguments) { return 'default-launch (no arguments)' }
        if ($arguments -match '^(?:--list|-l)(?:\s|$)') {
            $switches = ([regex]::Matches($arguments, '(?:^|\s)(--[a-z]+|-[a-z])') |
                ForEach-Object { $_.Groups[1].Value }) -join ' '
            return "inventory $switches"
        }
        if ($arguments -match '^(--terminate|-t|--shutdown|--status|--version|--help|--import|--unregister|--set-default|-s|--system)(?:\s|$)') {
            $option = $Matches[1]
            $name = [regex]::Escape($Fixture)
            $hasFixture = $arguments -match "(?i)(?:^|\s)(?:`"$name`"|$name)(?=\s|$)"
            return "$option fixture=$hasFixture"
        }
        $target = 'default-distro'
        if ($arguments -match '(?:^|\s)(?:--distribution|-d)\s+(?:"([^"]+)"|(\S+))') {
            $distro = "$($Matches[1])$($Matches[2])"
            $target = if ($distro -ieq $Fixture) { 'fixture' } else { 'other-distro' }
        }
        $program = 'shell'
        if ($arguments -match '(?:^|\s)(?:--exec|-e|--)\s+"?([/a-zA-Z0-9_.-]+)') {
            $program = $Matches[1]
        }
        $isKeepalive = $arguments -match 'wsl-pilot-keepalive\.lock'
        return "guest-launch target=$target program=$program pilot-keepalive=$isKeepalive"
    }
    if ($Image -ieq 'wsl-pilot.exe' -and $arguments -match '^(status|watch|start|stop|keepalive|daemon|distro)(?:\s|$)') {
        return "pilot-cli $($Matches[1]) fixture=$($arguments -match [regex]::Escape($Fixture))"
    }
    if ($Image -ieq 'wsl-pilot-gui.exe') {
        return $(if ($arguments -match '^/pilot-background(?:\s|$)') { 'pilot-background' } else { 'pilot-gui' })
    }
    if ($Image -ieq 'wslhost.exe') { return 'wsl-guest-interop' }
    return 'parent-image-only'
}

function Complete-PilotAttributionEvidence([int]$WslCount, [int]$FixtureLaunchCount, [bool]$ManualLaunchObserved, [switch]$RequireManualLaunch) {
    Write-PilotAttributionMarker 'trace-end' @{
        wsl_processes = $WslCount
        decoded_fixture_launches = $FixtureLaunchCount
        decoded_manual_launch = $ManualLaunchObserved
        incomplete_test = !$RequireManualLaunch
    }
    if ($RequireManualLaunch -and ($WslCount -eq 0 -or !$ManualLaunchObserved)) {
        throw 'Complete attribution requires the known manual WSL launch PID and decoded fixture argv.'
    }
}

function Stop-PilotAttributionTrace([Nullable[uint32]]$ManualLaunchPid, [switch]$RequireManualLaunch) {
    if (!$script:pilotTraceStarted) { return }
    $log = & logman.exe stop 'NT Kernel Logger' -ets
    $script:pilotTraceStarted = $false
    if ($LASTEXITCODE -ne 0) { throw "Could not stop the process attribution trace: $log" }

    $processXml = [IO.Path]::ChangeExtension($script:pilotTracePath, '.xml')
    $log = & tracerpt.exe $script:pilotTracePath -o $processXml -of XML -lr -y
    if ($LASTEXITCODE -ne 0) { throw "Could not decode the process attribution trace: $log" }
    $events = [xml][IO.File]::ReadAllText($processXml)
    $processes = @($events.SelectNodes('//*[local-name()="Event"]') | ForEach-Object { ConvertFrom-PilotTraceEvent $_ } | Sort-Object Utc)
    $known = @{}
    foreach ($process in $script:pilotTraceSnapshot) {
        $known[[uint32]$process.ProcessId] = @{ Image = $process.Name; ParentId = $process.ParentProcessId }
    }
    $wsls = 0
    $fixtureLaunches = 0
    $manualLaunchObserved = $false
    foreach ($process in $processes) {
        $known[$process.ProcessId] = $process
        if ($process.Rundown -or $process.Image -notmatch '^(?:wsl|wslhost|wsl-pilot|wsl-pilot-gui)\.exe$') { continue }
        $command = Format-PilotAttributionCommand $process.Image $process.CommandLine $script:pilotTraceFixture
        if ($process.Image -ieq 'wsl.exe') {
            $wsls++
            if ($command -match '^guest-launch target=fixture ') {
                $fixtureLaunches++
                if ($ManualLaunchPid -and $process.ProcessId -eq $ManualLaunchPid) { $manualLaunchObserved = $true }
            }
        }
        $ancestors = @()
        $ancestorId = $process.ParentId
        for ($depth = 0; $ancestorId -and $depth -lt 4; $depth++) {
            $ancestor = $known[[uint32]$ancestorId]
            $ancestors += "$ancestorId/$($ancestor.Image)"
            $ancestorId = $ancestor.ParentId
        }
        $eventProcess = if ($process.EventProcessId) { $known[$process.EventProcessId].Image }
        Write-Host ("{0:o} PROCESS child={1}/{2} parents={3} event-process={4}/{5} kind={6}" -f $process.Utc, $process.ProcessId, $process.Image, ($ancestors -join '<-'), $process.EventProcessId, $eventProcess, $command)
    }
    Complete-PilotAttributionEvidence -WslCount $wsls -FixtureLaunchCount $fixtureLaunches `
        -ManualLaunchObserved $manualLaunchObserved -RequireManualLaunch:$RequireManualLaunch
}
