using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Xml;
using System.Xml.Linq;
using Microsoft.CSharp.RuntimeBinder;
using static OpenGCC.GigabyteCatalog;

namespace OpenGCC;

internal static class GigabyteNotebookCatalog
{
    private const string Host = "https://driverupdate.gigabytenb.com";
    private const string Model = "X5MVE";
    private static readonly Uri VerifiedDragonLink = new(Host + "/base3/GCCDB/dragon/Dragon_v6.12.3101.4_20221021.exe");
    private static readonly string[] DriverCategories = ["chipset", "mei", "sio", "igpu", "ngpu", "audio", "lan", "iwifi", "ibt"];

    private sealed record Driver(string Name, string HardwareId, string Version);

    internal static async Task<Result> CheckAsync(CancellationToken token)
    {
        try
        {
            var index = await ReadXmlAsync(new Uri(Host + "/GCC/NewGen.xml"), token).ConfigureAwait(false);
            var modelUrl = new Uri($"{Host}/GCC/{Model}.xml");
            if (index.Name != "model" || !Uri.TryCreate(index.Element(Model)?.Value.Trim(), UriKind.Absolute, out var link) || link != modelUrl)
                throw new InvalidDataException("Invalid GIGABYTE notebook catalog index.");
            var catalog = await ReadXmlAsync(modelUrl, token).ConfigureAwait(false);
            if (catalog.Name != "driver" || catalog.Element("switch")?.Value.Trim() != "1")
                throw new InvalidDataException("The GIGABYTE notebook catalog is unavailable.");

            var packages = new List<Package>();
            if (catalog.Element("dragon") is { } dragon &&
                ReadPackage(dragon, "dragon", "", InstalledDragonVersion()) is { } utility)
                packages.Add(utility.Available == "6.12.3101.4" && utility.Download == VerifiedDragonLink
                    ? utility with { Setup = GigabyteInstaller.DragonPackage }
                    : utility);
            int unavailable = 0;
            try
            {
                var drivers = await Task.Run(ReadInstalledDrivers, token).ConfigureAwait(false);
                AddDriverPackages(packages, catalog, drivers);
            }
            catch (Exception error) when (error is COMException or InvalidOperationException or RuntimeBinderException or OperationCanceledException)
            {
                unavailable++;
            }
            return new(packages.ToArray(), unavailable, ReadFirmware(catalog.Element("fw")));
        }
        catch (Exception error) when (IsReadFailure(error) || error is UnauthorizedAccessException)
        {
            return new([], 1, null);
        }
    }

    private static async Task<XElement> ReadXmlAsync(Uri address, CancellationToken token)
    {
        string xml = await ReadManifestAsync(address, token).ConfigureAwait(false);
        using var reader = XmlReader.Create(new StringReader(xml), new XmlReaderSettings { DtdProcessing = DtdProcessing.Prohibit });
        return XElement.Load(reader);
    }

    private static string? InstalledDragonVersion()
    {
        string path = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFilesX86), "Realtek", "Dragon", "Dragon.exe");
        return File.Exists(path) ? FileVersionInfo.GetVersionInfo(path).FileVersion ?? "—" : null;
    }

    private static List<Driver> ReadInstalledDrivers()
    {
        var locatorType = Type.GetTypeFromProgID("WbemScripting.SWbemLocator", throwOnError: true)!;
        dynamic locator = Activator.CreateInstance(locatorType)!;
        dynamic service = locator.ConnectServer(".", @"root\cimv2");
        dynamic rows = service.ExecQuery("SELECT DeviceName, HardWareID, DriverVersion FROM Win32_PnPSignedDriver");
        var drivers = new List<Driver>();
        foreach (dynamic row in rows)
        {
            string? name = row.Properties_.Item("DeviceName").Value as string;
            string? hardwareId = row.Properties_.Item("HardWareID").Value as string;
            string? version = row.Properties_.Item("DriverVersion").Value as string;
            if (!string.IsNullOrWhiteSpace(name) && Version.TryParse(version, out _))
                drivers.Add(new(name, hardwareId ?? "", version));
        }
        return drivers;
    }

    private static void AddDriverPackages(List<Package> packages, XElement catalog, List<Driver> drivers)
    {
        foreach (string category in DriverCategories)
        {
            if (catalog.Element(category) is not { } section) continue;
            foreach (var entry in section.Elements().Where(entry => entry.Name.LocalName.StartsWith("name", StringComparison.Ordinal)))
            {
                string suffix = entry.Name.LocalName[4..];
                var match = drivers.Where(driver => MatchesDriver(driver, entry, category))
                    .MaxBy(driver => Version.Parse(driver.Version));
                if (match is not null && ReadPackage(section, category, suffix, match.Version) is { } package)
                    packages.Add(package);
            }
        }
    }

    private static bool MatchesDriver(Driver driver, XElement entry, string category)
    {
        string name = entry.Value.Trim();
        string? vendor = entry.Attribute("ven")?.Value;
        string? device = entry.Attribute("dev")?.Value ?? entry.Attribute("hid")?.Value;
        vendor ??= category switch { "igpu" => "8086", "ngpu" => "10DE", _ => null };
        if (vendor is { Length: 4 } && device is { Length: 4 })
            return driver.HardwareId.StartsWith($@"PCI\VEN_{vendor}&DEV_{device}", StringComparison.OrdinalIgnoreCase) ||
                driver.HardwareId.StartsWith($@"USB\VID_{vendor}&PID_{device}", StringComparison.OrdinalIgnoreCase);
        return driver.Name.Equals(name, StringComparison.OrdinalIgnoreCase) ||
            category == "mei" && driver.Name.StartsWith(name + " #", StringComparison.OrdinalIgnoreCase);
    }

    private static Package? ReadPackage(XElement section, string category, string suffix, string? installed)
    {
        var entry = section.Element("name" + suffix);
        var name = section.Element("display" + suffix)?.Value.Trim();
        string? version = entry?.Attribute("version")?.Value.Trim();
        var folder = category switch { "iwifi" => "wifi", "ibt" => "bt", _ => category };
        var download = ReadPackageUri(section.Element("link" + suffix), folder);
        if (entry?.Attribute("open")?.Value != "1" || name is not { Length: > 0 and <= 200 } ||
            !Version.TryParse(version, out _) || download is null) return null;
        return new(name, installed, version!, download);
    }

    private static Firmware? ReadFirmware(XElement? section)
    {
        if (section is null) return null;
        var bios = section.Element("bios1")?.Value.Trim();
        var ec = section.Element("ec")?.Value.Trim();
        var date = section.Element("display")?.Attribute("release")?.Value.Trim();
        var link = ReadPackageUri(section.Element("link"), $"bios/{Model}");
        if (bios is not { Length: 4 } || ec is not { Length: 4 } || date is not { Length: 10 } || link is null ||
            section.Element("ec")?.Attribute("open")?.Value != "1" || section.Element("ec4")?.Value.Trim() != ec ||
            (string?)section.Element("display4")?.Attribute("release") != date ||
            ReadPackageUri(section.Element("link4"), $"bios/{Model}") != link ||
            new[] { "bios2", "bios3", "bios4" }.Any(variant => section.Element(variant)?.Value.Trim() != bios)) return null;
        return new(bios, ec, date, link);
    }

    private static Uri? ReadPackageUri(XElement? link, string folder) =>
        Uri.TryCreate(link?.Value.Trim(), UriKind.Absolute, out var uri) &&
        uri.IdnHost == "driverupdate.gigabytenb.com" && GigabyteInstaller.IsOfficialDownload(uri) &&
        uri.AbsolutePath.StartsWith($"/base3/GCCDB/{folder}/", StringComparison.OrdinalIgnoreCase) ? uri : null;
}
