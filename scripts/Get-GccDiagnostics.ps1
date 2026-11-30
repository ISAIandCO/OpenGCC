[CmdletBinding()]
param([ValidateRange(0, 120)][int]$WatchSeconds = 0)

$ErrorActionPreference = 'Stop'
$pc = Get-CimInstance Win32_ComputerSystem
$bios = Get-CimInstance Win32_BIOS
$classes = foreach ($name in 'GB_WMIACPI_Get', 'GB_WMIACPI_Set', 'GB_WMIACPI_Event') {
    $class = Get-CimClass -Namespace root/WMI -ClassName $name -ErrorAction SilentlyContinue
    if ($class) {
        [pscustomobject]@{
            Name = $class.CimClassName
            Methods = @($class.CimClassMethods | ForEach-Object Name | Sort-Object)
        }
    }
}
$report = [ordered]@{
    Schema = 'OpenGCC.Diagnostics/1'
    Manufacturer = $pc.Manufacturer
    Model = $pc.Model
    BIOS = $bios.SMBIOSBIOSVersion
    Windows = [Environment]::OSVersion.Version.ToString()
    Classes = @($classes)
    Events = @()
}
if ($WatchSeconds -gt 0 -and $classes.Name -contains 'GB_WMIACPI_Event') {
    $subscription = 'OpenGCC-' + [guid]::NewGuid().ToString('N')
    Register-CimIndicationEvent -Namespace root/WMI -ClassName GB_WMIACPI_Event -SourceIdentifier $subscription | Out-Null
    try {
        $deadline = [DateTime]::UtcNow.AddSeconds($WatchSeconds)
        while ([DateTime]::UtcNow -lt $deadline) {
            $pending = Wait-Event -SourceIdentifier $subscription -Timeout 1
            if ($pending) {
                $data = $pending.SourceEventArgs.NewEvent.Data
                if ($null -ne $data -and $data.Count -eq 4) {
                    $report.Events += [pscustomobject]@{ TimeUtc = $pending.TimeGenerated.ToUniversalTime().ToString('o'); Data = @($data) }
                }
                Remove-Event -EventIdentifier $pending.EventIdentifier
            }
        }
    } finally {
        Unregister-Event -SourceIdentifier $subscription
        Remove-Event -SourceIdentifier $subscription -ErrorAction SilentlyContinue
    }
}
[pscustomobject]$report | ConvertTo-Json -Depth 6
