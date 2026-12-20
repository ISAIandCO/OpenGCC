# Disposable hosted Windows runner only. Never remove an existing installation.
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or
    (Get-Service OpenGCCHardware -ErrorAction SilentlyContinue) -or
    (Test-Path "$env:ProgramFiles\OpenGCC Hardware Service") -or
    (Get-CimInstance Win32_ComputerSystem).Manufacturer -like '*GIGABYTE*') {
    throw 'This rehearsal requires a clean GitHub-hosted Windows image.'
}
$next = (Resolve-Path 'dist/verify/OpenGCC.Hardware.msi').Path
function Invoke-ServicePackage([string]$Action, [string]$Package) {
    $child = Start-Process msiexec.exe -ArgumentList "$Action ""$Package"" /qn /norestart" -WindowStyle Hidden -Wait -PassThru
    if ($child.ExitCode -ne 0) {throw "Windows Installer failed ($($child.ExitCode))"}
    if ($Action -eq '/x') {
        if (Get-Service OpenGCCHardware -ErrorAction SilentlyContinue) {throw 'Service still registered'}
        return
    }
    $service = Get-CimInstance Win32_Service -Filter "Name='OpenGCCHardware'"
    $binary = "$env:ProgramFiles\OpenGCC Hardware Service\OpenGCC.Hardware.exe"
    $expected = Join-Path (Split-Path $Package) 'OpenGCC.Backend.exe'
    if ($service.State -ne 'Running' -or $service.StartMode -ne 'Auto' -or
        (Get-FileHash $binary).Hash -ne (Get-FileHash $expected).Hash) {throw 'Service verification failed'}
    foreach ($class in 'OpenGCC_SE4_Get','OpenGCC_SE4_Set','OpenGCC_SE4_Event') {
        Get-CimClass -Namespace root/WMI -ClassName $class -ErrorAction Stop | Out-Null
    }
}
$versions = [ordered]@{
    '0.5.4' = 'd00a234cf6786690bdf31eaf5294599553f058e0c0cd939d7860b560c2ccefe8'
    '0.5.3' = '82126300cb1739338330ff0f52c71dd9554a8d09dfd326cfa289b3de51e1525e'
    '0.5.2' = 'a60d18e353af3e32153d3a3a6c3810927770c7de66279a5ee388a330da70b9a9'
    '0.5.1' = '97a9042e01b0ddcb9b5f56ff52eb0be36f2dfb5e6d452834569be568534aeff7'
    '0.4.6' = 'feb9754d50a50481e10718fb6870cba1f3c1c61433b6ca37b61465127ff75f1d'
    '0.5.0' = '7563f6132ba242661712e0945f2b02b8d0102f175554fc9f03ee0c6e446bb1f5'
}
foreach ($version in $versions.Keys) {
    Write-Host "Checking upgrade and return to $version"
    $old = Join-Path $env:RUNNER_TEMP "opengcc-prior-$version"
    $archive = "$old.zip"
    Invoke-WebRequest "https://github.com/ISAIandCO/OpenGCC/releases/download/v$version/OpenGCC-windows-x64.zip" -OutFile $archive
    if ((Get-FileHash $archive).Hash -ne $versions[$version]) {throw 'Unexpected previous release'}
    Expand-Archive $archive $old
    $previous = Join-Path $old 'OpenGCC.Hardware.msi'
    Invoke-ServicePackage /i $previous
    Invoke-ServicePackage /i $next
    Invoke-ServicePackage /fa $next
    Invoke-ServicePackage /x $next
    Invoke-ServicePackage /i $previous
    Invoke-ServicePackage /x $previous
}
