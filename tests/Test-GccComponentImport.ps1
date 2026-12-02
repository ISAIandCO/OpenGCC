[CmdletBinding()]
param([Parameter(Mandatory)][string]$Notebook)

$ErrorActionPreference = 'Stop'
$package = (Resolve-Path -LiteralPath $Notebook).Path
$importer = Join-Path $PSScriptRoot '../scripts/Import-GccComponents.ps1'
$originalData = $env:LOCALAPPDATA
$tempRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
$testData = Join-Path $tempRoot ('OpenGCC-import-test-' + [guid]::NewGuid().ToString('N'))

# Use the genuine package with a local transport so the cache-miss path runs offline.
function Invoke-WebRequest {
    param([switch]$UseBasicParsing, $Uri, $MaximumRedirection, $TimeoutSec, $OutFile)
    if ($Uri -notlike 'https://mb.download.gigabyte.com/*/GBT_Notebook_26.08.28.01.exe') {
        throw "Unexpected download URL: $Uri"
    }
    $downloads.Add($Uri)
    Copy-Item -LiteralPath $package -Destination $OutFile
}

try {
    $env:LOCALAPPDATA = $testData
    $downloads = [Collections.Generic.List[string]]::new()
    & $importer -DirectNotebook -ColorOnly -Archive $package -PanelId SHP155D
    if (@(Get-ChildItem $testData -Recurse -Filter acpimof.dll).Count -ne 0 -or
        @(Get-ChildItem $testData -Recurse -Filter '*.icm').Count -ne 4) { throw 'Color-only import included the wrong files' }
    & $importer -DirectNotebook -Archive $package -SkipColor
    foreach ($panel in 'BOE08B3', 'SHP155D') {
        $before = $downloads.Count
        $required = if ($panel -eq 'SHP155D') { 0 } else { 1 }
        & $importer -DirectNotebook -PanelId $panel
        $profiles = @(Get-ChildItem -LiteralPath (Join-Path $testData "OpenGCC/color/$panel") -Filter '*.icm')
        $expected = if ($panel -eq 'SHP155D') { 4 } else { 3 }
        if ($profiles.Count -ne $expected -or $downloads.Count -ne $before + $required) { throw "Incomplete import for $panel" }
        & $importer -DirectNotebook -PanelId $panel
        if ($downloads.Count -ne $before + $required) { throw "Unnecessary download for $panel" }
        [IO.File]::WriteAllText($profiles[0].FullName, 'damaged')
        & $importer -DirectNotebook -PanelId $panel
        if ($downloads.Count -ne $before + $required + 1 -or (Get-Item $profiles[0].FullName).Length -lt 128) {
            throw "Damaged profile was not restored for $panel"
        }
    }
    $before = $downloads.Count
    & $importer -DirectNotebook -PanelId ZZZ0000
    & $importer -DirectNotebook -PanelId ZZZ0000
    if ($downloads.Count -ne $before + 1) { throw 'Repeated download for an absent panel profile' }
    Write-Output 'MOF-only import, panel changes, complete cache, absent panel and corrupt profile recovery passed.'
} finally {
    $env:LOCALAPPDATA = $originalData
    if ([IO.Path]::GetDirectoryName($testData) -eq $tempRoot.TrimEnd('\', '/') -and [IO.Directory]::Exists($testData)) {
        Remove-Item -LiteralPath $testData -Recurse -Force
    }
}
