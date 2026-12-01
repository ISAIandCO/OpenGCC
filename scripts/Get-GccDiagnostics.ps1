[CmdletBinding()]
param(
    [ValidateRange(0, 120)][int]$WatchSeconds = 0,
    [switch]$FirmwareSnapshot
)

$ErrorActionPreference = 'Stop'
$pc = Get-CimInstance Win32_ComputerSystem
$bios = Get-CimInstance Win32_BIOS
$cpu = @(Get-CimInstance Win32_Processor | Select-Object -ExpandProperty Name)
$firmwareReaders = @()
$firmwareReadError = $null
$classes = foreach ($name in 'GB_WMIACPI_Get', 'GB_WMIACPI_Set', 'GB_WMIACPI_Event') {
    $class = Get-CimClass -Namespace root/WMI -ClassName $name -ErrorAction SilentlyContinue
    if ($class) {
        $active = $null
        $instanceError = $null
        if ($name -ne 'GB_WMIACPI_Event') {
            try {
                $instances = @(Get-CimInstance -Namespace root/WMI -ClassName $name -Filter 'Active = TRUE' -ErrorAction Stop)
                $active = $instances.Count
                if ($name -eq 'GB_WMIACPI_Get') { $firmwareReaders = $instances }
            } catch {
                $instanceError = $_.Exception.Message
                if ($name -eq 'GB_WMIACPI_Get') { $firmwareReadError = $instanceError }
            }
        }
        [pscustomobject]@{
            Name = $class.CimClassName
            ActiveInstances = $active
            InstanceError = $instanceError
            Methods = @($class.CimClassMethods | ForEach-Object Name | Sort-Object)
        }
    }
}
$report = [ordered]@{
    Schema = 'OpenGCC.Diagnostics/2'
    Manufacturer = $pc.Manufacturer
    Model = $pc.Model
    BIOS = $bios.SMBIOSBIOSVersion
    CPU = $cpu
    KeyboardHidIds = @(Get-CimInstance Win32_PnPEntity -Filter "PNPClass = 'HIDClass'" |
        ForEach-Object { if ($_.PNPDeviceID -match '(?i)VID_(1044|0414)&PID_[0-9a-f]{4}') { $Matches[0] } } |
        Sort-Object -Unique)
    Windows = [Environment]::OSVersion.Version.ToString()
    Classes = @($classes)
    Events = @()
}
if ($FirmwareSnapshot) {
    $snapshot = [ordered]@{
        ReadError = $firmwareReadError
        Values = [ordered]@{}
        MethodErrors = [ordered]@{}
        FanCurve = @()
    }
    if ($firmwareReaders.Count -ne 1) {
        if (!$snapshot.ReadError) { $snapshot.ReadError = 'Expected one active GB_WMIACPI_Get instance.' }
    } else {
        $reader = $firmwareReaders[0]
        $methods = @(
            'getCpuTemp', 'getGpuTemp1', 'getRpm1', 'getRpm2', 'GetCPUFanDuty', 'GetGPUFanDuty',
            'GetAutoFanStatus', 'GetStepFanStatus', 'GetFixedFanStatus', 'GetFixedFanSpeed',
            'GetNvThermalTarget', 'GetDynamicBoostStatus', 'GetAIBoostStatus', 'GetEcValueBoostStatus',
            'GetChargePolicy', 'GetChargeStop', 'GetBrightness', 'GetTouchPad'
        )
        foreach ($method in $methods) {
            try {
                $response = Invoke-CimMethod -InputObject $reader -MethodName $method -ErrorAction Stop
                $snapshot.Values[$method] = $response.Data
            } catch {
                $snapshot.MethodErrors[$method] = $_.Exception.Message
            }
        }
        $snapshot.FanCurve = @(for ($index = 0; $index -lt 15; $index++) {
            try {
                $response = Invoke-CimMethod -InputObject $reader -MethodName GetFanIndexValue -Arguments @{ Index = [byte]$index } -ErrorAction Stop
                [pscustomobject]@{
                    Index = $index
                    Temperature = $response.Temperture
                    Duty = $response.Value
                    Error = $null
                }
            } catch {
                [pscustomobject]@{ Index = $index; Temperature = $null; Duty = $null; Error = $_.Exception.Message }
            }
        })
    }
    $report.FirmwareSnapshot = $snapshot
}
if ($WatchSeconds -gt 0 -and $classes.Name -contains 'GB_WMIACPI_Event') {
    $subscription = 'OpenGCC-' + [guid]::NewGuid().ToString('N')
    $registered = $false
    try {
        Register-CimIndicationEvent -Namespace root/WMI -ClassName GB_WMIACPI_Event -SourceIdentifier $subscription | Out-Null
        $registered = $true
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
    } catch {
        $report.EventReadError = $_.Exception.Message
    } finally {
        if ($registered) {
            Unregister-Event -SourceIdentifier $subscription
            Remove-Event -SourceIdentifier $subscription -ErrorAction SilentlyContinue
        }
    }
}
[pscustomobject]$report | ConvertTo-Json -Depth 6
