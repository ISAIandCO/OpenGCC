[CmdletBinding(DefaultParameterSetName = 'Extract')]
param(
    [Parameter(ParameterSetName = 'Extract')][string]$Archive,
    [Parameter(ParameterSetName = 'Extract')][switch]$DirectNotebook,
    [Parameter(ParameterSetName = 'Extract')][string]$SevenZip,
    [Parameter(ParameterSetName = 'Extract')][ValidatePattern('^[A-Za-z]{3}[0-9A-Fa-f]{4}$')][string]$PanelId,
    [Parameter(ParameterSetName = 'Extract')][switch]$ColorOnly,
    [Parameter(ParameterSetName = 'Extract')][switch]$SkipColor,
    [Parameter(Mandatory, ParameterSetName = 'Install')][string]$InstallWmi,
    [Parameter(Mandatory, ParameterSetName = 'Remove')][switch]$RemoveWmi
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$zipHash = 'c10e010144a25f3649ecd70f391c98c4fc29ee4b9ae25f1299a43d07a71e3d8e'
$notebookHash = '3da0074fd16f09baac74242efc2fc086410cbfb00c04aac1450b5c5f58d42943'
$mofHash = 'e311eecdaf0ba7a5d041390c784528f6d3227d77958e1cc9497d1bf9a392db62'
$outerName = 'GIGABYTE Control Center_2026_OCT_release_All_Setup_26.11.19.01.exe'
$notebookName = 'GBT_Notebook_26.08.28.01.exe'
$version = '26.11.19.01'

function Assert-Hash([string]$File, [string]$Expected) {
    if ((Get-FileHash -LiteralPath $File -Algorithm SHA256).Hash -ne $Expected) {
        throw "Unexpected SHA-256: $File"
    }
}

function Assert-Windows {
    if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {
        throw 'This operation requires Windows.'
    }
}

if ($PSCmdlet.ParameterSetName -ne 'Extract') {
    Assert-Windows
    if (-not [Environment]::Is64BitProcess) { throw 'Use 64-bit PowerShell.' }
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Run this command from an elevated PowerShell session.'
    }
    $service = 'HKLM:\SYSTEM\CurrentControlSet\Services\WmiAcpi'
    $programFiles = [Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFiles)
    $managed = Join-Path $programFiles 'OpenGCC\AORUS-WMI'
    $destination = Join-Path $managed 'acpimof.dll'
    $current = Get-ItemPropertyValue -Path $service -Name 'MofImagePath' -ErrorAction SilentlyContinue
    if ($RemoveWmi) {
        if ($current -ne $destination) { throw 'Windows is not using the WMI schema installed by this script.' }
        Remove-ItemProperty -Path $service -Name 'MofImagePath'
        Write-Output 'Reboot Windows to complete removal of the OpenGCC WMI registration.'
        return
    }

    $computer = Get-CimInstance Win32_ComputerSystem
    $model = ($computer.Model -replace '\s+', ' ').Trim()
    $knownAlias = $false
    if ($model -eq 'AORUS 5 SE') {
        $bios = (Get-CimInstance Win32_BIOS).SMBIOSBIOSVersion.Trim()
        $cpu = @(Get-CimInstance Win32_Processor | Select-Object -ExpandProperty Name)
        $knownAlias = $bios -in @('FB0E', 'FB0F') -and
            $cpu.Count -eq 1 -and $cpu[0] -match '(?<![\w-])i7-12700H(?![\w-])'
    }
    if (($model -ne 'AORUS 5 SE4' -and -not $knownAlias) -or
        $computer.Manufacturer.Trim() -notin @('GIGABYTE', 'GIGABYTE Technology Co., Ltd.')) {
        throw 'This schema registration is restricted to GIGABYTE AORUS 5 SE4.'
    }
    $provider = Get-CimInstance -Namespace root/WMI -ClassName GB_WMIACPI_Get -ErrorAction SilentlyContinue
    if (@($provider | Where-Object Active).Count -eq 1) {
        Write-Output 'An active Gigabyte ACPI WMI provider is already available.'
        return
    }
    $legacyOemPath = Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::Windows)) 'SysWOW64\acpimof.dll'
    $staleLegacy = $current -eq $legacyOemPath -and -not (Test-Path -LiteralPath $legacyOemPath)
    if ($null -ne $current -and $current -ne $destination -and -not $staleLegacy) {
        throw 'WmiAcpi already has a system-wide MOF path. The current registration was preserved.'
    }
    foreach ($directory in @((Split-Path -Parent $managed), $managed)) {
        [IO.Directory]::CreateDirectory($directory) | Out-Null
        if ((Get-Item -LiteralPath $directory -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Unexpected reparse point: $directory"
        }
    }
    if (Test-Path -LiteralPath $destination) {
        if ((Get-Item -LiteralPath $destination -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Unexpected reparse point: $destination"
        }
        Assert-Hash $destination $mofHash
    } else {
        $inputFile = (Resolve-Path -LiteralPath $InstallWmi).Path
        $sourceStream = [IO.File]::Open($inputFile, 'Open', 'Read', 'Read')
        try {
            if ($sourceStream.Length -ne 33328 -or (Get-FileHash -InputStream $sourceStream -Algorithm SHA256).Hash -ne $mofHash) {
                throw 'Unexpected SHA-256 for the extracted ACPI schema.'
            }
            $sourceStream.Position = 0
            $staged = Join-Path $managed ('acpimof-' + [guid]::NewGuid().ToString('N') + '.dll')
            try {
                $outputStream = [IO.File]::Open($staged, 'CreateNew', 'Write', 'None')
                try { $sourceStream.CopyTo($outputStream) } finally { $outputStream.Dispose() }
                Assert-Hash $staged $mofHash
                if ((Get-AuthenticodeSignature -LiteralPath $staged).Status -ne 'Valid') {
                    throw 'The extracted MOF resource does not have a valid Authenticode signature.'
                }
                [IO.File]::Move($staged, $destination)
            } finally {
                [IO.File]::Delete($staged)
            }
        } finally {
            $sourceStream.Dispose()
        }
    }
    New-ItemProperty -Path $service -Name 'MofImagePath' -PropertyType ExpandString -Value $destination -Force | Out-Null
    Write-Output 'Reboot Windows, then use Recheck in OpenGCC.'
    return
}

if (-not $SevenZip) {
    $command = Get-Command 7z.exe, 7zz, 7z -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($command) { $SevenZip = $command.Source }
}
if (-not $SevenZip) { throw 'Install 7-Zip or supply -SevenZip with the path to 7z.exe.' }
$SevenZip = (Resolve-Path -LiteralPath $SevenZip).Path

function Expand-Selected([string]$File, [string]$To, [string[]]$Names) {
    & $SevenZip x -y "-o$To" $File @Names | Out-Null
    if ($LASTEXITCODE -gt 1) { throw "7-Zip could not extract $File ($LASTEXITCODE)." }
}

if (-not $PanelId -and -not $SkipColor) {
    Assert-Windows
    $internal = @(Get-CimInstance -Namespace root/WMI -ClassName WmiMonitorConnectionParams |
        Where-Object { $_.Active -and $_.VideoOutputTechnology -in @(6, 11, 13, 2147483648) } |
        ForEach-Object { if ($_.InstanceName -match '^DISPLAY\\([A-Z]{3}[0-9A-F]{4})\\') { $Matches[1] } } |
        Sort-Object -Unique)
    if ($internal.Count -eq 1) { $PanelId = $internal[0] }
    else { Write-Warning 'Could not identify one internal display. Supply its EDID model ID with -PanelId to extract its colors.' }
}
$localData = if ($env:LOCALAPPDATA) { $env:LOCALAPPDATA } else { throw 'LOCALAPPDATA is required.' }
$root = Join-Path $localData 'OpenGCC'
$hardwareDir = Join-Path $root "vendor/$version"
$mof = Join-Path $hardwareDir 'acpimof.dll'
$colorDir = if ($PanelId -and -not $SkipColor) { Join-Path $root "color/$PanelId" }
$inventory = if ($colorDir) { Join-Path $hardwareDir "$PanelId-profiles.txt" }

function Test-ColorCache {
    if (-not $colorDir) { return $true }
    if (-not (Test-Path -LiteralPath $inventory -PathType Leaf)) { return $false }
    $entries = @(Get-Content -LiteralPath $inventory -Encoding ASCII)
    if ($entries.Count -eq 1 -and $entries[0] -eq 'no OEM profiles') { return $true }
    if ($entries.Count -lt 2 -or $entries[-1] -ne 'complete') { return $false }
    foreach ($entry in $entries[0..($entries.Count - 2)]) {
        if ($entry -notmatch '^(D(?:5800|6000|6500|6800)\.icm) ([0-9A-F]{64})$') { return $false }
        $profile = Join-Path $colorDir $Matches[1]
        if (-not (Test-Path -LiteralPath $profile -PathType Leaf) -or
            (Get-FileHash -LiteralPath $profile -Algorithm SHA256).Hash -ne $Matches[2]) { return $false }
    }
    return $true
}

if ($ColorOnly -and !$colorDir) { return }
if ($DirectNotebook -and -not $Archive -and (Test-ColorCache) -and
    ($ColorOnly -or ((Test-Path -LiteralPath $mof -PathType Leaf) -and (Get-FileHash -LiteralPath $mof).Hash -eq $mofHash))) {
    if ($colorDir -and (Test-Path -LiteralPath $colorDir -PathType Container)) { Write-Output "Panel $PanelId profiles: $colorDir" }
    if (!$ColorOnly) { Write-Output "ACPI schema: $mof" }
    return
}
$temp = Join-Path ([IO.Path]::GetTempPath()) ('OpenGCC-' + [guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory($temp) | Out-Null
try {
    if ($DirectNotebook) {
        $notebook = $Archive
        if (-not $notebook) {
            $notebook = Join-Path $temp $notebookName
            [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
            Invoke-WebRequest -UseBasicParsing -Uri "https://mb.download.gigabyte.com/FileList/Swhttp/LiveUpdate4/GCC/GBT_Notebook/$notebookName" `
                -MaximumRedirection 0 -TimeoutSec 600 -OutFile $notebook
        }
        $notebook = (Resolve-Path -LiteralPath $notebook).Path
    } else {
        if (-not $Archive) {
            $Archive = Join-Path $temp 'GCC.zip'
            Invoke-WebRequest -UseBasicParsing -Uri "https://download.gigabyte.com/FileList/Utility/GCC_$version.zip" -OutFile $Archive
        }
        $Archive = (Resolve-Path -LiteralPath $Archive).Path
        Assert-Hash $Archive $zipHash
        Expand-Selected $Archive $temp @($outerName)
        $outer = Join-Path $temp $outerName
        Expand-Selected $outer $temp @($notebookName)
        $notebook = Join-Path $temp $notebookName
    }
    Assert-Hash $notebook $notebookHash
    $names = @()
    if (!$ColorOnly) { $names += 'acpimof.dll' }
    if ($PanelId -and -not $SkipColor) {
        $PanelId = $PanelId.ToUpperInvariant()
        $names += "color/15/$PanelId/D5800.icm", "color/15/$PanelId/D6000.icm",
                  "color/15/$PanelId/D6500.icm", "color/15/$PanelId/D6800.icm"
    }
    Expand-Selected $notebook $temp $names
    $source = Join-Path $temp 'acpimof.dll'
    if (!$ColorOnly) { Assert-Hash $source $mofHash }
    [IO.Directory]::CreateDirectory($hardwareDir) | Out-Null
    if ($PanelId -and -not $SkipColor) {
        $profileSource = Join-Path $temp "color/15/$PanelId"
        $profiles = @(if (Test-Path -LiteralPath $profileSource) {
            Get-ChildItem -LiteralPath $profileSource -File -Filter 'D*.icm'
        })
        if ($profiles.Count -gt 0) {
            [IO.Directory]::CreateDirectory($colorDir) | Out-Null
            $entries = foreach ($profile in $profiles) {
                Copy-Item -LiteralPath $profile.FullName -Destination $colorDir -Force
                $profile.Name + ' ' + (Get-FileHash -LiteralPath $profile.FullName -Algorithm SHA256).Hash
            }
            Set-Content -LiteralPath $inventory -Value (@($entries) + 'complete') -Encoding ASCII
            Write-Output "Panel $PanelId profiles: $colorDir"
        } else {
            Set-Content -LiteralPath $inventory -Value 'no OEM profiles' -Encoding ASCII
            Write-Warning "The notebook package has no matching 15-inch color profiles for $PanelId."
        }
    }
    if (!$ColorOnly) { Copy-Item -LiteralPath $source -Destination $mof -Force }
    if (!$ColorOnly) { Write-Output "ACPI schema: $mof" }
} finally {
    $item = Get-Item -LiteralPath $temp -Force -ErrorAction SilentlyContinue
    if ($item -and $item.Parent.FullName -eq [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\','/') -and
        $item.Name -match '^OpenGCC-[0-9a-f]{32}$' -and !($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        Remove-Item -LiteralPath $item.FullName -Recurse -Force
    }
}
