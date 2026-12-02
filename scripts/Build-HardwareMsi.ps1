[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Backend,
    [Parameter(Mandatory)][string]$Destination,
    [Parameter(Mandatory)][version]$Version
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$output = Join-Path $root 'target\hardware-msi'
$object = Join-Path $output 'obj\'
$source = (Resolve-Path -LiteralPath $Backend).Path
& dotnet build (Join-Path $PSScriptRoot 'HardwareService.wixproj') -c Release -o $output "-p:BaseIntermediateOutputPath=$object" "-p:BackendPath=$source" "-p:ProductVersion=$Version" | Out-Host
if ($LASTEXITCODE) { throw "Hardware service MSI build failed ($LASTEXITCODE)." }
Copy-Item -LiteralPath (Join-Path $output 'OpenGCC.Hardware.msi') -Destination $Destination -Force
