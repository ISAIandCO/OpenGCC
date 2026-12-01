using System.ComponentModel;
using System.Diagnostics;
using System.Text;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.Win32;

namespace OpenGCC;

internal static class ComponentSetup
{
    private const string WmiKey = @"SYSTEM\CurrentControlSet\Services\WmiAcpi";
    private static string ManagedMof => Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles),
        "OpenGCC", "AORUS-WMI", "acpimof.dll");

    internal static string? Registration()
    {
        using var key = Registry.LocalMachine.OpenSubKey(WmiKey);
        return key?.GetValue("MofImagePath") as string;
    }

    internal static bool HasManagedRegistration => string.Equals(Registration(), ManagedMof, StringComparison.OrdinalIgnoreCase);

    internal static bool CanRegister
    {
        get
        {
            var current = Registration();
            var legacy = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "SysWOW64", "acpimof.dll");
            return current is null || (string.Equals(current, legacy, StringComparison.OrdinalIgnoreCase) && !File.Exists(legacy));
        }
    }

    internal static async Task PrepareAsync(Action registering)
    {
        var tool = Path.Combine(AppContext.BaseDirectory, "tools", "7zip", "7z.exe");
        var data = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        var mof = Path.Combine(data, "OpenGCC", "vendor", "26.11.19.01", "acpimof.dll");
        var extract = ScriptStart($"-DirectNotebook -SevenZip {Quote(tool)}", elevated: false);
        using (var download = Process.Start(extract) ?? throw new InvalidOperationException("Could not start component download."))
        {
            var errors = download.StandardError.ReadToEndAsync();
            var output = download.StandardOutput.ReadToEndAsync();
            await download.WaitForExitAsync().ConfigureAwait(false);
            await output.ConfigureAwait(false);
            var detail = await errors.ConfigureAwait(false);
            if (download.ExitCode != 0)
                throw new IOException(string.IsNullOrWhiteSpace(detail) ? "Could not prepare AORUS components." : detail.Trim());
        }

        registering();
        var install = ScriptStart($"-InstallWmi {Quote(mof)}", elevated: true);
        using var registration = Process.Start(install) ?? throw new InvalidOperationException("Could not start ACPI WMI registration.");
        await registration.WaitForExitAsync().ConfigureAwait(false);
        if (registration.ExitCode != 0)
            throw new InvalidOperationException("Windows could not register the verified AORUS ACPI WMI component.");
    }

    private static ProcessStartInfo ScriptStart(string arguments, bool elevated)
    {
        using var resource = typeof(ComponentSetup).Assembly.GetManifestResourceStream("OpenGCC.Import-GccComponents.ps1")
            ?? throw new InvalidOperationException("The embedded component setup is missing.");
        using var reader = new StreamReader(resource);
        var code = "$ProgressPreference = 'SilentlyContinue'\r\ntry {\r\n& {\r\n" + reader.ReadToEnd() +
            "\r\n} " + arguments + "\r\nexit 0\r\n} catch { [Console]::Error.WriteLine($_.Exception.Message); exit 1 }";
        var powershell = Path.Combine(Environment.SystemDirectory, "WindowsPowerShell", "v1.0", "powershell.exe");
        var start = new ProcessStartInfo(powershell) { UseShellExecute = elevated, WorkingDirectory = Environment.SystemDirectory };
        if (elevated)
        {
            start.Verb = "runas";
            start.WindowStyle = ProcessWindowStyle.Hidden;
        }
        else
        {
            start.CreateNoWindow = true;
            start.RedirectStandardOutput = true;
            start.RedirectStandardError = true;
        }
        foreach (var argument in new[] { "-NoLogo", "-NoProfile", "-NonInteractive", "-EncodedCommand", Convert.ToBase64String(Encoding.Unicode.GetBytes(code)) })
            start.ArgumentList.Add(argument);
        return start;
    }

    private static string Quote(string path) => "'" + path.Replace("'", "''", StringComparison.Ordinal) + "'";
}

internal sealed partial class MainWindow
{
    private bool preparingComponents, promptedComponentSetup;
    private string? componentSetupStatus;

    private bool MissingComponentProvider => machine.Flag("target") == true && machine.Flag("connected") != true &&
        machine.Text("reason")?.Contains("80041003", StringComparison.OrdinalIgnoreCase) != true;

    private bool CanPrepareComponents => MissingComponentProvider && ComponentSetup.CanRegister;

    private void ShowComponentSetupPrompt()
    {
        if (smoke || !visible || promptedComponentSetup || !CanPrepareComponents || status.IsOpen) return;
        promptedComponentSetup = true;
        Report(T("Open Settings → Prepare AORUS components to enable firmware support.",
            "Для доступа к прошивке откройте «Настройки → Подготовить компоненты AORUS»."), false);
    }

    private Action AddComponentSetup(StackPanel card)
    {
        var button = ActionButton(T("Prepare AORUS components", "Подготовить компоненты AORUS"), PrepareComponentsAsync,
            () => ready && !smoke && !preparingComponents && CanPrepareComponents, true);
        var detail = Text();
        card.Children.Add(button);
        card.Children.Add(detail);
        return () =>
        {
            bool available = !smoke && CanPrepareComponents;
            button.Visibility = available ? Visibility.Visible : Visibility.Collapsed;
            detail.Text = componentSetupStatus ?? (available
                ? T("The GIGABYTE notebook package is about 303 MB. Windows asks for administrator approval to register the ACPI component.",
                    "Пакет ноутбука GIGABYTE занимает около 303 МБ. Для регистрации компонента ACPI Windows запросит права администратора.")
                : MissingComponentProvider && ComponentSetup.HasManagedRegistration
                ? T("Restart Windows if you have just registered the AORUS component.", "Если вы только что установили компонент AORUS, перезагрузите Windows.")
                : "");
            detail.Visibility = detail.Text.Length == 0 ? Visibility.Collapsed : Visibility.Visible;
        };
    }

    private async Task PrepareComponentsAsync()
    {
        if (preparingComponents || !CanPrepareComponents) return;
        preparingComponents = true;
        componentSetupStatus = T("Downloading and verifying the GIGABYTE notebook package…", "Загрузка и проверка пакета ноутбука GIGABYTE…");
        UpdateControls();
        try
        {
            await ComponentSetup.PrepareAsync(() => DispatcherQueue.TryEnqueue(() =>
            {
                componentSetupStatus = T("Waiting for Windows administrator approval…", "Ожидание подтверждения администратора Windows…");
                if (!exiting) UpdateControls();
            }));
            componentSetupStatus = ComponentSetup.HasManagedRegistration
                ? T("Component prepared. Restart Windows, then check hardware access.", "Компонент подготовлен. Перезагрузите Windows и проверьте доступ к оборудованию.")
                : T("The AORUS component is already registered. Check hardware access.", "Компонент AORUS уже зарегистрирован. Проверьте доступ к оборудованию.");
        }
        catch (Win32Exception error) when (error.NativeErrorCode == 1223)
        {
            componentSetupStatus = T("Registration cancelled. Downloaded files are available for retry.",
                "Регистрация отменена. Загруженные файлы можно использовать при повторной попытке.");
        }
        catch
        {
            componentSetupStatus = T("Component setup could not complete.", "Подготовка компонентов не завершилась.");
            throw;
        }
        finally
        {
            preparingComponents = false;
            if (!exiting) UpdateControls();
        }
    }
}
