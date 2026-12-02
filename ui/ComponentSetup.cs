using System.ComponentModel;
using System.Diagnostics;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace OpenGCC;

internal static class ComponentSetup
{
    internal static async Task ImportProfilesAsync(string notebookPackage)
    {
        var start = new ProcessStartInfo(Path.Combine(Environment.SystemDirectory, @"WindowsPowerShell\v1.0\powershell.exe"))
        {
            UseShellExecute = false, CreateNoWindow = true, RedirectStandardError = true
        };
        foreach (var argument in new[] { "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File",
            Path.Combine(AppContext.BaseDirectory, "scripts", "Import-GccComponents.ps1"), "-DirectNotebook", "-ColorOnly",
            "-Archive", Path.GetFullPath(notebookPackage), "-SevenZip", Path.Combine(AppContext.BaseDirectory, "tools", "7zip", "7z.exe") })
            start.ArgumentList.Add(argument);
        using var child = Process.Start(start) ?? throw new IOException("Could not start the panel profile import.");
        var errors = child.StandardError.ReadToEndAsync();
        await child.WaitForExitAsync();
        if (child.ExitCode != 0) throw new IOException(await errors);
    }
}

internal sealed partial class MainWindow
{
    private bool repairingService;

    private Action AddComponentSetup(StackPanel card)
    {
        var button = ActionButton(T("Install or repair hardware service", "Установить или восстановить службу"), async () =>
        {
            if (repairingService) return;
            repairingService = true;
            UpdateControls();
            try
            {
                var start = new ProcessStartInfo(Path.Combine(Environment.SystemDirectory, "msiexec.exe"))
                {
                    UseShellExecute = true, Verb = "runas"
                };
                foreach (var arg in new[] { "/i", Path.Combine(AppContext.BaseDirectory, "OpenGCC.Hardware.msi"), "/passive", "/norestart" })
                    start.ArgumentList.Add(arg);
                using var child = Process.Start(start) ?? throw new IOException(T("Windows Installer is unavailable.", "Установщик Windows недоступен."));
                await child.WaitForExitAsync();
                if (child.ExitCode == 3010)
                    Report(T("Restart Windows to finish installation.", "Перезагрузите Windows для завершения установки."), false);
                else if (child.ExitCode != 0)
                    throw new IOException(T($"Windows Installer returned {child.ExitCode}.", $"Установщик Windows вернул код {child.ExitCode}."));
                await RunAsync("probe", null, data => machine = data);
                await RefreshAsync();
            }
            catch (Win32Exception error) when (error.NativeErrorCode == 1223) { }
            finally { repairingService = false; if (!exiting) UpdateControls(); }
        }, () => ready && !smoke && !repairingService, true);
        card.Children.Add(button);
        return () => button.Visibility = !smoke && machine.Flag("target") == true && machine.Flag("connected") != true
            ? Visibility.Visible : Visibility.Collapsed;
    }
}
