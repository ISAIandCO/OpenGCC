using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Security.Principal;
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
        if (commandLine.Length >= 2 && commandLine[1] == "--prepare-install")
        {
            try
            {
                if (commandLine.Length == 3 && MainWindow.ReadAorusBios() is not null)
                    await ComponentSetup.ImportProfilesAsync(commandLine[2]);
            }
            catch (Exception error)
            {
                Console.Error.WriteLine(error.Message);
                Environment.ExitCode = 1;
            }
            finally { Exit(); }
            return;
        }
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
        try
        {
            if (!smoke)
            {
                using var identity = WindowsIdentity.GetCurrent();
                var name = @"Local\OpenGCC.WinUI." + (identity.User?.Value ?? throw new InvalidOperationException("Windows user SID unavailable."));
                activate = new EventWaitHandle(false, EventResetMode.AutoReset, name + ".Activate");
                instance = new Mutex(false, name, out bool first);
                if (!first)
                {
                    if (!hidden) activate.Set();
                    Exit();
                    return;
                }
            }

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
            else
            {
                MessageBox(0, error.Message, "OpenGCC", 0x10);
                Exit();
            }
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

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int MessageBox(nint window, string message, string caption, uint flags);

    [DllImport("user32.dll")]
    internal static extern uint GetDpiForWindow(nint window);
}
