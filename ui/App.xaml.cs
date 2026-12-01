using System.Diagnostics;
using Microsoft.UI.Xaml;

namespace OpenGCC;

public partial class App : Application
{
    private Mutex? instance;
    private EventWaitHandle? activate;
    private RegisteredWaitHandle? activationListener;
    private MainWindow? window;

    public App() => InitializeComponent();

    protected override async void OnLaunched(LaunchActivatedEventArgs args)
    {
        var commandLine = Environment.GetCommandLineArgs();
        bool smoke = commandLine.Contains("--smoke-test");
        bool hidden = !smoke && (commandLine.Contains("--start-hidden") || commandLine.Contains("--tray"));
        int waitIndex = Array.IndexOf(commandLine, "--wait-for");
        if (waitIndex >= 0 && waitIndex + 1 < commandLine.Length && int.TryParse(commandLine[waitIndex + 1], out int previous))
        {
            try
            {
                using var parent = Process.GetProcessById(previous);
                if (parent.ProcessName == "OpenGCC")
                    await parent.WaitForExitAsync().WaitAsync(TimeSpan.FromSeconds(50));
            }
            catch (ArgumentException) { }
            catch (TimeoutException) { Exit(); return; }
        }
        if (!smoke)
        {
            activate = new EventWaitHandle(false, EventResetMode.AutoReset, @"Local\OpenGCC.WinUI.Activate");
            instance = new Mutex(false, @"Local\OpenGCC.WinUI", out bool first);
            if (!first)
            {
                if (!hidden) activate.Set();
                Exit();
                return;
            }
        }

        try
        {
            window = new MainWindow(smoke);
            if (activate is not null)
                activationListener = ThreadPool.RegisterWaitForSingleObject(activate,
                    (_, _) => window.DispatcherQueue.TryEnqueue(window.ShowWindow), null, -1, false);
            window.Closed += (_, _) =>
            {
                activationListener?.Unregister(null);
                activate?.Dispose();
                instance?.Dispose();
            };
            if (!hidden) window.ShowWindow();
            await window.InitializeAsync();
            if (smoke)
            {
                await window.RunSmokeTestAsync();
                Environment.ExitCode = 0;
            }
        }
        catch (Exception error)
        {
            if (smoke)
            {
                File.WriteAllText(Path.Combine(Path.GetTempPath(), "OpenGCC-smoke-test-error.txt"), error.ToString());
                Environment.ExitCode = 1;
            }
            else if (window is not null)
                window.Report(error.Message, true);
        }
        finally
        {
            if (smoke)
            {
                if (window is not null) await window.ExitAsync();
                Exit();
            }
        }
    }
}
