# SPDX-License-Identifier: GPL-3.0-only
param(
    [Parameter(Mandatory)][string]$Cli,
    [Parameter(Mandatory)][string]$Gui,
    [Parameter(Mandatory)][string]$ExpectedVersion
)

$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'Run this WSL lifecycle smoke test on a disposable GitHub-hosted runner.'
}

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
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$taskName = "WSL Pilot ($sid)"
$homePath = [Environment]::GetFolderPath('UserProfile')
$settingsRoot = Join-Path $homePath '.wsl-pilot'
$legacySettingsRoot = Join-Path $homePath '.wsldashboard'
$journalRoot = Join-Path $env:LOCALAPPDATA 'WSL Pilot/intent'
$guiProcess = $null
$manual = $null
$imported = $false

function Read-PilotStatus {
    $reply = & $cliPath status $distro --json
    if ($LASTEXITCODE -ne 0) { return $null }
    ($reply | ConvertFrom-Json).status
}

function Assert-FixtureWsl1 {
    $verboseList = & wsl.exe --list --verbose
    if ($LASTEXITCODE -ne 0) { throw 'Could not read runtime WSL generation.' }
    # Windows PowerShell can preserve NULs from the native UTF-16 output.
    $text = ($verboseList | Out-String).Replace([string][char]0, '').TrimStart([char]0xfeff)
    $name = [regex]::Escape($distro)
    $rows = [regex]::Matches($text, "(?m)^(?:\* |  )$name[ \t]{2,}\S[^\r\n]*[ \t]+(?<version>[0-9]+)[ \t]*\r?$")
    $registration = @(Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Lxss' -ErrorAction SilentlyContinue |
        ForEach-Object { Get-ItemProperty -LiteralPath $_.PSPath -ErrorAction SilentlyContinue } |
        Where-Object { $_.DistributionName -ceq $distro })
    if ($registration.Count -eq 1) {
        # Diagnostic only: unlike wsl --list --verbose, Version is not the runtime generation.
        Write-Host "Fixture Lxss rootfs format Version=$($registration[0].Version), Flags=$($registration[0].Flags)"
    }
    if ($rows.Count -ne 1 -or $rows[0].Groups['version'].Value -ne '1') {
        throw "Disposable fixture is not uniquely listed as WSL 1: $text"
    }
    Write-Host 'Fixture WSL runtime generation verified: 1'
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
    $null = New-Item -ItemType Directory -Path $distroRoot
    & wsl.exe --import $distro $distroRoot $tar --version 1
    if ($LASTEXITCODE -ne 0) { throw 'WSL import failed.' }
    $imported = $true

    $manual = Start-Process -FilePath wsl.exe -ArgumentList "--distribution $distro --exec sleep 300" -WindowStyle Hidden -PassThru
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
    $stopReply = & $cliPath stop $distro --json
    if ($LASTEXITCODE -ne 0) { throw 'Could not stop disposable WSL.' }
    $stopStatus = ($stopReply | ConvertFrom-Json).status
    if ($stopStatus.actual -ne 'stopped' -or $stopStatus.keepalive -ne 'waiting') {
        throw "Active stop did not confirm stopped/waiting: $stopReply"
    }
    # Keep the GUI open for longer than one full periodic refresh. The
    # fixture's custom name must not cause the GUI to boot it for an icon.
    $observeUntil = [DateTime]::UtcNow.AddSeconds(8)
    try {
        Wait-For 'the distribution to stay stopped without rearming keepalive' {
            $status = Read-PilotStatus
            if ($status.actual -eq 'running' -or $status.keepalive -in @('starting', 'running', 'retrying')) {
                throw "WSL started again or keepalive rearmed: $($status | ConvertTo-Json -Compress)"
            }
            [DateTime]::UtcNow -ge $observeUntil -and $status.actual -eq 'stopped' -and $status.keepalive -eq 'waiting'
        }
    } catch {
        Write-Host "Latest CLI status: $((Read-PilotStatus) | ConvertTo-Json -Compress)"
        Write-Host 'Windows distribution list:'
        & wsl.exe --list --verbose | Out-Host
        throw
    }
    Wait-For 'the stopped instance and waiting state in the GUI' {
        (Find-GuiLabel 'Stopped') -and (Find-GuiLabel 'Waiting for the distribution to start')
    }

    # Prove the native fixture's runtime generation independently of Pilot.
    # An intentionally absent shared WSL 2 disk must not block managed WSL 1 Start.
    Assert-FixtureWsl1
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
    $answer = & $cliPath start $distro --json
    if ($LASTEXITCODE -ne 0 -or ($answer | ConvertFrom-Json).status.actual -ne 'running') {
        throw "WSL 1 was blocked by a shared WSL 2 startup disk: $answer"
    }
} finally {
    if ($guiProcess -and !$guiProcess.HasExited) { Stop-Process -Id $guiProcess.Id }
    Get-CimInstance Win32_Process -Filter "Name = 'wsl-pilot-gui.exe'" |
        Where-Object { $_.ExecutablePath -eq $guiPath -and $_.CommandLine -match '/pilot-background(?:\s|$)' } |
        ForEach-Object { Stop-Process -Id $_.ProcessId -ErrorAction SilentlyContinue }
    if ($imported) { & wsl.exe --unregister $distro }
    Unregister-ScheduledTask -TaskName $taskName -Confirm:$false -ErrorAction SilentlyContinue
}
