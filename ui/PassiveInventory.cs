using System.Buffers.Binary;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.RegularExpressions;

namespace OpenGCC;

internal sealed class PassiveReport
{
    internal const string Schema = "OpenGCC.Compatibility/1";
    internal const int MaximumBytes = 128 * 1024;
    private static readonly JsonSerializerOptions Formatting = new() { WriteIndented = true };

    // Values are bounded codes, numeric data, and model-level hardware identifiers.
    // Unknown properties and arbitrary strings are discarded on collection and import.
    private static readonly Dictionary<string, string> Fields = new()
    {
        ["capturedUtcDay"] = @"20[0-9]{2}-[0-9]{2}-[0-9]{2}",
        ["windowsBuild"] = @"[0-9]{1,6}\.[0-9]{1,6}\.[0-9]{1,6}",
        ["appVersion"] = @"[0-9]{1,5}(\.[0-9]{1,5}){2,3}",
        ["manufacturer"] = @"GIGABYTE|AORUS",
        ["model"] = @"AORUS (5|15) (SE|SE4|KE4|XE4)",
        ["sku"] = @"RX5MSE",
        ["board"] = @"AORUS 5 (SE|SE4|KE4|XE4)",
        ["bios"] = @"FB[0-9A-F]{2}",
        ["ecSmbios"] = @"[0-9]{1,3}\.[0-9]{1,3}",
        ["ecCim"] = @"[0-9]{1,3}\.[0-9]{1,3}",
        ["cpu"] = @"I7-12700H",
        ["gpuPci"] = @"VEN_[0-9A-F]{4}&DEV_[0-9A-F]{4}(&SUBSYS_[0-9A-F]{8})?",
        ["gpuDriver"] = @"VEN_[0-9A-F]{4}&DEV_[0-9A-F]{4}(&SUBSYS_[0-9A-F]{8})?@[0-9]{1,6}(\.[0-9]{1,6}){2,3}(@20[0-9]{2}-[0-9]{2}-[0-9]{2})?",
        ["activePanel"] = @"[A-Z]{3}[0-9A-F]{4}",
        ["currentBrightnessPercent"] = @"100|[0-9]{1,2}",
        ["hid"] = @"VID_[0-9A-F]{4}&PID_[0-9A-F]{4}(&REV_[0-9A-F]{4})?(&MI_[0-9A-F]{2})?(&COL[0-9A-F]{2})?",
        ["npcfPnp"] = @"ok|error|absent",
        ["service"] = @"running|stopped|present|absent",
        ["supply"] = @"ac|dc",
        ["batteryPercent"] = @"100|[0-9]{1,2}",
        ["batteryDesignMwh"] = @"[0-9]{1,7}",
        ["batteryFullMwh"] = @"[0-9]{1,7}",
        ["plan"] = @"balanced|performance|saver|custom",
        ["cimDimms"] = @"[0-9]{1,7}/[0-9]{1,5}/[0-9]{1,5}",
        ["smbiosDimms"] = @"[0-9]{1,7}/[0-9]{1,5}/[0-9]{1,5}",
        ["memoryTotalMiB"] = @"[0-9]{1,9}",
        ["memoryAvailableMiB"] = @"[0-9]{1,9}",
        ["committedMiB"] = @"[0-9]{1,9}",
        ["commitLimitMiB"] = @"[0-9]{1,9}",
        ["pagesInputPerSecond"] = @"[0-9]{1,12}",
        ["disk"] = @"[0-9]{1,10}/[0-9A-F]{2}",
        ["cameraPnp"] = @"ok|error|absent",
        ["audioCaptureEndpoints"] = @"[0-9]{1,3}",
        ["bluetoothPnp"] = @"ok|error|absent",
        ["restartPending"] = @"yes|no",
        ["systemVolumeProtection"] = @"on|off",
        ["eventCounts"] = @"(whea|display|storage|unexpected-restart)/[0-9]{1,4}",
        ["events"] = @"(whea|display|storage|unexpected-restart)/20[0-9]{2}-[0-9]{2}-[0-9]{2}/[0-9]{1,5}",
        ["provider"] = @"ok|partial|unavailable|timeout|legacy",
        ["eventLog"] = @"ok|unavailable|bounded",
        ["dsdtSha256"] = @"[a-f0-9]{64}",
        ["acpiSsdtCount"] = @"[0-9]{1,4}",
    };
    private static readonly HashSet<string> Lists =
    [
        "gpuPci", "gpuDriver", "activePanel", "hid", "cimDimms", "smbiosDimms",
        "disk", "eventCounts", "events"
    ];

    private readonly SortedDictionary<string, string?> fields = new(StringComparer.Ordinal);

    internal PassiveReport()
    {
        foreach (string key in Fields.Keys) fields.Add(key, null);
    }

    internal string? this[string key] => fields.GetValueOrDefault(key);

    internal void Put(string key, string? value)
    {
        if (!Fields.TryGetValue(key, out string? shape)) return;
        fields[key] = null;
        if (value is null || value.Length is 0 or > 8192) return;
        string[] values = Lists.Contains(key) ? value.Split(';') : [value];
        if (values.Length > 256) return;
        var safeValues = values.Select(item => item.Trim()).Where(item => item.Length <= 128 &&
            Regex.IsMatch(item, @"\A(?:" + shape + @")\z", RegexOptions.CultureInvariant)).Order(StringComparer.Ordinal);
        // Keep duplicate DIMM/disk capacity tuples so count changes appear in a comparison.
        string safe = string.Join(';', safeValues);
        if (safe.Length > 0) fields[key] = safe;
    }

    internal string Candidate =>
        this["manufacturer"] != "GIGABYTE" ? "unknown" :
        this["model"] switch
        {
            "AORUS 5 SE" or "AORUS 5 SE4" when this["sku"] == "RX5MSE" && this["board"] == "AORUS 5 SE" &&
                this["bios"] == "FB0F" && this["cpu"] == "I7-12700H" && this["ecSmbios"] == "3.11" &&
                (this["ecCim"] is null || this["ecCim"] == "3.11") => "se4-reference",
            "AORUS 5 SE" or "AORUS 5 SE4" => "se4-unqualified",
            "AORUS 5 KE4" => "ke4-unqualified",
            "AORUS 5 XE4" => "xe4-unqualified",
            _ => "unknown",
        };

    internal string Json() => JsonSerializer.Serialize(new
    {
        schema = Schema,
        candidate = Candidate,
        authorization = "none",
        oemReason = "passive-report",
        fields
    }, Formatting);

    internal static async Task<PassiveReport> ReadAsync(Stream stream)
    {
        byte[] buffer = new byte[MaximumBytes + 1];
        int length = await stream.ReadAtLeastAsync(buffer, buffer.Length, throwOnEndOfStream: false);
        if (length > MaximumBytes) throw new InvalidDataException();
        try { return Replay(buffer.AsMemory(0, length)); }
        catch (JsonException) { throw new InvalidDataException(); }
    }

    internal static PassiveReport Replay(ReadOnlyMemory<byte> json)
    {
        if (json.Length > MaximumBytes) throw new InvalidDataException();
        if (json.Span.StartsWith(new byte[] { 0xEF, 0xBB, 0xBF })) json = json[3..];
        using var document = JsonDocument.Parse(json, new JsonDocumentOptions { MaxDepth = 16 });
        var root = document.RootElement;
        if (root.ValueKind != JsonValueKind.Object) throw new InvalidDataException();
        var report = new PassiveReport();
        if (Read(root, "schema") == Schema && root.TryGetProperty("fields", out var fields) && fields.ValueKind == JsonValueKind.Object)
        {
            foreach (var group in fields.EnumerateObject().GroupBy(p => p.Name, StringComparer.Ordinal))
                if (group.Count() == 1 && group.First().Value.ValueKind == JsonValueKind.String)
                    report.Put(group.Key, group.First().Value.GetString());
        }
        else if (Read(root, "Schema") == "OpenGCC.Diagnostics/3")
        {
            report.Put("manufacturer", Read(root, "Manufacturer")?.Trim().ToUpperInvariant());
            report.Put("model", Read(root, "Model")?.Trim().ToUpperInvariant());
            report.Put("bios", Read(root, "BIOS")?.Trim().ToUpperInvariant());
            if (root.TryGetProperty("HardwareService", out var service) && service.ValueKind == JsonValueKind.Object)
                report.Put("service", Read(service, "State")?.ToLowerInvariant());
            report.Put("provider", "legacy");
        }
        else throw new InvalidDataException();
        return report;
    }

    private static string? Read(JsonElement data, string key) =>
        data.TryGetProperty(key, out var item) && item.ValueKind == JsonValueKind.String ? item.GetString() : null;

    internal sealed record Change(string Field, string? Before, string? After);

    internal IEnumerable<Change> Compare(PassiveReport after) => fields
        .Where(pair => pair.Value != after[pair.Key])
        .Select(pair => new Change(pair.Key, pair.Value, after[pair.Key]));
}

internal static partial class PassiveInventory
{
    [DllImport("kernel32.dll")]
    private static extern uint GetSystemFirmwareTable(uint provider, uint table, [Out] byte[]? data, uint length);

    [DllImport("kernel32.dll")]
    private static extern uint EnumSystemFirmwareTables(uint provider, [Out] byte[]? data, uint length);

    [DllImport("kernel32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetSystemPowerStatus(out PowerStatus status);

    [DllImport("powrprof.dll")]
    private static extern uint PowerGetActiveScheme(nint user, out nint scheme);

    [DllImport("kernel32.dll")]
    private static extern nint LocalFree(nint memory);

    [StructLayout(LayoutKind.Sequential)]
    private struct PowerStatus
    {
        internal byte AC, Flags, Percent, Saver;
        internal uint Life, FullLife;
    }

    private const uint RawSmbios = 0x52534D42;
    private const uint Acpi = 0x41435049;
    private const uint Dsdt = 0x54445344;
    private const uint Ssdt = 0x54445353;

    internal static async Task<PassiveReport> CaptureAsync(string? appVersion)
    {
        var report = new PassiveReport();
        report.Put("capturedUtcDay", DateTime.UtcNow.ToString("yyyy-MM-dd", System.Globalization.CultureInfo.InvariantCulture));
        report.Put("appVersion", appVersion);
        report.Put("windowsBuild", Environment.OSVersion.Version.ToString(3));
        if (GetSystemPowerStatus(out var power))
        {
            report.Put("supply", power.AC switch { 0 => "dc", 1 => "ac", _ => null });
            if (power.Percent <= 100 && (power.Flags & 128) == 0) report.Put("batteryPercent", power.Percent.ToString());
        }

        if (PowerGetActiveScheme(0, out nint scheme) == 0 && scheme != 0)
        {
            try
            {
                report.Put("plan", Marshal.PtrToStructure<Guid>(scheme).ToString() switch
                {
                    "381b4222-f694-41f0-9685-ff5bb260df2e" => "balanced",
                    "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c" => "performance",
                    "a1841308-3541-4fab-bc81-f71556f20b4a" => "saver",
                    _ => "custom",
                });
            }
            finally { LocalFree(scheme); }
        }

        byte[]? smbios = ReadFirmware(RawSmbios, 0);
        if (smbios is not null) DecodeSmbios(smbios, report);
        byte[]? dsdt = ReadFirmware(Acpi, Dsdt);
        if (dsdt is { Length: >= 36 } && BinaryPrimitives.ReadUInt32LittleEndian(dsdt) == Dsdt)
            report.Put("dsdtSha256", Convert.ToHexString(SHA256.HashData(dsdt)).ToLowerInvariant());

        uint acpiBytes = EnumSystemFirmwareTables(Acpi, null, 0);
        if (acpiBytes is > 0 and <= 65536 && acpiBytes % 4 == 0)
        {
            var signatures = new byte[acpiBytes];
            if (EnumSystemFirmwareTables(Acpi, signatures, acpiBytes) == acpiBytes)
            {
                int count = 0;
                for (int i = 0; i < signatures.Length; i += 4)
                    if (BinaryPrimitives.ReadUInt32LittleEndian(signatures.AsSpan(i)) == Ssdt) count++;
                report.Put("acpiSsdtCount", count.ToString());
            }
        }

        await ReadWindowsProvidersAsync(report);
        return report;
    }

    private static byte[]? ReadFirmware(uint provider, uint table)
    {
        uint length = GetSystemFirmwareTable(provider, table, null, 0);
        if (length is 0 or > 1024 * 1024) return null;
        var bytes = new byte[length];
        return GetSystemFirmwareTable(provider, table, bytes, length) == length ? bytes : null;
    }

    internal static void DecodeSmbios(ReadOnlySpan<byte> raw, PassiveReport report)
    {
        if (raw.Length < 8) return;
        uint length = BinaryPrimitives.ReadUInt32LittleEndian(raw[4..]);
        if (length > raw.Length - 8) return;

        var dimms = new List<string>();
        var ecVersions = new HashSet<string?>(StringComparer.Ordinal);
        var table = raw.Slice(8, (int)length);
        ReadOnlySpan<byte> doubleNull = [0, 0];
        while (table.Length >= 4)
        {
            int size = table[1];
            if (size < 4 || size > table.Length) return;
            int terminator = table[size..].IndexOf(doubleNull);
            if (terminator < 0) return;
            if (table[0] == 127) break;
            if (table[0] == 0)
                ecVersions.Add(size >= 24 && table[22] != 255 && table[23] != 255
                    ? $"{table[22]}.{table[23]}" : null);
            if (table[0] == 17 && size >= 0x17)
            {
                uint memory = BinaryPrimitives.ReadUInt16LittleEndian(table[0x0C..]);
                if (memory == 0x7fff) memory = size >= 0x20 ? BinaryPrimitives.ReadUInt32LittleEndian(table[0x1C..]) : 0;
                else if (memory == 0xffff) memory = 0;
                else if ((memory & 0x8000) != 0) memory = (memory & 0x7fff) / 1024u;
                uint speed = BinaryPrimitives.ReadUInt16LittleEndian(table[0x15..]);
                uint configured = size >= 0x22 ? BinaryPrimitives.ReadUInt16LittleEndian(table[0x20..]) : 0u;
                if (speed == 0xffff) speed = size >= 0x58 ? BinaryPrimitives.ReadUInt32LittleEndian(table[0x54..]) : 0;
                if (configured == 0xffff) configured = size >= 0x5C ? BinaryPrimitives.ReadUInt32LittleEndian(table[0x58..]) : 0;
                if (memory > 0) dimms.Add($"{memory}/{speed}/{configured}");
            }
            table = table[(size + terminator + 2)..];
        }
        if (ecVersions.Count == 1) report.Put("ecSmbios", ecVersions.First());
        report.Put("smbiosDimms", string.Join(';', dimms));
    }

    private static async Task ReadWindowsProvidersAsync(PassiveReport report)
    {
        var start = new ProcessStartInfo(Path.Combine(Environment.SystemDirectory, @"WindowsPowerShell\v1.0\powershell.exe"))
        {
            UseShellExecute = false,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            CreateNoWindow = true,
            StandardOutputEncoding = Encoding.UTF8,
        };
        foreach (string arg in new[] { "-NoLogo", "-NoProfile", "-NonInteractive", "-EncodedCommand", Convert.ToBase64String(Encoding.Unicode.GetBytes(WindowsScript)) })
            start.ArgumentList.Add(arg);

        try
        {
            using var process = Process.Start(start) ?? throw new InvalidOperationException();
            var output = process.StandardOutput.ReadToEndAsync();
            var ignored = process.StandardError.ReadToEndAsync();
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(25));
            try { await process.WaitForExitAsync(timeout.Token); }
            catch (OperationCanceledException)
            {
                try { process.Kill(entireProcessTree: true); }
                catch (InvalidOperationException) { }
                catch (System.ComponentModel.Win32Exception) { }
                report.Put("provider", "timeout");
                return;
            }
            string json = await output;
            await ignored;
            if (process.ExitCode != 0 || json.Length > PassiveReport.MaximumBytes) throw new InvalidDataException();
            using var document = JsonDocument.Parse(json);
            foreach (var item in document.RootElement.EnumerateObject())
                if (item.Value.ValueKind == JsonValueKind.String) report.Put(item.Name, item.Value.GetString());
        }
        catch (Exception error) when (error is JsonException or IOException or InvalidOperationException or System.ComponentModel.Win32Exception)
        {
            report.Put("provider", "unavailable");
        }
    }

    private const string WindowsScript = """
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$ErrorActionPreference = 'Stop'
$result = @{ provider = 'ok' }
function Read-Local([scriptblock]$Query) {
    try { & $Query }
    catch { $result.provider = 'partial' }
}
function Read-Cim([string]$Name, [string[]]$Properties, [string]$Space = 'root/cimv2') {
    Get-CimInstance -Namespace $Space -ClassName $Name -Property $Properties -OperationTimeoutSec 3
}
function One($Rows) { if (@($Rows).Count -eq 1) { $Rows } }
function Pnp-State($Rows) {
    if (!$Rows) { 'absent' }
    elseif (@($Rows | Where-Object ConfigManagerErrorCode -NE 0).Count -gt 0) { 'error' }
    else { 'ok' }
}
Read-Local {
    $pc = One (Read-Cim Win32_ComputerSystem @('Manufacturer','Model','SystemSKUNumber','TotalPhysicalMemory'))
    if ($pc) {
        $rawManufacturer = ([string]$pc.Manufacturer).Trim().ToUpperInvariant()
        $result.manufacturer = if ($rawManufacturer -in @('GIGABYTE','GIGABYTE TECHNOLOGY CO., LTD.')) { 'GIGABYTE' } else { $rawManufacturer }
        $result.model = (([string]$pc.Model) -replace '[\x09-\x0D ]+', ' ').Trim().ToUpperInvariant()
        $result.sku = ([string]$pc.SystemSKUNumber).Trim().ToUpperInvariant()
        if ($pc.TotalPhysicalMemory) { $result.memoryTotalMiB = [string][math]::Round($pc.TotalPhysicalMemory / 1MB) }
    }
}
Read-Local {
    $board = One (Read-Cim Win32_BaseBoard @('Product','Manufacturer'))
    if ($board -and ([string]$board.Manufacturer).Trim().ToUpperInvariant() -eq 'GIGABYTE') {
        $result.board = ([string]$board.Product).Trim().ToUpperInvariant()
    }
}
Read-Local {
    $bios = One (Read-Cim Win32_BIOS @('SMBIOSBIOSVersion','EmbeddedControllerMajorVersion','EmbeddedControllerMinorVersion'))
    if ($bios) {
        $result.bios = ([string]$bios.SMBIOSBIOSVersion).Trim().ToUpperInvariant()
        if ($null -ne $bios.EmbeddedControllerMajorVersion -and $null -ne $bios.EmbeddedControllerMinorVersion -and
            $bios.EmbeddedControllerMajorVersion -ne 255 -and $bios.EmbeddedControllerMinorVersion -ne 255) {
            $result.ecCim = '{0}.{1}' -f $bios.EmbeddedControllerMajorVersion,$bios.EmbeddedControllerMinorVersion
        }
    }
}
Read-Local {
    $cpu = One (Read-Cim Win32_Processor @('Name'))
    if ($cpu.Name -match '^\s*(?:12th Gen\s+)?Intel(?:\(R\))?\s+Core(?:\(TM\))?\s+i7-12700H(?:\s+CPU)?(?:\s+@\s+[0-9.]+GHz)?\s*$') {
        $result.cpu = 'I7-12700H'
    }
}
Read-Local {
    $drivers = Read-Cim Win32_VideoController @('PNPDeviceID','DriverVersion','DriverDate')
    $gpu = foreach ($device in $drivers) {
        if ($device.PNPDeviceID -match '^PCI\\(VEN_[0-9A-F]{4}&DEV_[0-9A-F]{4}(?:&SUBSYS_[0-9A-F]{8})?)(?:&|\\|$)') {
            $id = $Matches[1].ToUpperInvariant()
            $date = if ($device.DriverDate -is [datetime]) { '@' + $device.DriverDate.ToString('yyyy-MM-dd') } else { '' }
            @{ id = $id; version = "$id@$($device.DriverVersion)$date" }
        }
    }
    $result.gpuPci = ($gpu | ForEach-Object { $_.id }) -join ';'
    $result.gpuDriver = ($gpu | ForEach-Object { $_.version }) -join ';'
}
Read-Local {
    $result.activePanel = (Read-Cim WmiMonitorID @('InstanceName','Active') root/wmi |
        Where-Object Active | ForEach-Object {
            if ($_.InstanceName -match '^DISPLAY\\([A-Z]{3}[0-9A-F]{4})\\') { $Matches[1].ToUpperInvariant() }
        }) -join ';'
}
Read-Local {
    $light = One (Read-Cim WmiMonitorBrightness @('CurrentBrightness','Active') root/wmi | Where-Object Active)
    if ($light -and $null -ne $light.CurrentBrightness) { $result.currentBrightnessPercent = [string]$light.CurrentBrightness }
}
Read-Local {
    $devices = @(Read-Cim Win32_PnPEntity @('PNPDeviceID','PNPClass','Present','Name','ConfigManagerErrorCode') | Where-Object Present)
    $result.hid = ($devices | Where-Object PNPClass -EQ HIDClass | ForEach-Object {
        if ($_.PNPDeviceID -match '^HID\\(VID_[0-9A-F]{4}&PID_[0-9A-F]{4}(?:&REV_[0-9A-F]{4})?(?:&MI_[0-9A-F]{2})?(?:&COL[0-9A-F]{2})?)\\') {
            $Matches[1].ToUpperInvariant()
        }
    } | Select-Object -Unique -First 128) -join ';'
    $result.npcfPnp = Pnp-State ($devices | Where-Object Name -EQ 'NVIDIA Platform Controllers and Framework')
    $result.cameraPnp = Pnp-State ($devices | Where-Object { $_.PNPClass -in @('Camera','Image') })
    $result.bluetoothPnp = Pnp-State ($devices | Where-Object PNPClass -EQ Bluetooth)
    $result.audioCaptureEndpoints = [string]@($devices | Where-Object {
        $_.PNPClass -eq 'AudioEndpoint' -and $_.PNPDeviceID -match '^SWD\\MMDEVAPI\\\{0\.0\.1\.'
    }).Count
}
Read-Local {
    $service = Get-CimInstance Win32_Service -Property State -Filter "Name='OpenGCCHardware'" -OperationTimeoutSec 3
    $result.service = if ($null -eq $service) { 'absent' } elseif ($service.State -in @('Running','Stopped')) {
        $service.State.ToLowerInvariant()
    } else { 'present' }
}
Read-Local {
    $result.cimDimms = (Read-Cim Win32_PhysicalMemory @('Capacity','Speed','ConfiguredClockSpeed') | ForEach-Object {
        if ($_.Capacity) { '{0}/{1}/{2}' -f [math]::Round($_.Capacity / 1MB),[uint32]$_.Speed,[uint32]$_.ConfiguredClockSpeed }
    }) -join ';'
}
Read-Local {
    $mem = One (Read-Cim Win32_PerfFormattedData_PerfOS_Memory @('AvailableMBytes','CommittedBytes','CommitLimit','PagesInputPersec'))
    if ($mem) {
        $result.memoryAvailableMiB = [string]$mem.AvailableMBytes
        $result.committedMiB = [string][math]::Round($mem.CommittedBytes / 1MB)
        $result.commitLimitMiB = [string][math]::Round($mem.CommitLimit / 1MB)
        $result.pagesInputPerSecond = [string]$mem.PagesInputPersec
    }
}
Read-Local {
    $result.disk = (Read-Cim MSFT_PhysicalDisk @('Size','BusType') root/Microsoft/Windows/Storage |
        ForEach-Object { if ($_.Size) { '{0}/{1:X2}' -f [math]::Round($_.Size / 1MB),[int]$_.BusType } }) -join ';'
}
Read-Local {
    $battery = One (Read-Cim BatteryStaticData @('DesignedCapacity','Active','Capabilities') root/wmi | Where-Object Active)
    if ($battery.DesignedCapacity -gt 0 -and $null -ne $battery.Capabilities -and
        ($battery.Capabilities -band 0x40000000) -eq 0) { $result.batteryDesignMwh = [string]$battery.DesignedCapacity }
}
Read-Local {
    $battery = One (Read-Cim BatteryStaticData @('DesignedCapacity','Active','Capabilities') root/wmi | Where-Object Active)
    $full = One (Read-Cim BatteryFullChargedCapacity @('FullChargedCapacity','Active') root/wmi | Where-Object Active)
    if ($full.FullChargedCapacity -gt 0 -and $null -ne $battery.Capabilities -and
        ($battery.Capabilities -band 0x40000000) -eq 0) { $result.batteryFullMwh = [string]$full.FullChargedCapacity }
}
Read-Local {
    $pending = (Test-Path -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending') -or
        (Test-Path -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired')
    $result.restartPending = if ($pending) { 'yes' } else { 'no' }
}
Read-Local {
    $disk = Get-CimInstance -Namespace root/CIMV2/Security/MicrosoftVolumeEncryption -ClassName Win32_EncryptableVolume -Property ProtectionStatus -Filter ('DriveLetter="{0}"' -f $env:SystemDrive) -OperationTimeoutSec 3
    if ($disk.ProtectionStatus -eq 1) { $result.systemVolumeProtection = 'on' }
    elseif ($disk.ProtectionStatus -eq 0) { $result.systemVolumeProtection = 'off' }
}
$result.eventLog = 'ok'
$counts = [System.Collections.Generic.List[string]]::new()
$events = [System.Collections.Generic.List[string]]::new()
$requests = @(
    @{ Kind = 'whea'; Filter = @{ ProviderName = 'Microsoft-Windows-WHEA-Logger' } }
    @{ Kind = 'display'; Filter = @{ ProviderName = 'Display'; Id = 4101 } }
    @{ Kind = 'storage'; Filter = @{ ProviderName = @('disk','stornvme','storahci'); Id = @(7,11,15,51,129,153,157) } }
    @{ Kind = 'unexpected-restart'; Filter = @{ ProviderName = 'Microsoft-Windows-Kernel-Power'; Id = 41 } }
)
foreach ($request in $requests) {
    $filter = @{ LogName = 'System'; StartTime = (Get-Date).AddDays(-7) }
    foreach ($key in $request.Filter.Keys) { $filter[$key] = $request.Filter[$key] }
    try {
        $matchesFound = @(Get-WinEvent -FilterHashtable $filter -MaxEvents 32)
        if ($matchesFound.Count -eq 32 -and $result.eventLog -eq 'ok') { $result.eventLog = 'bounded' }
        $counts.Add(('{0}/{1}' -f $request.Kind,$matchesFound.Count))
        foreach ($event in $matchesFound) {
            $events.Add(('{0}/{1}/{2}' -f $request.Kind,$event.TimeCreated.ToUniversalTime().ToString('yyyy-MM-dd'),$event.Id))
        }
    } catch {
        if ($_.FullyQualifiedErrorId -like 'NoMatchingEventsFound*') { $counts.Add(('{0}/0' -f $request.Kind)) }
        else { $result.eventLog = 'unavailable' }
    }
}
$result.eventCounts = $counts -join ';'
$result.events = $events -join ';'
$result | ConvertTo-Json -Compress
""";
}
