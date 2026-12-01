[CmdletBinding()]
param([switch]$Uninstall)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$programs = (New-Item -ItemType Directory -Path (Join-Path $env:LOCALAPPDATA 'Programs') -Force).FullName
$destination = Join-Path $programs 'OpenGCC'
$app = Join-Path $destination 'OpenGCC.exe'
$marker = '.opengcc-install'
$signature = 'OpenGCC per-user installation v1'
$shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'OpenGCC.lnk'
$shell = New-Object -ComObject WScript.Shell
$lockPath = Join-Path $programs '.OpenGCC-install.lock'
$lock = [IO.File]::Open($lockPath, 'OpenOrCreate', 'Write', 'None')

function Get-InstallDirectory([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force
    if (!$item.PSIsContainer -or $item.Parent.FullName -ne $programs -or
        ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 -or
        !(Test-Path -LiteralPath (Join-Path $item.FullName $marker) -PathType Leaf) -or
        (Get-Content -LiteralPath (Join-Path $item.FullName $marker) -Raw).Trim() -ne $signature) {
        throw "Folder is not managed by this installer: $Path"
    }
    $item.FullName
}

try {
    $installed = if (Test-Path -LiteralPath $destination) { Get-InstallDirectory $destination }
    $running = Get-Process -Name 'OpenGCC', 'OpenGCC.Backend' -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -and $_.Path.StartsWith("$destination\", [StringComparison]::OrdinalIgnoreCase) }
    if ($running) { throw 'Exit OpenGCC from its tray icon before changing the installation.' }

    $link = $shell.CreateShortcut($shortcut)
    $linkExists = Test-Path -LiteralPath $shortcut
    $ownedLink = $linkExists -and $link.TargetPath -eq $app
    if ($Uninstall) {
        if ($installed) { Remove-Item -LiteralPath $installed -Recurse -Force }
        if ($ownedLink) { Remove-Item -LiteralPath $shortcut }
        $run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
        $runValues = Get-ItemProperty -LiteralPath $run -ErrorAction SilentlyContinue
        $entry = if ($runValues) { $runValues.PSObject.Properties['OpenGCC'] }
        if ($entry -and $entry.Value -match ('^"' + [regex]::Escape($app) + '"(?:\s|$)')) {
            Remove-ItemProperty -LiteralPath $run -Name OpenGCC
        }
        Write-Output 'OpenGCC application files removed.'
        return
    }

    if ($linkExists -and !$ownedLink) { throw "Start menu shortcut already points elsewhere: $shortcut" }
    $bundle = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
    if ($bundle -eq $destination -or !(Test-Path -LiteralPath (Join-Path $bundle 'OpenGCC.exe') -PathType Leaf) -or
        !(Test-Path -LiteralPath (Join-Path $bundle 'OpenGCC.Backend.exe') -PathType Leaf)) {
        throw 'Run this installer from the extracted OpenGCC release bundle.'
    }

    $transaction = [guid]::NewGuid().ToString('N')
    $stage = (New-Item -ItemType Directory -Path (Join-Path $programs "OpenGCC-next-$transaction")).FullName
    Set-Content -LiteralPath (Join-Path $stage $marker) -Encoding ascii -Value $signature
    $backup = Join-Path $programs "OpenGCC-backup-$transaction"
    $moved = $false
    try {
        Get-ChildItem -LiteralPath $bundle -Force | Where-Object Name -ne $marker |
            Copy-Item -Destination $stage -Recurse -Force
        if ($installed) { Move-Item -LiteralPath $installed -Destination $backup }
        Move-Item -LiteralPath (Get-InstallDirectory $stage) -Destination $destination
        $moved = $true
        if (!$ownedLink) {
            $link.TargetPath = $app
            $link.WorkingDirectory = $destination
            $link.Save()
        }
    } catch {
        if ($moved) { Remove-Item -LiteralPath (Get-InstallDirectory $destination) -Recurse -Force }
        if (Test-Path -LiteralPath $backup) { Move-Item -LiteralPath (Get-InstallDirectory $backup) -Destination $destination }
        throw
    } finally {
        if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath (Get-InstallDirectory $stage) -Recurse -Force }
    }
    if (Test-Path -LiteralPath $backup) { Remove-Item -LiteralPath (Get-InstallDirectory $backup) -Recurse -Force }
    Write-Output $app
} finally {
    $lock.Dispose()
    Remove-Item -LiteralPath $lockPath -Force -ErrorAction SilentlyContinue
}
