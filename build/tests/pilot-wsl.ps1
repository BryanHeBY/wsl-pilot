# SPDX-License-Identifier: GPL-3.0-only
param(
    [Parameter(Mandatory)][string]$Cli,
    [Parameter(Mandatory)][string]$Gui,
    [Parameter(Mandatory)][string]$ExpectedVersion
)

$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or
    $env:GITHUB_RUN_ID -notmatch '^[0-9]+$' -or $env:GITHUB_RUN_ATTEMPT -notmatch '^[0-9]+$') {
    throw 'Run this WSL lifecycle smoke test on a disposable GitHub-hosted runner.'
}

. (Join-Path $PSScriptRoot 'pilot-wsl-attribution-trace.ps1')

$wslPath = Join-Path $env:SystemRoot 'System32\wsl.exe'
$cliPath = (Resolve-Path -LiteralPath $Cli).Path
$guiPath = (Resolve-Path -LiteralPath $Gui).Path
$installedVersion = & $cliPath --version
if ($LASTEXITCODE -ne 0 -or $installedVersion -ne "wsl-pilot $ExpectedVersion") {
    throw "Expected the upgraded CLI version $ExpectedVersion, got: $installedVersion"
}
$root = Join-Path $env:RUNNER_TEMP "pilot-wsl-$env:GITHUB_RUN_ID-$env:GITHUB_RUN_ATTEMPT"
$distro = "PilotSmoke-$env:GITHUB_RUN_ID-$env:GITHUB_RUN_ATTEMPT"
$null = New-Item -Path $root -ItemType Directory
$tar = Join-Path $root 'ubuntu-base.tar.gz'
$distroRoot = Join-Path $root 'distro'
$defaultGuard = "$distro-default-control"
$defaultGuardRoot = Join-Path $root 'default-control'
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$taskName = "WSL Pilot ($sid)"
$homePath = [Environment]::GetFolderPath('UserProfile')
$settingsRoot = Join-Path $homePath '.wsl-pilot'
$legacySettingsRoot = Join-Path $homePath '.wsldashboard'
$journalRoot = Join-Path $env:LOCALAPPDATA 'WSL Pilot/intent'
$guiProcess = $null
$manual = $null
$importAttempted = $false
$guardImportAttempted = $false
$traceAttempted = $false
$controlledDefault = $null
$manualLaunchPid = $null
$failure = $null
$cleanupFailure = $null

function Read-PilotStatus {
    $reply = & $cliPath status $distro --json
    if ($LASTEXITCODE -ne 0) { return $null }
    ($reply | ConvertFrom-Json).status
}

# These are registry-only reads on a disposable hosted runner; they do not start WSL.
function Get-PilotWslRegistrations {
    $lxss = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Lxss'
    if (-not (Test-Path -LiteralPath $lxss)) { return }
    foreach ($key in Get-ChildItem -LiteralPath $lxss) {
        $entry = Get-ItemProperty -LiteralPath $key.PSPath -ErrorAction Stop
        if ($entry.DistributionName) {
            [pscustomobject]@{ Id = $key.PSChildName; Name = [string]$entry.DistributionName; BasePath = [string]$entry.BasePath }
        }
    }
}

function Get-PilotWslDefault {
    $lxss = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Lxss'
    if (-not (Test-Path -LiteralPath $lxss)) { return $null }
    $rootEntry = Get-ItemProperty -LiteralPath $lxss -ErrorAction Stop
    if (!$rootEntry.DefaultDistribution) { return $null }
    $matches = @(Get-PilotWslRegistrations | Where-Object { $_.Id -ieq [string]$rootEntry.DefaultDistribution })
    if ($matches.Count -ne 1) { throw 'Windows points to a missing or ambiguous WSL default; fixture is not isolated.' }
    return $matches[0]
}

function Assert-PilotNonDefaultFixture([string]$ExpectedDefaultId) {
    $current = Get-PilotWslDefault
    if (!$current -or $current.Id -ine $ExpectedDefaultId -or $current.Name -ieq $distro) {
        throw 'The WSL default changed or points at the test target; the fixture is not isolated.'
    }
}

function Read-WindowsFixtureState {
    $rows = & $wslPath --list --verbose
    $exitCode = $LASTEXITCODE
    if ($exitCode -ne 0) {
        throw "Windows distribution listing exited $exitCode. $rows"
    }
    $text = ($rows -join [Environment]::NewLine).Replace([string][char]0, '').TrimStart([char]0xfeff)
    $name = [regex]::Escape($distro)
    $matches = [regex]::Matches($text, "(?m)^(?:\* |  )$name[ \t]{2,}(?<state>Running|Stopped)[ \t]+(?<version>[0-9]+)[ \t]*\r?$")
    if ($matches.Count -ne 1 -or $matches[0].Groups['version'].Value -cne '1') {
        throw "Expected one WSL 1 row for $distro. Windows returned $text"
    }
    return $matches[0].Groups['state'].Value.ToLowerInvariant()
}

# Protect every unregister, including recovery after a partial import.
function Test-OwnedWslFixture([string]$Name, [string]$Directory) {
    $registrations = @(Get-PilotWslRegistrations | Where-Object { $_.Name -ieq $Name })
    if ($registrations.Count -eq 0) { return $false }
    if ($registrations.Count -ne 1 -or !$registrations[0].BasePath) {
        throw "Cannot establish ownership of the WSL fixture $Name; not unregistering it."
    }
    $base = $registrations[0].BasePath -replace '^\\\\\?\\', ''
    if ([IO.Path]::GetFullPath($base).TrimEnd([char[]]'\/') -ine
        [IO.Path]::GetFullPath($Directory).TrimEnd([char[]]'\/')) {
        throw "Registration $Name does not point at this run's scratch directory; not unregistering it."
    }
    return $true
}

function Remove-OwnedWslFixture([string]$Name, [string]$Directory) {
    if (!(Test-OwnedWslFixture $Name $Directory)) { return }
    & $wslPath --unregister $Name
    if ($LASTEXITCODE -ne 0) { throw "Could not unregister disposable WSL fixture $Name." }
}

function Wait-For([string]$description, [scriptblock]$check) {
    Write-Host "Checking $description"
    $deadline = [DateTime]::UtcNow.AddSeconds(75)
    do {
        $matched = & $check
        if ($matched) { return }
        Start-Sleep -Milliseconds 500
    } until ([DateTime]::UtcNow -ge $deadline)
    throw "Timed out waiting for $description"
}

# Use the independent Windows inventory as well as Pilot. Neither poll launches a guest.
function Assert-StoppedSample([string]$Stage) {
    Assert-PilotNonDefaultFixture $controlledDefault.Id
    $status = Read-PilotStatus
    $windows = Read-WindowsFixtureState
    Write-PilotAttributionMarker -Label "$Stage-sample" -Data @{
        windows = $windows; actual = $status.actual; keepalive = $status.keepalive
    }
    if ($windows -cne 'stopped' -or $status.actual -cne 'stopped' -or
        $status.keepalive -cne 'waiting' -or $status.keepalive_enabled -cne $true) {
        throw "Fixture did not remain stopped after ${Stage}: Windows=$windows Pilot=$($status | ConvertTo-Json -Compress)"
    }
}

function Assert-StoppedWindow([string]$Stage) {
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    do {
        Assert-StoppedSample $Stage
        if ($clock.Elapsed.TotalSeconds -ge 8) { break }
        Start-Sleep -Milliseconds 500
    } while ($true)
    Write-PilotAttributionMarker -Label "$Stage-window-complete" -Data @{ elapsedMs = $clock.ElapsedMilliseconds }
}

function Find-GuiLabel([string]$label) {
    $guiProcess.Refresh()
    $handle = $guiProcess.MainWindowHandle
    if ($handle -eq [IntPtr]::Zero) { return $false }
    $window = [Windows.Automation.AutomationElement]::FromHandle($handle)
    if (-not $window) { return $false }
    $cardName = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::NameProperty, $distro
    )
    $card = $window.FindFirst([Windows.Automation.TreeScope]::Descendants, $cardName)
    if (-not $card) { return $false }
    $labelName = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::NameProperty, $label
    )
    [bool]$card.FindFirst([Windows.Automation.TreeScope]::Descendants, $labelName)
}

if ((Test-Path -LiteralPath $settingsRoot) -or (Test-Path -LiteralPath $legacySettingsRoot) -or (Test-Path -LiteralPath $journalRoot) -or
    (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue)) {
    throw 'An existing Pilot profile or login task would invalidate the smoke test.'
}

try {
    Invoke-WebRequest -UseBasicParsing -Uri 'https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ubuntu-base-24.04.4-base-amd64.tar.gz' -OutFile $tar
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $tar).Hash -ne 'c1e67ef7b17a6300e136118bd1dc04725009cb376c1aad10abcf8cd453628d58') {
        throw 'Ubuntu Base digest mismatch.'
    }
    $traceAttempted = $true
    Start-PilotAttributionTrace -Directory $root -Fixture $distro
    if (@(Get-PilotWslRegistrations | Where-Object { $_.Name -iin @($distro, $defaultGuard) }).Count -ne 0) {
        throw 'A generated fixture name already exists; refusing to change or unregister it.'
    }
    $controlledDefault = Get-PilotWslDefault
    if (!$controlledDefault) {
        $guardImportAttempted = $true
        Write-PilotAttributionMarker -Label 'default-control-import-begin'
        & $wslPath --import $defaultGuard $defaultGuardRoot $tar --version 1
        if ($LASTEXITCODE -ne 0) { throw 'Could not import the disposable WSL default control.' }
        $controlledDefault = Get-PilotWslDefault
        if (!$controlledDefault) {
            & $wslPath --set-default $defaultGuard
            if ($LASTEXITCODE -ne 0) { throw 'Could not select the disposable WSL default control.' }
            $controlledDefault = Get-PilotWslDefault
        }
        if (!$controlledDefault -or $controlledDefault.Name -ine $defaultGuard) {
            throw 'The disposable default control was not selected; refusing to change an existing default.'
        }
    }
    Assert-PilotNonDefaultFixture $controlledDefault.Id
    $importAttempted = $true
    Write-PilotAttributionMarker 'fixture-import-begin' @{ fixture = $distro; target_default = $false }
    $importReply = & $cliPath distro import $distro $distroRoot $tar --version 1 --json
    if ($LASTEXITCODE -ne 0 -or ($importReply | ConvertFrom-Json).kind -ne 'distro-imported') {
        throw "Installed CLI import failed: $importReply"
    }
    Assert-PilotNonDefaultFixture $controlledDefault.Id
    $importState = Read-WindowsFixtureState
    Write-PilotAttributionMarker 'fixture-import-state' @{ windows = $importState; target_default = $false }
    if ($importState -cne 'stopped') { throw "Non-default WSL fixture was $importState before the manual launch." }

    $manual = Start-Process -FilePath $wslPath -ArgumentList @('--distribution', $distro, '--exec', 'sleep', '300') -WindowStyle Hidden -PassThru
    $manualLaunchPid = $manual.Id
    Write-PilotAttributionMarker 'manual-launch' @{ pid = $manualLaunchPid }
    Wait-For 'manual WSL start with read-only status' {
        $status = Read-PilotStatus
        $status.actual -eq 'running' -and !$status.background_running -and $status.keepalive -eq 'background-not-running'
    }
    if ((Test-Path -LiteralPath $settingsRoot) -or (Test-Path -LiteralPath $legacySettingsRoot) -or (Test-Path -LiteralPath $journalRoot) -or
        (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue)) {
        throw 'Read-only status created settings or a task.'
    }

    Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
    $guiProcess = Start-Process -FilePath $guiPath -PassThru
    Wait-For 'the GUI to bring up the shared background without changing WSL state' {
        $status = Read-PilotStatus
        $status.actual -eq 'running' -and $status.background_running -and $status.keepalive -eq 'disabled'
    }
    if (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue) {
        throw 'Opening the GUI registered the background login task.'
    }
    Wait-For 'the running distribution in the GUI' { (Find-GuiLabel 'Running') -and (Find-GuiLabel 'Off') }

    $settingsWrite = & $cliPath settings set dark-mode true --json
    if ($LASTEXITCODE -ne 0 -or ($settingsWrite | ConvertFrom-Json).value -ne $true) {
        throw "Could not save a GUI preference from the installed CLI: $settingsWrite"
    }
    $settingsRead = & $cliPath settings show --json
    if ($LASTEXITCODE -ne 0 -or ($settingsRead | ConvertFrom-Json).settings.'dark-mode' -ne $true) {
        throw "The installed CLI could not read back the saved preference: $settingsRead"
    }
    $distroSettings = Join-Path $root 'instance-settings.toml'
    'distro-notes = "CLI native smoke"' | Set-Content -LiteralPath $distroSettings -Encoding ASCII
    $instanceWrite = & $cliPath distro settings $distro set $distroSettings --json
    if ($LASTEXITCODE -ne 0 -or ($instanceWrite | ConvertFrom-Json).settings.'distro-notes' -ne 'CLI native smoke') {
        throw "Could not save Pilot settings for the fixture: $instanceWrite"
    }
    $instanceRead = & $cliPath distro settings $distro show --json
    if ($LASTEXITCODE -ne 0 -or ($instanceRead | ConvertFrom-Json).settings.'distro-notes' -ne 'CLI native smoke') {
        throw "Could not read back Pilot settings for the fixture: $instanceRead"
    }
    & $cliPath keepalive $distro enable --json
    if ($LASTEXITCODE -ne 0) { throw 'Could not enable keepalive.' }
    & $cliPath keepalive $distro enable --json
    if ($LASTEXITCODE -ne 0) { throw 'Could not repeat keepalive enable.' }
    Wait-For 'one active keepalive in Windows status and the GUI' {
        $status = Read-PilotStatus
        $status.actual -eq 'running' -and $status.keepalive -eq 'running' -and (Find-GuiLabel 'Active')
    }
    $keepalive = & wsl.exe --distribution $distro --exec pgrep -fx 'sleep infinity'
    if ($LASTEXITCODE -ne 0 -or @($keepalive).Count -ne 1) { throw "Expected one owned Linux sleep: $keepalive" }

    & $cliPath keepalive $distro disable --json
    if ($LASTEXITCODE -ne 0) { throw 'Could not disable keepalive.' }
    $status = Read-PilotStatus
    $manual.Refresh()
    if ($status.actual -ne 'running' -or $status.keepalive -ne 'disabled' -or $manual.HasExited) {
        throw 'Disabling keepalive disrupted the existing WSL process.'
    }
    Wait-For 'the GUI to show keepalive off and the instance still running' { (Find-GuiLabel 'Off') -and (Find-GuiLabel 'Running') }
    & wsl.exe --distribution $distro --exec pgrep -fx 'sleep infinity'
    if ($LASTEXITCODE -ne 1) { throw 'The owned Linux sleep remained after keepalive was disabled.' }

    & $cliPath keepalive $distro enable --json
    if ($LASTEXITCODE -ne 0) { throw 'Could not re-enable keepalive.' }
    Wait-For 'keepalive readiness before active stop' { (Read-PilotStatus).keepalive -eq 'running' }
    Assert-PilotNonDefaultFixture $controlledDefault.Id
    if ((Read-WindowsFixtureState) -cne 'running') { throw 'Windows did not confirm Running before Stop.' }
    Write-PilotAttributionMarker 'before-stop' @{ manualPid = $manual.Id }
    $stopReply = & $cliPath stop $distro --json
    if ($LASTEXITCODE -ne 0) { throw "Could not stop disposable WSL: $stopReply" }
    $stopped = $stopReply | ConvertFrom-Json
    $stopStatus = $stopped.status
    if ($stopped.kind -cne 'accepted' -or $stopStatus.actual -cne 'stopped' -or
        $stopStatus.keepalive -cne 'waiting' -or $stopStatus.keepalive_enabled -cne $true) {
        throw "Active Stop did not confirm stopped/waiting: $stopReply"
    }
    $manual.Refresh()
    if (!$manual.HasExited) { throw 'The manual WSL client was still alive after Stop.' }
    Write-PilotAttributionMarker 'stop-accepted' @{ manualPid = $manual.Id }
    Assert-StoppedWindow 'stop'
    Wait-For 'the stopped instance and waiting state in the GUI' {
        Assert-StoppedSample 'stop-gui'
        (Find-GuiLabel 'Stopped') -and (Find-GuiLabel 'Waiting for the distribution to start')
    }
    $unapprovedConfig = Start-Process -FilePath $cliPath -ArgumentList "distro config $distro show --json" -Wait -PassThru -RedirectStandardError (Join-Path $root 'config-no-start.stderr')
    if ($unapprovedConfig.ExitCode -eq 0 -or (Read-PilotStatus).actual -ne 'stopped') {
        throw 'Guest configuration access without --start changed the fixture state.'
    }

    # Prove the native fixture's runtime generation independently of Pilot.
    # An intentionally absent shared WSL 2 disk must not block managed WSL 1 Start.
    if ((Read-WindowsFixtureState) -cne 'stopped') { throw 'Expected a stopped WSL 1 fixture before compaction.' }
    Write-Host 'Fixture WSL runtime generation verified: 1'
    # Exercise the native negative before the start changes the stopped state.
    $compactOutput = Join-Path $root 'wsl1-compact.json'
    $compactError = Join-Path $root 'wsl1-compact.stderr'
    $compactProcess = Start-Process -FilePath $cliPath -ArgumentList "compact $distro --json" -Wait -PassThru -RedirectStandardOutput $compactOutput -RedirectStandardError $compactError
    $compactReply = Get-Content -LiteralPath $compactOutput -Raw | ConvertFrom-Json
    if ($compactProcess.ExitCode -eq 0 -or $compactReply.kind -ne 'error' -or
        $compactReply.code -ne 'cannot-apply' -or $compactReply.message -ne 'disk compaction requires WSL 2' -or
        (Read-PilotStatus).actual -ne 'stopped') {
        throw "Expected native compact to reject the stopped WSL 1 fixture before looking for its VHDX: $compactReply"
    }
    Write-Host 'Stopped WSL 1 refused before VHDX compaction; distro remains stopped'
    $null = New-Item -Path $settingsRoot -ItemType Directory -Force
    @'
[[disk]]
record_id = "ci-missing-disk"
disk_label = "Nonexistent CI disk"
[disk.identity]
partuuid = "fbb51a62-b931-4342-9fdc-3dee132b3491"
uuid = "0d310417-d35b-4877-927c-91be06bf128d"
filesystem = "btrfs"
'@ | Set-Content -LiteralPath (Join-Path $settingsRoot 'startup-physical.toml') -Encoding ASCII
    $rulesReply = & $cliPath disk required list --json
    if ($LASTEXITCODE -ne 0 -or ($rulesReply | ConvertFrom-Json).rules[0].record_id -ne 'ci-missing-disk') {
        throw "Could not list the fixture's startup rule: $rulesReply"
    }
    $answer = & $cliPath start $distro --json
    if ($LASTEXITCODE -ne 0 -or ($answer | ConvertFrom-Json).status.actual -ne 'running') {
        throw "WSL 1 was blocked by a shared WSL 2 startup disk: $answer"
    }
    Wait-For 'keepalive readiness before explicit shutdown' { (Read-PilotStatus).keepalive -eq 'running' }
    $manual = Start-Process -FilePath $wslPath -ArgumentList @('--distribution', $distro, '--exec', 'sleep', '300') -WindowStyle Hidden -PassThru
    Write-PilotAttributionMarker 'shutdown-manual-launch' @{ pid = $manual.Id }
    $guestConfig = Join-Path $root 'wsl.conf'
    "[network]`ngenerateHosts = true" | Set-Content -LiteralPath $guestConfig -Encoding ASCII
    $configWrite = & $cliPath distro config $distro set $guestConfig --start --json
    if ($LASTEXITCODE -ne 0 -or !(($configWrite | ConvertFrom-Json).file_exists)) {
        throw "Could not write the fixture's guest configuration: $configWrite"
    }
    $configRead = & $cliPath distro config $distro show --start --json
    $manual.Refresh()
    if ($LASTEXITCODE -ne 0 -or ($configRead | ConvertFrom-Json).contents -notmatch 'generateHosts = true' -or $manual.HasExited) {
        throw "Guest configuration was lost or saving restarted WSL: $configRead"
    }
    Assert-PilotNonDefaultFixture $controlledDefault.Id
    if ((Read-WindowsFixtureState) -cne 'running') { throw 'Windows did not confirm Running before shutdown.' }
    Write-PilotAttributionMarker 'before-shutdown' @{ manualPid = $manual.Id }
    $shutdownReply = & $cliPath shutdown --yes --json
    if ($LASTEXITCODE -ne 0 -or ($shutdownReply | ConvertFrom-Json).kind -ne 'wsl-shutdown') {
        throw "WSL shutdown failed: $shutdownReply"
    }
    Write-PilotAttributionMarker 'shutdown-accepted' @{ manualPid = $manual.Id }
    Assert-StoppedWindow 'shutdown'
    $manual.Refresh()
    if (!$manual.HasExited) { throw 'The manual WSL client remained alive after global shutdown.' }
    $clearReply = & $cliPath disk required clear ci-missing-disk --json
    if ($LASTEXITCODE -ne 0 -or ($clearReply | ConvertFrom-Json).record_id -ne 'ci-missing-disk') {
        throw "Could not clear the fixture's startup rule: $clearReply"
    }
    if (!(Test-OwnedWslFixture $distro $distroRoot)) { throw 'The expected fixture was not registered.' }
    $unregisterReply = & $cliPath distro unregister $distro --yes --json
    if ($LASTEXITCODE -ne 0 -or ($unregisterReply | ConvertFrom-Json).kind -ne 'distro-unregistered') {
        throw "Could not unregister the disposable fixture through the installed CLI: $unregisterReply"
    }
    if (@(Get-PilotWslRegistrations | Where-Object { $_.Name -ieq $distro }).Count -ne 0) {
        throw 'Installed CLI reported unregister success but Windows still lists the fixture.'
    }
    $importAttempted = $false
    Assert-PilotNonDefaultFixture $controlledDefault.Id
} catch {
    $failure = $_
    throw
} finally {
    if ($traceAttempted) {
        try {
            Stop-PilotAttributionTrace -ManualLaunchPid $manualLaunchPid -RequireManualLaunch:(!$failure)
        } catch {
            $cleanupFailure = $_
            Write-Warning "Could not finish process attribution. $($_.Exception.Message)"
        }
    }
    try {
        if ($guiProcess -and !$guiProcess.HasExited) { Stop-Process -InputObject $guiProcess }
        if ($guiProcess) {
            Get-CimInstance Win32_Process -Filter "ParentProcessId = $($guiProcess.Id) AND Name = 'wsl-pilot-gui.exe'" |
                Where-Object { $_.ExecutablePath -eq $guiPath -and $_.CommandLine -match '/pilot-background(?:\s|$)' } |
                ForEach-Object { Stop-Process -Id $_.ProcessId -ErrorAction SilentlyContinue }
        }
    } catch {
        if (!$cleanupFailure) { $cleanupFailure = $_ }
        Write-Warning "Could not clean up the disposable Pilot processes. $($_.Exception.Message)"
    }
    foreach ($fixture in @(
        @{ Attempted = $importAttempted; Name = $distro; Directory = $distroRoot },
        @{ Attempted = $guardImportAttempted; Name = $defaultGuard; Directory = $defaultGuardRoot }
    )) {
        if (!$fixture.Attempted) { continue }
        try {
            Remove-OwnedWslFixture $fixture.Name $fixture.Directory
        } catch {
            if (!$cleanupFailure) { $cleanupFailure = $_ }
            Write-Warning $_.Exception.Message
        }
    }
    Unregister-ScheduledTask -TaskName $taskName -Confirm:$false -ErrorAction SilentlyContinue
    if (!$failure -and $cleanupFailure) { throw $cleanupFailure }
}
