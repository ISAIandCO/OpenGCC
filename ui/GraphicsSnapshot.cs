using System.Runtime.InteropServices;
using System.Text.Json;

namespace OpenGCC;

// The adapter identifier and subsystem must identify exactly one DXGI row.
// Never attribute data to whichever adapter happens to enumerate first.
internal static class GraphicsSnapshot
{
    internal static string? Match(JsonElement adapters, uint pci, uint subsystem)
    {
        if (pci == 0 || (pci & 65535) != 0x10de || subsystem == 0) return null;
        var rows = adapters.EnumerateArray().Where(a => a.GetProperty("pci").GetUInt32() == pci &&
            a.GetProperty("subsystem").GetUInt32() == subsystem).ToArray();
        return rows.Length == 1 ? rows[0].GetProperty("luid").GetString() : null;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Ansi)]
    private struct Pci
    {
        [MarshalAs(UnmanagedType.ByValArray, SizeConst = 16)] internal byte[] Legacy;
        internal uint Domain, Bus, Device, DeviceId, Subsystem;
        [MarshalAs(UnmanagedType.ByValArray, SizeConst = 32)] internal byte[] BusId;
    }

    private delegate int Lifecycle();
    private delegate int Count(out uint count);
    private delegate int Handle(uint index, out nint device);
    private delegate int Address(nint device, out Pci pci);
    private delegate int Metric(nint device, out uint value);
    private delegate int Limits(nint device, out uint min, out uint max);

    internal static string Error(int code, bool ru) => code switch
    {
        3 => ru ? "не поддерживается" : "unsupported",
        4 => ru ? "нет доступа" : "permission denied",
        9 => ru ? "драйвер не загружен" : "driver not loaded",
        15 => ru ? "связь с GPU потеряна" : "GPU lost",
        -1 => ru ? "функция отсутствует" : "missing function",
        _ => $"NVML {code}"
    };

    internal static string Read(JsonElement adapters, bool ru)
    {
        var path = Path.Combine(Environment.SystemDirectory, "nvml.dll");
        if (!NativeLibrary.TryLoad(path, typeof(GraphicsSnapshot).Assembly, DllImportSearchPath.System32, out nint library))
            return ru ? "NVML в System32 недоступна" : "System32 NVML unavailable";
        T? Export<T>(string name) where T : Delegate => NativeLibrary.TryGetExport(library, name, out var address)
            ? Marshal.GetDelegateForFunctionPointer<T>(address) : null;
        bool started = false;
        Lifecycle? shutdown = null;
        try
        {
            shutdown = Export<Lifecycle>("nvmlShutdown");
            var init = Export<Lifecycle>("nvmlInit_v2");
            var count = Export<Count>("nvmlDeviceGetCount_v2");
            var byIndex = Export<Handle>("nvmlDeviceGetHandleByIndex_v2");
            var address = Export<Address>("nvmlDeviceGetPciInfo_v3");
            if (init is null || shutdown is null || count is null || byIndex is null || address is null)
                return Error(-1, ru);
            int status = init();
            if (status != 0) return Error(status, ru);
            started = true;
            status = count(out uint n);
            if (status != 0) return Error(status, ru);
            var lines = new List<string>();
            for (uint index = 0; index < Math.Min(n, 64u); index++)
            {
                status = byIndex(index, out var device);
                if (status != 0) { lines.Add(Error(status, ru)); continue; }
                status = address(device, out var pci);
                if (status != 0) { lines.Add(Error(status, ru)); continue; }
                string? luid = Match(adapters, pci.DeviceId, pci.Subsystem);
                luid ??= ru ? "Нет однозначной привязки PCI к DXGI" : "Ambiguous PCI to DXGI match";
                lines.Add($"NVML · {luid} · PCI {pci.Domain:X4}:{pci.Bus:X2}:{pci.Device:X2}");
                void ReadOne(string title, string name, bool watts = true)
                {
                    uint value = 0;
                    var metric = Export<Metric>(name);
                    int result = metric == null ? -1 : metric(device, out value);
                    string formatted = result != 0 ? Error(result, ru) : watts ? $"{value / 1000d:N2} W" : $"P{value}";
                    lines.Add($"{title} · {formatted}");
                }
                ReadOne(ru ? "Потребление" : "Power", "nvmlDeviceGetPowerUsage");
                ReadOne(ru ? "Лимит" : "Limit", "nvmlDeviceGetPowerManagementLimit");
                ReadOne(ru ? "Заводской лимит" : "Default limit", "nvmlDeviceGetPowerManagementDefaultLimit");
                ReadOne("P-state", "nvmlDeviceGetPerformanceState", false);
                var limits = Export<Limits>("nvmlDeviceGetPowerManagementLimitConstraints");
                uint min = 0, max = 0;
                status = limits == null ? -1 : limits(device, out min, out max);
                lines.Add((ru ? "Диапазон" : "Range") + " · " +
                    (status == 0 && min <= max ? $"{min / 1000d:N1}–{max / 1000d:N1} W" : Error(status, ru)));
            }
            return lines.Count == 0 ? (ru ? "NVML не обнаружила GPU" : "NVML found no GPU") : string.Join('\n', lines);
        }
        finally
        {
            if (started) shutdown!();
            NativeLibrary.Free(library);
        }
    }
}
