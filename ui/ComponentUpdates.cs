using System.Globalization;
using Microsoft.UI.Xaml.Controls;
using Microsoft.Win32;

namespace OpenGCC;

internal sealed partial class MainWindow
{
    private const string AorusSupport = "https://www.aorus.com/laptops/AORUS-5--Intel-12th-Gen/support/";

    private bool checkingComponentUpdates;
    private (string[] Titles, bool Partial)? componentUpdates;
    private int? componentUpdateError;
    private bool checkingGigabyte;
    private GigabyteCatalog.Result? gigabyteUpdates;
    private string? gigabyteStatus;
    private GigabyteCatalog.Package? installingGigabyte;
    private int? installPercent;

    private void BuildComponentUpdates()
    {
        if (smoke && (!GigabyteInstaller.CanInstall(new Uri("https://mb.download.gigabyte.com/FileList/Swhttp/LiveUpdate4/GCC/Package.exe")) ||
            !GigabyteInstaller.CanInstall(GigabyteInstaller.DragonPackage) ||
            GigabyteInstaller.CanInstall(new Uri("https://mb.download.gigabyte.com@invalid.example/FileList/Swhttp/LiveUpdate4/GCC/Package.exe")) ||
            GigabyteInstaller.CanInstall(new Uri("http://driverupdate.gigabytenb.com/base3/GCCDB/Package.exe"))))
            throw new InvalidOperationException("The update package source filter failed.");

        var bios = HasFirmwareProfile && !smoke ? ReadAorusBios() : null;
        Action refreshGigabyte = bios is null ? () => { } : BuildGigabyteUpdates();
        var windows = Card(T("Drivers and firmware through Windows Update", "Драйверы и прошивки через Windows Update"));
        windows.Children.Add(ActionButton(T("Check for updates", "Проверить обновления"), CheckComponentUpdatesAsync,
            () => !checkingComponentUpdates && !smoke, true));
        windows.Children.Add(ActionButton(T("Open optional updates in Windows", "Открыть необязательные обновления Windows"),
            () => OpenSettingsAsync("ms-settings:windowsupdate-optionalupdates")));
        var searchStatus = Text();
        var updates = new StackPanel { Spacing = 6 };
        windows.Children.Add(searchStatus);
        windows.Children.Add(updates);
        body.Children.Add(windows);

        Action refreshAorus = bios is null ? () => { } : BuildAorusSupport(bios);
        if (bios is null) windows.Children.Add(ActionButton(T("AORUS 5 support", "Поддержка AORUS 5"),
            () => OpenSettingsAsync(AorusSupport), () => !smoke));

        string[]? displayedTitles = null;
        updatePage = () =>
        {
            refreshGigabyte();
            refreshAorus();
            var results = componentUpdates;
            searchStatus.Text = checkingComponentUpdates
                ? T("Checking Windows Update…", "Ищу обновления в Windows Update…")
                : componentUpdateError is int code
                ? T("Windows Update could not complete the check", "Windows Update не завершил проверку") + $" (0x{code:X8})."
                : results switch
                {
                    null => T("Windows checks which packages apply to this PC.", "Windows проверяет применимость пакетов к этому компьютеру."),
                    { Partial: true } => T("Windows Update returned partial results.", "Windows Update вернул неполные результаты."),
                    { Titles.Length: 0 } => T("Windows Update found no applicable driver or firmware updates.", "Windows Update не нашёл применимых обновлений драйверов или прошивок."),
                    _ => T("Updates offered for this PC", "Обновления для этого компьютера")
                };
            if (ReferenceEquals(results?.Titles, displayedTitles)) return;
            displayedTitles = results?.Titles;
            updates.Children.Clear();
            if (displayedTitles is not null)
                foreach (string title in displayedTitles) updates.Children.Add(Text(title));
        };
    }

    private Action BuildAorusSupport(string bios)
    {
        var aorus = Card(T("AORUS 5 SE4 support", "Поддержка AORUS 5 SE4"));
        aorus.Children.Add(Text(T($"Installed BIOS · {bios}", $"Установленный BIOS · {bios}")));
        var catalogStatus = Text();
        aorus.Children.Add(catalogStatus);
        var firmwareLink = new HyperlinkButton { Content = T("Download BIOS and EC package", "Скачать пакет BIOS и EC") };
        aorus.Children.Add(firmwareLink);
        aorus.Children.Add(ActionButton(T("Official BIOS downloads", "Официальные загрузки BIOS"),
            () => OpenSettingsAsync(AorusSupport + "bios")));
        aorus.Children.Add(ActionButton(T("Official driver downloads", "Официальные загрузки драйверов"),
            () => OpenSettingsAsync(AorusSupport + "driver")));
        body.Children.Add(aorus);

        return () =>
        {
            var firmware = gigabyteUpdates?.NotebookFirmware;
            firmwareLink.IsEnabled = firmware is not null;
            if (firmware is null)
            {
                catalogStatus.Text = gigabyteUpdates is null
                    ? T("Check the GIGABYTE catalog for current BIOS and EC versions.", "Проверьте каталог GIGABYTE, чтобы узнать актуальные версии BIOS и EC.")
                    : T("The catalog did not return a matching BIOS and EC package.", "В каталоге не найден подходящий пакет BIOS и EC.");
                return;
            }
            firmwareLink.NavigateUri = firmware.Download;
            catalogStatus.Text = T($"GIGABYTE catalog · BIOS {firmware.Bios}, EC {firmware.Ec} · {firmware.Released}",
                $"Каталог GIGABYTE · BIOS {firmware.Bios}, EC {firmware.Ec} · {firmware.Released}");
            if (bios.Length == 4 && bios[..2] == firmware.Bios[..2] &&
                byte.TryParse(bios.AsSpan(2), NumberStyles.AllowHexSpecifier, CultureInfo.InvariantCulture, out byte installed) &&
                byte.TryParse(firmware.Bios.AsSpan(2), NumberStyles.AllowHexSpecifier, CultureInfo.InvariantCulture, out byte available))
                catalogStatus.Text += Environment.NewLine + (installed.CompareTo(available) switch
                {
                    < 0 => T("A newer BIOS is available.", "Доступна более новая версия BIOS."),
                    0 => T("The installed BIOS matches the catalog.", "Установленная версия BIOS совпадает с версией из каталога."),
                    _ => T("The installed BIOS is newer than the catalog version.", "Установленная версия BIOS новее версии из каталога.")
                });
        };
    }

    private Action BuildGigabyteUpdates()
    {
        var card = Card(T("GIGABYTE component catalog", "Каталог компонентов GIGABYTE"));
        card.Children.Add(ActionButton(T("Check GIGABYTE catalog", "Проверить каталог GIGABYTE"), CheckGigabyteUpdatesAsync,
            () => !smoke && !checkingGigabyte && installingGigabyte is null, true));
        var status = Text();
        var packages = new StackPanel { Spacing = 12 };
        card.Children.Add(status);
        card.Children.Add(packages);
        body.Children.Add(card);

        GigabyteCatalog.Package[]? displayed = null;
        var installButtons = new List<Button>();
        return () =>
        {
            var result = gigabyteUpdates;
            status.Text = installingGigabyte is { } installing ?
                (installPercent == 100 ? T($"Verifying or running setup for {installing.Name}", $"Проверка или установка {installing.Name}") :
                T($"Downloading {installing.Name}", $"Загрузка {installing.Name}")) +
                    (installPercent is int percent ? $" · {percent}%" : "…") :
                checkingGigabyte ? T("Checking the GIGABYTE catalog…", "Проверяю каталог GIGABYTE…") :
                gigabyteStatus ?? (result switch
                {
                    null => T("Check the current versions of drivers, utilities and libraries.", "Проверьте актуальные версии драйверов, утилит и библиотек."),
                    { Packages.Length: 0, Unavailable: > 0 } => T("Could not read the GIGABYTE catalog. Try again when connected.", "Не удалось прочитать каталог GIGABYTE. Проверьте подключение и повторите попытку."),
                    { Packages.Length: 0 } => T("The catalog returned no matching packages.", "В каталоге не найдены подходящие пакеты."),
                    { Unavailable: > 0 } => T("Some GIGABYTE packages could not be checked.", "Часть пакетов GIGABYTE не удалось проверить."),
                    _ => T("Current versions from GIGABYTE", "Актуальные версии из каталога GIGABYTE")
                });

            if (!ReferenceEquals(displayed, result?.Packages))
            {
                displayed = result?.Packages;
                packages.Children.Clear();
                installButtons.Clear();
                foreach (var package in displayed ?? [])
                {
                    var row = new StackPanel { Spacing = 4 };
                    row.Children.Add(Text(package.Name, 16));
                    var current = package.Installed ?? T("Not installed", "Не установлен");
                    row.Children.Add(Text(T($"Installed: {current}  ·  Catalog: {package.Available}",
                        $"Установлено: {current}  ·  В каталоге: {package.Available}")));
                    if (package.CanUpdate && package.Setup is { } setup && GigabyteInstaller.CanInstall(setup))
                    {
                        var button = ActionButton(T("Download and install", "Скачать и установить"), () => InstallGigabyteAsync(package));
                        installButtons.Add(button);
                        row.Children.Add(button);
                    }
                    else if (package.CanUpdate)
                    {
                        row.Children.Add(new HyperlinkButton
                        {
                            Content = T("Download from GIGABYTE", "Скачать с сайта GIGABYTE"),
                            NavigateUri = package.Download
                        });
                    }
                    packages.Children.Add(row);
                }
            }

            foreach (var button in installButtons) button.IsEnabled = !smoke && !checkingGigabyte && installingGigabyte is null;
        };
    }

    private async Task CheckGigabyteUpdatesAsync()
    {
        checkingGigabyte = true;
        gigabyteUpdates = null;
        gigabyteStatus = null;
        UpdateControls();
        try { gigabyteUpdates = await GigabyteCatalog.CheckAsync(); }
        catch (Exception error)
        {
            gigabyteStatus = T("Could not check the GIGABYTE catalog.", "Не удалось проверить каталог GIGABYTE.");
            if (!exiting) Report(error.Message, true);
        }
        finally
        {
            checkingGigabyte = false;
            if (!exiting) UpdateControls();
        }
    }

    private async Task InstallGigabyteAsync(GigabyteCatalog.Package package)
    {
        if (package.Setup is not { } setup || installingGigabyte is not null) return;
        installingGigabyte = package;
        installPercent = null;
        gigabyteStatus = null;
        UpdateControls();
        try
        {
            var progress = new Progress<double>(value =>
            {
                int percent = (int)(value * 100);
                if (exiting || installingGigabyte != package || installPercent == percent) return;
                installPercent = percent;
                UpdateControls();
            });
            await GigabyteInstaller.InstallAsync(setup, progress: progress);
            gigabyteUpdates = await GigabyteCatalog.CheckAsync();
            var installed = gigabyteUpdates.Packages.FirstOrDefault(candidate => candidate.Download == package.Download)?.Installed;
            gigabyteStatus = Version.TryParse(installed, out var current) && current >= Version.Parse(package.Available)
                ? T($"{package.Name} {installed} is installed.", $"Установлен {package.Name} {installed}.")
                : T($"Setup for {package.Name} exited. Windows has not confirmed the new version.",
                    $"Установщик {package.Name} завершился. Windows пока не подтвердила новую версию.");
        }
        catch (Exception)
        {
            gigabyteStatus = T($"Could not complete setup for {package.Name}.", $"Не удалось завершить установку {package.Name}.");
            throw;
        }
        finally
        {
            installingGigabyte = null;
            if (!exiting) UpdateControls();
        }
    }

    private async Task CheckComponentUpdatesAsync()
    {
        checkingComponentUpdates = true;
        componentUpdates = null;
        componentUpdateError = null;
        UpdateControls();
        try { componentUpdates = await Task.Run(SearchWindowsDriverUpdates); }
        catch (Exception error) { componentUpdateError = error.HResult; }
        finally
        {
            checkingComponentUpdates = false;
            if (!exiting) UpdateControls();
        }
    }

    private static (string[] Titles, bool Partial) SearchWindowsDriverUpdates()
    {
        var sessionType = Type.GetTypeFromProgID("Microsoft.Update.Session", throwOnError: true)!;
        dynamic session = Activator.CreateInstance(sessionType)!;
        session.ClientApplicationID = "OpenGCC";
        dynamic searcher = session.CreateUpdateSearcher();
        searcher.CanAutomaticallyUpgradeService = false;
        dynamic result = searcher.Search("IsInstalled=0 and IsHidden=0 and Type='Driver'");
        int resultCode = (int)result.ResultCode;
        if (resultCode is not (2 or 3))
            throw new InvalidOperationException($"Windows Update search result: {resultCode}");
        dynamic updates = result.Updates;
        var titles = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        for (int i = 0, count = (int)updates.Count; i < count; i++)
        {
            string title = (string)updates.Item(i).Title;
            if (!string.IsNullOrWhiteSpace(title)) titles.Add(title);
        }
        return (titles.Order(StringComparer.CurrentCultureIgnoreCase).ToArray(), resultCode == 3);
    }

    internal static string? ReadAorusBios()
    {
        using var key = Registry.LocalMachine.OpenSubKey(@"HARDWARE\DESCRIPTION\System\BIOS");
        var manufacturer = (key?.GetValue("SystemManufacturer") as string)?.Trim();
        var model = (key?.GetValue("SystemProductName") as string)?.Trim();
        var sku = (key?.GetValue("SystemSKU") as string)?.Trim();
        if (manufacturer is not ("GIGABYTE" or "GIGABYTE Technology Co., Ltd.") ||
            (model != "AORUS 5 SE4" && model != "AORUS 5 SE") || sku != "RX5MSE" ||
            (key?.GetValue("BaseBoardProduct") as string)?.Trim() != "AORUS 5 SE") return null;
        return (key?.GetValue("BIOSVersion") as string)?.Trim().ToUpperInvariant();
    }

}
