using System.Net.Http;
using System.Text;
using System.Text.Json;
using System.Xml;
using Microsoft.Win32;

namespace OpenGCC;

internal static class GigabyteCatalog
{
    private static readonly Uri Base = new("https://mb.download.gigabyte.com/FileList/Swhttp/LiveUpdate4/GCC/");
    private const int ManifestLimit = 64 * 1024;
    private static readonly HttpClient Client = new(new HttpClientHandler { AllowAutoRedirect = false, UseCookies = false });
    private static readonly (string Class, string Name)[] AorusModules =
    [
        ("GCC.MainWindow", "GIGABYTE Control Center"),
        ("GBT_RGB_Sync_Control.RGB_Sync_UI", "GBT_RGB_Sync_Control"),
        ("ucNotebook.NB_Controler", "GBT_Notebook"),
        ("MB.CPNT.Internal.Storage.StorageGroupPanel", "MBStorage"),
    ];

    internal sealed record Package(string Name, string? Installed, string Available, Uri Download, Uri? Setup = null)
    {
        internal bool CanUpdate => Installed is null ||
            Version.TryParse(Installed, out var current) && Version.Parse(Available) > current;
    }

    internal sealed record Firmware(string Bios, string Ec, string Released, Uri Download);
    internal sealed record Result(Package[] Packages, int Unavailable, Firmware? NotebookFirmware);

    internal static async Task<Result> CheckAsync()
    {
        using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(20));
        var token = deadline.Token;
        var modules = CheckModulesAsync(token);
        var notebook = GigabyteNotebookCatalog.CheckAsync(token);
        await Task.WhenAll(modules, notebook).ConfigureAwait(false);
        var library = await modules.ConfigureAwait(false);
        var model = await notebook.ConfigureAwait(false);
        return new([..library.Packages, ..model.Packages], library.Unavailable + model.Unavailable, model.NotebookFirmware);
    }

    private static async Task<Result> CheckModulesAsync(CancellationToken token)
    {
        try { return await ReadModulesAsync(token).ConfigureAwait(false); }
        catch (Exception error) when (IsReadFailure(error) || error is JsonException or ArgumentException or UnauthorizedAccessException)
        {
            return new([], AorusModules.Length, null);
        }
    }

    private static async Task<Result> ReadModulesAsync(CancellationToken token)
    {
        string map = await ReadManifestAsync(new Uri(Base, "ver2.ini"), token).ConfigureAwait(false);
        var mappedClasses = new Dictionary<string, string>(StringComparer.Ordinal);
        foreach (string line in map.Split('\n', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries))
        {
            using var entry = JsonDocument.Parse(line);
            if (entry.RootElement.TryGetProperty("Class_name", out var type) && type.GetString() is { } className &&
                entry.RootElement.TryGetProperty("LIB", out var lib) && lib.GetString() is { } library)
                mappedClasses.Add(className, library);
        }

        using var hklm = RegistryKey.OpenBaseKey(RegistryHive.LocalMachine, RegistryView.Registry64);
        using var installed = hklm.OpenSubKey(@"SOFTWARE\GIGABYTE\Control Center");
        var requests = AorusModules.Select(module => mappedClasses.TryGetValue(module.Class, out var name) && name == module.Name
            ? CheckModuleAsync(name, installed?.GetValue(name + " Version")?.ToString(), token)
            : Task.FromResult<Package?>(null));
        var packages = await Task.WhenAll(requests).ConfigureAwait(false);
        return new(packages.OfType<Package>().ToArray(), packages.Count(package => package is null), null);
    }

    private static async Task<Package?> CheckModuleAsync(string module, string? installed, CancellationToken token)
    {
        try
        {
            var folder = new Uri(Base, Uri.EscapeDataString(module) + "/");
            string manifest = await ReadManifestAsync(new Uri(folder, "ver2.ini"), token).ConfigureAwait(false);
            var info = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            bool inInfo = false;
            foreach (string line in manifest.Split('\n', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries))
            {
                if (line.StartsWith('[')) inInfo = line.Equals("[Info]", StringComparison.OrdinalIgnoreCase);
                int separator = line.IndexOf('=');
                if (inInfo && separator > 0) info[line[..separator].Trim()] = line[(separator + 1)..].Trim();
            }
            if (info.GetValueOrDefault("ApName") != module ||
                !info.TryGetValue("DisplayName", out var display) || display.Length is 0 or > 200 ||
                !info.TryGetValue("Ver", out var version) || version.Length > 24 || !Version.TryParse(version, out _))
                return null;

            var download = new Uri(folder, Uri.EscapeDataString($"{module}_{version}.exe"));
            return new(display, installed?.Trim(), version, download, download);
        }
        catch (Exception error) when (IsReadFailure(error))
        {
            return null;
        }
    }

    internal static bool IsReadFailure(Exception error) =>
        error is IOException or InvalidDataException or HttpRequestException or OperationCanceledException or XmlException;

    internal static async Task<string> ReadManifestAsync(Uri url, CancellationToken token)
    {
        using var response = await Client.GetAsync(url, HttpCompletionOption.ResponseHeadersRead, token).ConfigureAwait(false);
        response.EnsureSuccessStatusCode();
        await using var stream = await response.Content.ReadAsStreamAsync(token).ConfigureAwait(false);
        var bytes = new byte[ManifestLimit + 1];
        int length = await stream.ReadAtLeastAsync(bytes, bytes.Length, false, token).ConfigureAwait(false);
        if (length is 0 or > ManifestLimit) throw new InvalidDataException("Invalid GIGABYTE manifest size.");
        return Encoding.UTF8.GetString(bytes, 0, length).TrimStart('\uFEFF');
    }
}
