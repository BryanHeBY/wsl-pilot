# SPDX-License-Identifier: GPL-3.0-only
param(
    [Parameter(Mandatory)][ValidateSet('CliOnly', 'GuiOpen')][string]$Mode,
    [Parameter(Mandatory)][string]$Cli,
    [Parameter(Mandatory)][string]$Gui
)

$ErrorActionPreference = 'Stop'

if ($env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or
    $env:GITHUB_RUN_ID -notmatch '^[0-9]+$' -or $env:GITHUB_RUN_ATTEMPT -notmatch '^[0-9]+$') {
    throw 'Run this WSL lifecycle test on a disposable GitHub-hosted runner.'
}

. (Join-Path $PSScriptRoot 'pilot-wsl-attribution-trace.ps1')

$cliPath = (Resolve-Path -LiteralPath $Cli).Path
$guiPath = (Resolve-Path -LiteralPath $Gui).Path
$wslPath = Join-Path $env:SystemRoot 'System32\wsl.exe'
$distro = "PilotAttr-$Mode-$env:GITHUB_RUN_ID-$env:GITHUB_RUN_ATTEMPT"
$root = Join-Path $env:RUNNER_TEMP $distro
$tar = Join-Path $root 'ubuntu-base.tar.gz'
$distroRoot = Join-Path $root 'distro'
$defaultGuard = "$distro-default-control"
$defaultGuardRoot = Join-Path $root 'default-control'
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$taskName = "WSL Pilot ($sid)"
$journalRoot = Join-Path $env:LOCALAPPDATA 'WSL Pilot/intent'
$homePath = [Environment]::GetFolderPath('UserProfile')
$profilePaths = @(
    (Join-Path $homePath '.wsl-pilot'),
    (Join-Path $homePath '.wsldashboard'),
    $journalRoot
)

if (($profilePaths | Where-Object { Test-Path -LiteralPath $_ }) -or
    (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue)) {
    throw 'An existing Pilot profile or login task would invalidate this isolated lifecycle test.'
}

function Read-PilotFixtureStatus {
    $reply = & $cliPath status $distro --json
    $exitCode = $LASTEXITCODE
    if ($exitCode -ne 0) {
        throw "Status exited $exitCode for $distro. $reply"
    }
    $response = $reply | ConvertFrom-Json
    if ($response.kind -cne 'state' -or !$response.status) {
        throw "Invalid status response for $distro. $reply"
    }
    return $response.status
}

# These are registry-only reads on a disposable hosted runner; they do not start WSL.
function Get-PilotWslRegistrations {
    $lxss = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Lxss'
    if (-not (Test-Path -LiteralPath $lxss)) { return }
    foreach ($key in Get-ChildItem -LiteralPath $lxss) {
        $entry = Get-ItemProperty -LiteralPath $key.PSPath -ErrorAction Stop
        if ($entry.DistributionName) {
            [pscustomobject]@{ Id = $key.PSChildName; Name = [string]$entry.DistributionName }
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

function Assert-FixtureState($Status, [string]$ExpectedActual, [string]$ExpectedKeepalive, [bool]$ExpectedBackground) {
    if ($Status.actual -cne $ExpectedActual -or $Status.keepalive -cne $ExpectedKeepalive -or
        $Status.background_running -cne $ExpectedBackground -or $Status.operation -cne 'idle' -or
        $Status.login_startup -cne $false) {
        throw "Expected $ExpectedActual/$ExpectedKeepalive with background=$ExpectedBackground and login startup disabled. Got $($Status | ConvertTo-Json -Compress)"
    }
}

function Get-WindowHandle {
    if ($Mode -cne 'GuiOpen') { return [IntPtr]::Zero }
    $appProcess.Refresh()
    if ($appProcess.HasExited) { throw "The fixture GUI process $($appProcess.Id) exited." }
    return $appProcess.MainWindowHandle
}

function Find-FixtureLabel([string]$Label) {
    $handle = Get-WindowHandle
    if ($handle -eq [IntPtr]::Zero) { return $false }
    $window = [Windows.Automation.AutomationElement]::FromHandle($handle)
    if (!$window) { return $false }
    $nameProperty = [Windows.Automation.AutomationElement]::NameProperty
    $scope = [Windows.Automation.TreeScope]::Descendants
    $card = $window.FindFirst($scope, [Windows.Automation.PropertyCondition]::new($nameProperty, $distro))
    return $null -ne $card -and $null -ne $card.FindFirst(
        $scope, [Windows.Automation.PropertyCondition]::new($nameProperty, $Label)
    )
}

function Wait-Fixture([string]$Stage, [scriptblock]$Check) {
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    do {
        if (& $Check) { return }
        Start-Sleep -Milliseconds 500
    } while ($clock.Elapsed.TotalSeconds -lt 75)
    throw "Timed out waiting for $Stage in $Mode."
}

function Assert-StoppedSample {
    Write-PilotAttributionMarker -Label 'stop-sample-begin' -Data @{ mode = $Mode }
    Assert-PilotNonDefaultFixture $controlledDefault.Id
    $status = Read-PilotFixtureStatus
    $windows = Read-WindowsFixtureState
    Write-PilotAttributionMarker -Label 'stop-sample' -Data @{
        mode = $Mode
        actual = $status.actual
        windows = $windows
        keepalive = $status.keepalive
        background = $status.background_running
        login = $status.login_startup
    }
    Assert-FixtureState $status 'stopped' 'waiting' $true
    if ($status.keepalive_enabled -cne $true -or $windows -cne 'stopped') {
        throw "The fixture did not remain stopped with keepalive enabled. Windows=$windows, CLI=$($status | ConvertTo-Json -Compress)"
    }
    $appProcess.Refresh()
    if ($appProcess.HasExited) {
        throw "The original $Mode process $($appProcess.Id) exited during the stop observation window."
    }
    if ($Mode -ceq 'GuiOpen' -and (Get-WindowHandle) -eq [IntPtr]::Zero) {
        throw 'The GUI no longer has an open window during the stop observation.'
    }
}

$stage = 'fixture setup'
$traceAttempted = $false
$importAttempted = $false
$guardImportAttempted = $false
$controlledDefault = $null
$manualLaunchPid = $null
$appProcess = $null
$manual = $null
$failure = $null
$cleanupFailure = $null
$null = New-Item -Path $root -ItemType Directory

try {
    Invoke-WebRequest -UseBasicParsing -Uri 'https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ubuntu-base-24.04.4-base-amd64.tar.gz' -OutFile $tar
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $tar).Hash -cne 'C1E67EF7B17A6300E136118BD1DC04725009CB376C1AAD10ABCF8CD453628D58') {
        throw 'Ubuntu Base digest mismatch.'
    }
    $stage = 'starting attribution trace before any import'
    $traceAttempted = $true
    Start-PilotAttributionTrace -Directory $root -Fixture $distro
    $stage = 'isolating the default WSL distribution'
    if (@(Get-PilotWslRegistrations | Where-Object { $_.Name -iin @($distro, $defaultGuard) }).Count -ne 0) {
        throw 'A generated fixture name already exists; refusing to change or unregister it.'
    }
    $controlledDefault = Get-PilotWslDefault
    if (!$controlledDefault) {
        $guardImportAttempted = $true
        Write-PilotAttributionMarker -Label 'default-control-import-begin' -Data @{ mode = $Mode }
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
    $stage = 'importing and checking the non-default WSL fixture'
    $importAttempted = $true
    Write-PilotAttributionMarker -Label 'fixture-import-begin' -Data @{ mode = $Mode; target_default = $false }
    $importReply = & $cliPath distro import $distro $distroRoot $tar --version 1 --json
    $importCode = $LASTEXITCODE
    Write-PilotAttributionMarker -Label 'fixture-import-return' -Data @{ mode = $Mode; exit_code = $importCode }
    if ($importCode -ne 0 -or ($importReply | ConvertFrom-Json).kind -cne 'distro-imported') {
        throw 'Installed CLI import did not return a successful distro-imported reply.'
    }
    Assert-PilotNonDefaultFixture $controlledDefault.Id
    $importState = Read-WindowsFixtureState
    Write-PilotAttributionMarker -Label 'fixture-import-state' -Data @{ mode = $Mode; windows = $importState; target_default = $false }
    if ($importState -cne 'stopped') { throw "The non-default WSL fixture was $importState after import; the initiating process is not established." }
    Write-PilotAttributionMarker -Label 'fixture-registered' -Data @{ mode = $Mode; distro = $distro }

    $stage = 'manual WSL start and offline status'
    $manual = Start-Process -FilePath $wslPath -ArgumentList @('--distribution', $distro, '--exec', 'sleep', '300') -WindowStyle Hidden -PassThru
    $manualLaunchPid = $manual.Id
    Write-PilotAttributionMarker -Label 'manual-launch' -Data @{ mode = $Mode; pid = $manualLaunchPid }
    Wait-Fixture 'manual WSL start' {
        $status = Read-PilotFixtureStatus
        if ($status.background_running -cne $false -or $status.keepalive -cne 'background-not-running' -or
            $status.login_startup -cne $false) {
            throw "Explicit offline status has unexpected Pilot state. $($status | ConvertTo-Json -Compress)"
        }
        $status.actual -ceq 'running' -and (Read-WindowsFixtureState) -ceq 'running'
    }
    Assert-FixtureState (Read-PilotFixtureStatus) 'running' 'background-not-running' $false
    if (($profilePaths | Where-Object { Test-Path -LiteralPath $_ }) -or
        (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue)) {
        throw 'Read-only status created a profile or login task.'
    }

    $stage = 'starting the original Pilot process'
    if ($Mode -ceq 'CliOnly') {
        $appProcess = Start-Process -FilePath $cliPath -ArgumentList @('daemon', 'run') -WindowStyle Hidden -PassThru
    } else {
        Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
        $appProcess = Start-Process -FilePath $guiPath -PassThru
    }
    Write-PilotAttributionMarker -Label 'pilot-launch' -Data @{ mode = $Mode; pid = $appProcess.Id }
    Wait-Fixture 'managed status before enabling keepalive' {
        $appProcess.Refresh()
        if ($appProcess.HasExited) { throw "The original $Mode process exited before readiness." }
        $status = Read-PilotFixtureStatus
        if ($status.background_running -ceq $false -and $status.keepalive -ceq 'background-not-running') {
            return $false
        }
        Assert-FixtureState $status 'running' 'disabled' $true
        if ((Read-WindowsFixtureState) -cne 'running') { throw 'Windows did not confirm the running manual fixture.' }
        $Mode -ceq 'CliOnly' -or (Get-WindowHandle) -ne [IntPtr]::Zero
    }
    if (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue) {
        throw 'Starting the original Pilot process registered a login task.'
    }

    $stage = 'enabling and proving one owned guest process'
    for ($attempt = 0; $attempt -lt 2; $attempt++) {
        $reply = & $cliPath keepalive $distro enable --json
        if ($LASTEXITCODE -ne 0) {
            throw "Keepalive enable failed in $Mode. $reply"
        }
        $accepted = $reply | ConvertFrom-Json
        if ($accepted.kind -cne 'accepted' -or
            $accepted.status.background_running -cne $true -or $accepted.status.login_startup -cne $false -or
            $accepted.status.keepalive_enabled -cne $true) {
            throw "Could not enable only keepalive in $Mode. $reply"
        }
    }
    Wait-Fixture 'one ready keepalive' {
        $status = Read-PilotFixtureStatus
        if ($status.background_running -cne $true -or $status.actual -cne 'running' -or
            $status.keepalive_enabled -cne $true -or $status.login_startup -cne $false) {
            throw "The attached fixture lost managed state. $($status | ConvertTo-Json -Compress)"
        }
        $status.keepalive -ceq 'running' -and ($Mode -ceq 'CliOnly' -or (Find-FixtureLabel 'Active'))
    }
    Assert-FixtureState (Read-PilotFixtureStatus) 'running' 'running' $true
    $manual.Refresh()
    if ($manual.HasExited -or (Read-WindowsFixtureState) -cne 'running') {
        throw 'The manual WSL client must still be running before the guest probe.'
    }
    $guestPids = @(& $wslPath --distribution $distro --exec pgrep -fx 'sleep infinity')
    if ($LASTEXITCODE -ne 0 -or $guestPids.Count -ne 1 -or $guestPids[0] -notmatch '^[1-9][0-9]*$') {
        throw "Expected exactly one guest process with command line 'sleep infinity'. Got $guestPids"
    }
    Write-PilotAttributionMarker -Label 'guest-keepalive' -Data @{ mode = $Mode; guestPid = $guestPids[0] }

    $stage = 'releasing and reattaching keepalive before Stop'
    $reply = & $cliPath keepalive $distro disable --json
    if ($LASTEXITCODE -ne 0 -or ($reply | ConvertFrom-Json).kind -cne 'accepted') {
        throw "Could not release keepalive in $Mode. $reply"
    }
    Assert-FixtureState (Read-PilotFixtureStatus) 'running' 'disabled' $true
    $manual.Refresh()
    if ($manual.HasExited -or (Read-WindowsFixtureState) -cne 'running') {
        throw 'Releasing keepalive disrupted the original manual WSL client.'
    }
    if ($Mode -ceq 'GuiOpen') {
        Wait-Fixture 'GUI Off and Running labels' { (Find-FixtureLabel 'Off') -and (Find-FixtureLabel 'Running') }
    }
    & $wslPath --distribution $distro --exec pgrep -fx 'sleep infinity'
    if ($LASTEXITCODE -ne 1) { throw 'The owned guest process remained after keepalive was disabled.' }
    Write-PilotAttributionMarker -Label 'keepalive-released' -Data @{ mode = $Mode; manualPid = $manual.Id }
    $reply = & $cliPath keepalive $distro enable --json
    if ($LASTEXITCODE -ne 0 -or ($reply | ConvertFrom-Json).kind -cne 'accepted') {
        throw "Could not reattach keepalive in $Mode. $reply"
    }
    Wait-Fixture 'keepalive reattached' {
        $status = Read-PilotFixtureStatus
        if ($status.background_running -cne $true -or $status.actual -cne 'running' -or
            $status.keepalive_enabled -cne $true -or $status.login_startup -cne $false) {
            throw "The fixture lost managed state during reattachment. $($status | ConvertTo-Json -Compress)"
        }
        $status.keepalive -ceq 'running'
    }

    $stage = 'active CLI Stop'
    Assert-PilotNonDefaultFixture $controlledDefault.Id
    Assert-FixtureState (Read-PilotFixtureStatus) 'running' 'running' $true
    if ((Read-WindowsFixtureState) -cne 'running') { throw 'Windows did not confirm Running directly before Stop.' }
    Write-PilotAttributionMarker -Label 'before-stop' -Data @{ mode = $Mode; manualPid = $manual.Id }
    $stopReply = & $cliPath stop $distro --json
    if ($LASTEXITCODE -ne 0) {
        throw "Stop exited with a failure in $Mode. $stopReply"
    }
    $stopped = $stopReply | ConvertFrom-Json
    if ($stopped.kind -cne 'accepted') {
        throw "Stop was rejected in $Mode. $stopReply"
    }
    Assert-FixtureState $stopped.status 'stopped' 'waiting' $true
    if ($stopped.status.keepalive_enabled -cne $true) { throw 'Stop lost the keepalive preference.' }
    $manual.Refresh()
    if (!$manual.HasExited) { throw "Manual WSL host $($manual.Id) survived the accepted Stop." }
    Write-PilotAttributionMarker -Label 'stop-accepted' -Data @{ mode = $Mode; manualPid = $manual.Id; manualExit = $manual.ExitCode }

    $stage = 'strict Stop observation window'
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    do {
        Assert-StoppedSample
        if ($clock.Elapsed.TotalSeconds -ge 8) { break }
        Start-Sleep -Milliseconds 500
    } while ($true)
    Write-PilotAttributionMarker -Label 'stop-window-complete' -Data @{ mode = $Mode; elapsedMs = $clock.ElapsedMilliseconds }

    if ($Mode -ceq 'GuiOpen') {
        $stage = 'checking the stopped instance in the open GUI'
        Wait-Fixture 'GUI Stopped and Waiting labels' {
            Assert-StoppedSample
            (Find-FixtureLabel 'Stopped') -and (Find-FixtureLabel 'Waiting for the distribution to start')
        }
    }

    Write-Host "$Mode kept Windows and Pilot stopped with keepalive waiting for at least 8 seconds."
} catch {
    $failure = $_
    Write-Warning "$Mode failed during $stage. $($failure.Exception.Message)"
    if ($traceAttempted) {
        try {
            Write-PilotAttributionMarker -Label 'fixture-failure' -Data @{ mode = $Mode; stage = $stage; error = $failure.Exception.Message }
        } catch {
            Write-Warning "Could not write the failure marker. $($_.Exception.Message)"
        }
    }
    throw $failure
} finally {
    if ($traceAttempted) {
        try {
            Stop-PilotAttributionTrace -ManualLaunchPid $manualLaunchPid -RequireManualLaunch:(!$failure)
        } catch {
            $cleanupFailure = $_
            Write-Warning "Could not finish attribution trace. $($_.Exception.Message)"
        }
    }

    try {
        if ($appProcess -and !$appProcess.HasExited) {
            Stop-Process -InputObject $appProcess
        }
        if ($Mode -ceq 'GuiOpen' -and $appProcess) {
            Get-CimInstance Win32_Process -Filter "ParentProcessId = $($appProcess.Id) AND Name = 'wsl-pilot-gui.exe'" |
                Where-Object { $_.ExecutablePath -eq $guiPath -and $_.CommandLine -match '/pilot-background(?:\s|$)' } |
                ForEach-Object { Stop-Process -Id $_.ProcessId }
        }
    } catch {
        if (!$cleanupFailure) { $cleanupFailure = $_ }
        Write-Warning "Could not clean up the original Pilot processes. $($_.Exception.Message)"
    }
    $createdFixtures = @()
    if ($importAttempted) { $createdFixtures += $distro }
    if ($guardImportAttempted) { $createdFixtures += $defaultGuard }
    foreach ($createdFixture in $createdFixtures) {
        try {
            if (@(Get-PilotWslRegistrations | Where-Object { $_.Name -ieq $createdFixture }).Count -eq 1) {
                & $wslPath --unregister $createdFixture
                if ($LASTEXITCODE -ne 0) { throw "Could not unregister the disposable fixture $createdFixture." }
            }
        } catch {
            if (!$cleanupFailure) { $cleanupFailure = $_ }
            Write-Warning $_.Exception.Message
        }
    }
    try {
        if (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue) {
            Unregister-ScheduledTask -TaskName $taskName -Confirm:$false
        }
    } catch {
        if (!$cleanupFailure) { $cleanupFailure = $_ }
        Write-Warning "Could not clean up the disposable Pilot login task. $($_.Exception.Message)"
    }
    if (!$failure -and $cleanupFailure) { throw $cleanupFailure }
}
