[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [string]$BinaryPath = '',
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\ModeTap'),
    [string]$DataDir = '',
    [string]$BackupRoot = '',
    [switch]$Portable,
    [switch]$CreateDesktopShortcut,
    [switch]$ColdInstall,
    [switch]$NoLaunch
)

$ErrorActionPreference = 'Stop'

function Normalize-FsPath {
    param([Parameter(Mandatory = $true)][string]$PathText)
    $full = [System.IO.Path]::GetFullPath($PathText.Trim())
    if ($full.Length -gt 3) {
        return $full.TrimEnd('\')
    }
    return $full
}

function Test-PathOverlap {
    param(
        [Parameter(Mandatory = $true)][string]$ParentPath,
        [Parameter(Mandatory = $true)][string]$ChildPath
    )
    $p = Normalize-FsPath $ParentPath
    $c = Normalize-FsPath $ChildPath
    if ($p.Equals($c, [System.StringComparison]::OrdinalIgnoreCase)) {
        return $true
    }
    $prefix = if ($p.EndsWith('\')) { $p } else { "$p\" }
    return $c.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)
}

$InstallDir = Normalize-FsPath $InstallDir
$rawDefaultPipeDir = Join-Path ($env:APPDATA.Trim()) 'ModeTap'
$defaultDataDir = Normalize-FsPath $rawDefaultPipeDir
$envDataDir = if (-not [string]::IsNullOrWhiteSpace($env:MODETAP_DATA_DIR)) {
    Normalize-FsPath $env:MODETAP_DATA_DIR
} else {
    ''
}

$pipeDataDir = ''
if (-not [string]::IsNullOrWhiteSpace($envDataDir)) {
    if ($Portable) {
        throw "MODETAP_DATA_DIR ('$envDataDir') overrides portable mode at runtime. Clear MODETAP_DATA_DIR before passing -Portable."
    }
    if (-not [string]::IsNullOrWhiteSpace($DataDir)) {
        $normRequested = Normalize-FsPath $DataDir
        if (-not $normRequested.Equals($envDataDir, [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "Requested -DataDir '$DataDir' conflicts with MODETAP_DATA_DIR ('$envDataDir'). Runtime always prioritizes MODETAP_DATA_DIR."
        }
    }
    $DataDir = $envDataDir
    $pipeDataDir = $env:MODETAP_DATA_DIR.Trim()
} elseif ($Portable) {
    if (-not [string]::IsNullOrWhiteSpace($DataDir)) {
        throw 'Cannot combine -Portable with -DataDir; portable installs store data in <InstallDir>\data.'
    }
    $DataDir = Normalize-FsPath (Join-Path $InstallDir 'data')
    $pipeDataDir = $DataDir
} elseif ([string]::IsNullOrWhiteSpace($DataDir)) {
    $DataDir = $defaultDataDir
    $pipeDataDir = $rawDefaultPipeDir
} else {
    $normRequested = Normalize-FsPath $DataDir
    if (-not $normRequested.Equals($defaultDataDir, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "Custom -DataDir '$DataDir' does not match runtime resolution (%APPDATA%\ModeTap). Set user environment variable MODETAP_DATA_DIR first, or pass -Portable to store data under <InstallDir>\data."
    }
    $DataDir = $defaultDataDir
    $pipeDataDir = $rawDefaultPipeDir
}

if ([string]::IsNullOrWhiteSpace($BackupRoot)) {
    if ($Portable) {
        $BackupRoot = Normalize-FsPath (Join-Path $env:LOCALAPPDATA 'ModeTap\backups')
    } else {
        $BackupRoot = Normalize-FsPath (Join-Path $DataDir 'backups')
    }
} else {
    $BackupRoot = Normalize-FsPath $BackupRoot
}

if (Test-PathOverlap -ParentPath $InstallDir -ChildPath $BackupRoot) {
    throw "BackupRoot ('$BackupRoot') cannot be inside or equal to InstallDir ('$InstallDir'). Pass an external -BackupRoot."
}

Add-Type -AssemblyName System.Numerics

function Get-ModeTapPipeShortName {
    param([Parameter(Mandatory = $true)][string]$PathText)
    # Match Rust's str::to_ascii_lowercase() byte-for-byte
    $bytes = [System.Text.Encoding]::UTF8.GetBytes($PathText)
    [System.Numerics.BigInteger]$hash = [System.Numerics.BigInteger]::Parse('0cbf29ce484222325', [System.Globalization.NumberStyles]::HexNumber)
    [System.Numerics.BigInteger]$prime = [System.Numerics.BigInteger]::Parse('0100000001b3', [System.Globalization.NumberStyles]::HexNumber)
    [System.Numerics.BigInteger]$mask = ([System.Numerics.BigInteger]::One -shl 64) - 1
    foreach ($b in $bytes) {
        $lb = if ($b -ge 65 -and $b -le 90) { $b + 32 } else { $b }
        $hash = ($hash -bxor [System.Numerics.BigInteger]$lb)
        $hash = ($hash * $prime) -band $mask
    }
    $hex = $hash.ToString('x16')
    if ($hex.Length -gt 16) {
        $hex = $hex.Substring($hex.Length - 16)
    }
    return "ModeTap-v2-$hex"
}

function Invoke-ModeTapPipe {
    param(
        [Parameter(Mandatory = $true)][string]$PipeShortName,
        [Parameter(Mandatory = $true)][string]$JsonPayload,
        [int]$TimeoutMs = 800
    )
    $client = $null
    try {
        $client = New-Object System.IO.Pipes.NamedPipeClientStream('.', $PipeShortName, [System.IO.Pipes.PipeDirection]::InOut)
        $client.Connect($TimeoutMs)
        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        $writer = New-Object System.IO.StreamWriter($client, $utf8NoBom, 1024, $true)
        $writer.AutoFlush = $true
        $writer.WriteLine($JsonPayload)
        $writer.Dispose()

        $reader = New-Object System.IO.StreamReader($client, $utf8NoBom, $false, 1024, $true)
        $line = $reader.ReadLine()
        $reader.Dispose()
        if ([string]::IsNullOrWhiteSpace($line)) {
            return $null
        }
        return ($line | ConvertFrom-Json)
    } catch {
        return $null
    } finally {
        if ($null -ne $client) {
            $client.Dispose()
        }
    }
}

function Resolve-ModeTapVersion {
    param(
        [Parameter(Mandatory = $true)][string]$RepoRoot,
        [Parameter(Mandatory = $true)][System.IO.FileInfo]$BinaryInfo
    )
    $cargoToml = Join-Path $RepoRoot 'Cargo.toml'
    if (Test-Path -LiteralPath $cargoToml) {
        $inPackage = $false
        foreach ($line in Get-Content -LiteralPath $cargoToml) {
            $trimmed = $line.Trim()
            if ($trimmed -match '^\[(.+)\]$') {
                $inPackage = ($Matches[1].Trim() -eq 'package')
                continue
            }
            if ($inPackage -and $trimmed -match '^version\s*=\s*"([^"]+)"') {
                return $Matches[1]
            }
        }
    }
    if ($BinaryInfo.VersionInfo -and $BinaryInfo.VersionInfo.ProductVersion) {
        $pv = $BinaryInfo.VersionInfo.ProductVersion.Trim()
        if ($pv -match '^(\d+\.\d+\.\d+)\.0$') {
            return $Matches[1]
        }
        return $pv
    }
    return '0.0.0'
}

$repoRoot = Split-Path -Parent $PSScriptRoot
if (-not $BinaryPath) {
    $bundledBin = Join-Path $repoRoot 'ModeTap.exe'
    $releaseBin = Join-Path $repoRoot 'target\release\ModeTap.exe'
    if (Test-Path -LiteralPath $bundledBin) {
        $BinaryPath = $bundledBin
    } else {
        $BinaryPath = $releaseBin
    }
}

if (-not (Test-Path -LiteralPath $BinaryPath)) {
    throw "Release binary not found: $BinaryPath. Run 'cargo build --release' first."
}
$BinaryPath = Normalize-FsPath $BinaryPath

if (Test-PathOverlap -ParentPath $InstallDir -ChildPath $BinaryPath) {
    throw "Source binary ('$BinaryPath') is inside InstallDir ('$InstallDir'). Extract or build in a separate directory before running the installer."
}
if (Test-PathOverlap -ParentPath $InstallDir -ChildPath $PSScriptRoot) {
    throw "Installer script directory ('$PSScriptRoot') is inside InstallDir ('$InstallDir'). Run the installer from outside the target InstallDir."
}

$preExistingInstall = Test-Path -LiteralPath $InstallDir
$existingEntries = if ($preExistingInstall) { @(Get-ChildItem -LiteralPath $InstallDir -Force) } else { @() }
$hasInstalledExe = Test-Path -LiteralPath (Join-Path $InstallDir 'ModeTap.exe') -PathType Leaf
$receiptFile = Join-Path $InstallDir 'installation.json'
$hasModeTapReceipt = $false
if (Test-Path -LiteralPath $receiptFile -PathType Leaf) {
    try {
        $parsedReceipt = Get-Content -LiteralPath $receiptFile -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($parsedReceipt -and ($parsedReceipt.app -is [string]) -and $parsedReceipt.app.Equals('ModeTap', [System.StringComparison]::Ordinal)) {
            $hasModeTapReceipt = $true
        }
    } catch {}
}
$looksLikeModeTap = $hasInstalledExe -or $hasModeTapReceipt
if ($preExistingInstall -and $existingEntries.Count -gt 0 -and -not $looksLikeModeTap) {
    throw "Target InstallDir ('$InstallDir') is non-empty and does not contain an existing ModeTap installation. Choose a dedicated or empty directory."
}

if ($preExistingInstall -and [string]::IsNullOrWhiteSpace($envDataDir)) {
    $existingPortableMarker = Test-Path -LiteralPath (Join-Path $InstallDir 'portable') -PathType Leaf
    $existingLocalConfig = Test-Path -LiteralPath (Join-Path $InstallDir 'config.toml') -PathType Leaf
    if ($existingLocalConfig -and -not $existingPortableMarker) {
        throw "Existing installation at '$InstallDir' uses root-directory portable mode (config.toml beside ModeTap.exe). Set MODETAP_DATA_DIR or move config.toml into '$InstallDir\data' with a 'portable' marker before upgrading."
    }
    if ($existingPortableMarker -and -not $Portable) {
        throw "Existing installation at '$InstallDir' is in portable mode ('portable' marker present). Re-run with -Portable (or set MODETAP_DATA_DIR explicitly) instead of switching modes implicitly."
    }
    if (-not $existingPortableMarker -and $Portable -and $looksLikeModeTap) {
        throw "Existing installation at '$InstallDir' is a standard (non-portable) installation. Refusing to convert it to -Portable implicitly; install to a separate portable directory or migrate data manually."
    }
}

$sha = [System.Security.Cryptography.SHA256]::Create()
try {
    $fs = [System.IO.File]::OpenRead($BinaryPath)
    try {
        $binaryHash = ([System.BitConverter]::ToString($sha.ComputeHash($fs)) -replace '-', '').ToLowerInvariant()
    } finally {
        $fs.Dispose()
    }
} finally {
    $sha.Dispose()
}

$binaryInfo = Get-Item -LiteralPath $BinaryPath
$version = Resolve-ModeTapVersion -RepoRoot $repoRoot -BinaryInfo $binaryInfo
$commit = ''
try {
    $commit = (git -C $repoRoot rev-parse --short HEAD 2>$null).Trim()
} catch {}

$installedExe = Join-Path $InstallDir 'ModeTap.exe'
$oldExePath = Join-Path $InstallDir 'ModeTap.exe.old'
$pipeShortName = Get-ModeTapPipeShortName -PathText $pipeDataDir

Write-Output "ModeTap installer (v$version)"
Write-Output "  Binary     : $BinaryPath ($(([math]::Round($binaryInfo.Length / 1KB, 1))) KB, sha256=$binaryHash)"
Write-Output "  InstallDir : $InstallDir"
Write-Output "  DataDir    : $DataDir"

# 1. Detect live ModeTap.exe processes (both exact target path and external instances)
$normInstalledExe = Normalize-FsPath $installedExe
$allModeTapProcs = @(Get-CimInstance Win32_Process -Filter "Name = 'ModeTap.exe'")
$liveNativeProcs = @()
$otherModeTapProcs = @()
foreach ($proc in $allModeTapProcs) {
    if ($proc.ExecutablePath) {
        $procPath = Normalize-FsPath $proc.ExecutablePath
        if ($procPath.Equals($normInstalledExe, [System.StringComparison]::OrdinalIgnoreCase)) {
            $liveNativeProcs += $proc
            continue
        }
    }
    $otherModeTapProcs += $proc
}

$useHotSwap = $false
$oldPid = $null
$probe = Invoke-ModeTapPipe -PipeShortName $pipeShortName -JsonPayload '{"cmd":"get_state"}' -TimeoutMs 800
if ($null -ne $probe) {
    $isOk = ($probe.status -is [string]) -and $probe.status.Equals('ok', [System.StringComparison]::Ordinal)
    $pipePid = if ($isOk -and $probe.data -and ($null -ne $probe.data.pid)) { [int]$probe.data.pid } else { 0 }
    if ($liveNativeProcs.Count -eq 0) {
        $ownerDesc = if ($pipePid -gt 0) { "PID $pipePid" } else { "an active IPC server (status=$($probe.status))" }
        throw "Another ModeTap instance ($ownerDesc) is currently active on data directory '$DataDir' (\\.\pipe\$pipeShortName). Stop it or install to an isolated -Portable directory."
    } elseif ($liveNativeProcs.Count -eq 1 -and (Test-Path -LiteralPath $installedExe -PathType Leaf)) {
        $targetPid = [int]$liveNativeProcs[0].ProcessId
        if ($pipePid -gt 0 -and $pipePid -ne $targetPid) {
            throw "IPC pipe \\.\pipe\$pipeShortName is served by ModeTap PID $pipePid, not target PID $targetPid at '$installedExe'. Refusing upgrade due to instance/data-directory mismatch."
        }
        if ($pipePid -eq 0 -and $otherModeTapProcs.Count -gt 0) {
            throw "IPC pipe \\.\pipe\$pipeShortName answered without a verified PID (status=$($probe.status)) while $($otherModeTapProcs.Count) other ModeTap process(es) are running. Stop other instances before upgrading."
        }
        if (-not $ColdInstall -and $isOk -and $pipePid -eq $targetPid) {
            $useHotSwap = $true
            $oldPid = $targetPid
        }
    } else {
        $targetPids = @($liveNativeProcs | ForEach-Object { [int]$_.ProcessId })
        if ($pipePid -gt 0 -and ($targetPids -notcontains $pipePid)) {
            throw "IPC pipe \\.\pipe\$pipeShortName is served by external ModeTap PID $pipePid outside InstallDir ('$InstallDir'). Refusing upgrade due to instance/data-directory mismatch."
        }
        if ($pipePid -eq 0 -and $otherModeTapProcs.Count -gt 0) {
            throw "IPC pipe \\.\pipe\$pipeShortName answered without a verified PID (status=$($probe.status)) while $($otherModeTapProcs.Count) external ModeTap process(es) are running. Stop other instances before upgrading."
        }
    }
}

$upgradeMode = if ($useHotSwap) { 'hot_swap' } else { 'cold_install' }
Write-Output "  Mode       : $upgradeMode$(if ($oldPid) { " (live PID $oldPid via \\.\pipe\$pipeShortName)" } else { '' })"

$timestamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$backupDir = $null

if ($PSCmdlet.ShouldProcess($BackupRoot, 'Ensure backup directory')) {
    New-Item -ItemType Directory -Force -Path $BackupRoot | Out-Null
}
if (-not (Test-PathOverlap -ParentPath $InstallDir -ChildPath $DataDir)) {
    if ($PSCmdlet.ShouldProcess($DataDir, 'Ensure data directory')) {
        New-Item -ItemType Directory -Force -Path $DataDir | Out-Null
    }
}

$docsToCopy = @('README.md', 'README.zh-CN.md', 'LICENSE')
$managedFiles = @('ModeTap.exe', 'installation.json', 'portable', 'README.md', 'README.zh-CN.md', 'LICENSE')

if ($useHotSwap) {
    # Hot-swap path: keep live interactive-desktop ModeTap.exe running, rename it to .old, place new exe,
    # and ask the live process to spawn the new ModeTap.exe itself so it inherits the real interactive desktop.
    $existingManaged = @($managedFiles | Where-Object { Test-Path -LiteralPath (Join-Path $InstallDir $_) -PathType Leaf })
    if ($existingManaged.Count -gt 0) {
        $backupDir = Join-Path $BackupRoot "install-backup-$timestamp"
        if ($PSCmdlet.ShouldProcess($InstallDir, "Copy ModeTap files to rollback backup $backupDir")) {
            New-Item -ItemType Directory -Force -Path $backupDir | Out-Null
            foreach ($name in $existingManaged) {
                Copy-Item -LiteralPath (Join-Path $InstallDir $name) -Destination (Join-Path $backupDir $name) -Force
            }
        }
    }

    if (Test-Path -LiteralPath $oldExePath -PathType Leaf) {
        if ($PSCmdlet.ShouldProcess($oldExePath, 'Remove stale ModeTap.exe.old')) {
            Remove-Item -LiteralPath $oldExePath -Force
        }
    }

    if ($PSCmdlet.ShouldProcess($installedExe, "Rename running binary to $oldExePath")) {
        Move-Item -LiteralPath $installedExe -Destination $oldExePath -Force
    }

    if ($PSCmdlet.ShouldProcess($InstallDir, 'Copy new ModeTap.exe and documentation')) {
        Copy-Item -LiteralPath $BinaryPath -Destination $installedExe -Force
        if ($Portable) {
            $portableMarker = Join-Path $InstallDir 'portable'
            if (-not (Test-Path -LiteralPath $portableMarker -PathType Leaf)) {
                New-Item -ItemType File -Path $portableMarker -Force | Out-Null
            }
            New-Item -ItemType Directory -Force -Path $DataDir | Out-Null
        }
        foreach ($doc in $docsToCopy) {
            $srcDoc = Join-Path $repoRoot $doc
            if (Test-Path -LiteralPath $srcDoc -PathType Leaf) {
                Copy-Item -LiteralPath $srcDoc -Destination (Join-Path $InstallDir $doc) -Force
            }
        }
    }
} else {
    # Cold-install path: stop target processes, back up only ModeTap-managed files (preserving data\ and unrelated user files), place fresh files
    foreach ($proc in $liveNativeProcs) {
        if ($PSCmdlet.ShouldProcess("PID $($proc.ProcessId) ($($proc.Name))", 'Stop process')) {
            Stop-Process -Id $proc.ProcessId -Force -ErrorAction SilentlyContinue
        }
    }
    if ($liveNativeProcs.Count -gt 0 -and -not $WhatIfPreference) {
        Start-Sleep -Milliseconds 350
    }

    if ($preExistingInstall) {
        $coldManaged = @($managedFiles + 'ModeTap.exe.old' | Where-Object { Test-Path -LiteralPath (Join-Path $InstallDir $_) -PathType Leaf })
        if ($coldManaged.Count -gt 0) {
            $backupDir = Join-Path $BackupRoot "install-backup-$timestamp"
            if ($PSCmdlet.ShouldProcess($InstallDir, "Back up existing ModeTap files to $backupDir")) {
                New-Item -ItemType Directory -Force -Path $backupDir | Out-Null
                foreach ($name in $coldManaged) {
                    if ($Portable -and $name -eq 'portable') {
                        Copy-Item -LiteralPath (Join-Path $InstallDir $name) -Destination (Join-Path $backupDir $name) -Force
                    } else {
                        Move-Item -LiteralPath (Join-Path $InstallDir $name) -Destination (Join-Path $backupDir $name) -Force
                    }
                }
            }
        }
    }

    if ($PSCmdlet.ShouldProcess($InstallDir, 'Copy ModeTap.exe and documentation')) {
        New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
        Copy-Item -LiteralPath $BinaryPath -Destination $installedExe -Force
        if ($Portable) {
            $portableMarker = Join-Path $InstallDir 'portable'
            if (-not (Test-Path -LiteralPath $portableMarker)) {
                New-Item -ItemType File -Path $portableMarker -Force | Out-Null
            }
            New-Item -ItemType Directory -Force -Path $DataDir | Out-Null
        }
        foreach ($doc in $docsToCopy) {
            $srcDoc = Join-Path $repoRoot $doc
            if (Test-Path -LiteralPath $srcDoc) {
                Copy-Item -LiteralPath $srcDoc -Destination (Join-Path $InstallDir $doc) -Force
            }
        }
    }
}

# Create Start Menu (and optional Desktop) shortcuts
$startMenuLnk = Join-Path ([Environment]::GetFolderPath('Programs')) 'ModeTap.lnk'
$shortcuts = @($startMenuLnk)
if ($CreateDesktopShortcut) {
    $shortcuts += (Join-Path ([Environment]::GetFolderPath('Desktop')) 'ModeTap.lnk')
}

foreach ($lnk in $shortcuts) {
    if ($PSCmdlet.ShouldProcess($lnk, 'Create shortcut')) {
        $ws = New-Object -ComObject WScript.Shell
        $sc = $ws.CreateShortcut($lnk)
        $sc.TargetPath = $installedExe
        $sc.WorkingDirectory = $InstallDir
        $sc.IconLocation = "$installedExe,0"
        $sc.Description = 'ModeTap - CN/EN/Caps Switcher'
        $sc.Save()
    }
}

# Write installation.json receipt
$receiptPath = Join-Path $InstallDir 'installation.json'
$receipt = [ordered]@{
    app = 'ModeTap'
    version = $version
    installed_at = (Get-Date).ToString('o')
    upgrade_mode = $upgradeMode
    source_repo = $repoRoot
    source_commit = $commit
    install_dir = $InstallDir
    data_dir = $DataDir
    backup_dir = $backupDir
    binary = [ordered]@{
        path = $installedExe
        size_bytes = $binaryInfo.Length
        sha256 = $binaryHash
    }
    shortcuts = $shortcuts
}

if ($PSCmdlet.ShouldProcess($receiptPath, 'Write installation.json receipt')) {
    $receipt | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $receiptPath -Encoding UTF8
}

# Restart / Launch
if ($useHotSwap) {
    if (-not $NoLaunch) {
        if ($PSCmdlet.ShouldProcess("PID $oldPid via \\.\pipe\$pipeShortName", 'Trigger in-process self-hot-restart')) {
            $resp = Invoke-ModeTapPipe -PipeShortName $pipeShortName -JsonPayload '{"cmd":"restart_daemon"}' -TimeoutMs 1500
            if ($resp -and $resp.status -eq 'error') {
                throw "Failed to trigger hot-restart on PID $oldPid via \\.\pipe\$pipeShortName`: $($resp.message)"
            }

            $deadline = (Get-Date).AddSeconds(6)
            $newPid = $null
            while ((Get-Date) -lt $deadline) {
                Start-Sleep -Milliseconds 150
                $cur = Get-CimInstance Win32_Process -Filter "Name = 'ModeTap.exe'" | Where-Object {
                    $_.ProcessId -ne $oldPid -and $_.ExecutablePath -and (Normalize-FsPath $_.ExecutablePath).Equals($normInstalledExe, [System.StringComparison]::OrdinalIgnoreCase)
                } | Select-Object -First 1
                if ($cur) {
                    $check = Invoke-ModeTapPipe -PipeShortName $pipeShortName -JsonPayload '{"cmd":"get_state"}' -TimeoutMs 500
                    if ($check -and $check.status -eq 'ok' -and $check.data -and ([int]$check.data.pid -eq [int]$cur.ProcessId)) {
                        $newPid = [int]$cur.ProcessId
                        break
                    }
                }
            }

            if ($null -eq $newPid) {
                throw "Hot-restart timed out waiting for new ModeTap.exe PID to answer get_state (old PID was $oldPid)."
            }
            Write-Output "Hot-restart verified: old PID $oldPid -> new PID $newPid (stale .old exists: $(Test-Path -LiteralPath $oldExePath))"
        }
    }
} else {
    if (-not $NoLaunch -and $PSCmdlet.ShouldProcess($installedExe, 'Start ModeTap')) {
        Start-Process -FilePath $installedExe -WorkingDirectory $InstallDir
    }
}

Write-Output "Install complete. Receipt: $receiptPath"
if ($backupDir) {
    Write-Output "Rollback backup: $backupDir"
}
