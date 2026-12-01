using System.Runtime.InteropServices;
using Microsoft.UI;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Windows.Graphics;
using Windows.UI.ViewManagement;

namespace OpenGCC;

internal sealed class HotkeyOsd : IDisposable
{
    private const int ExtendedStyle = -20;
    private const int ToolWindow = 0x80, NoActivate = 0x08000000;
    private readonly Window window = new();
    private readonly nint handle;
    private readonly DispatcherQueueTimer hide;
    private readonly TextBlock text = new()
    {
        FontSize = 16, TextWrapping = TextWrapping.Wrap,
        TextAlignment = TextAlignment.Center, VerticalAlignment = VerticalAlignment.Center
    };
    private readonly Border panel = new()
    {
        Padding = new Thickness(20, 12, 20, 12),
        BorderThickness = new Thickness(1), IsHitTestVisible = false
    };

    public HotkeyOsd()
    {
        panel.Child = text;
        AutomationProperties.SetLiveSetting(text, AutomationLiveSetting.Polite);
        window.Content = panel;
        var presenter = OverlappedPresenter.Create();
        presenter.SetBorderAndTitleBar(false, false);
        presenter.IsAlwaysOnTop = true;
        presenter.IsResizable = presenter.IsMinimizable = presenter.IsMaximizable = false;
        window.AppWindow.SetPresenter(presenter);
        window.AppWindow.IsShownInSwitchers = false;
        handle = WinRT.Interop.WindowNative.GetWindowHandle(window);
        var style = GetWindowLongPtr(handle, ExtendedStyle);
        SetWindowLongPtr(handle, ExtendedStyle, style | ToolWindow | NoActivate);
        hide = window.DispatcherQueue.CreateTimer();
        hide.Interval = TimeSpan.FromSeconds(2);
        hide.IsRepeating = false;
        hide.Tick += (_, _) => window.AppWindow.Hide();
    }

    public void Show(string message, ElementTheme theme)
    {
        var foreground = GetForegroundWindow();
        var display = foreground != 0
            ? DisplayArea.GetFromWindowId(Win32Interop.GetWindowIdFromWindow(foreground), DisplayAreaFallback.Primary)
            : DisplayArea.Primary;
        if (display is null) return;

        bool dark = theme == ElementTheme.Dark;
        if (new AccessibilitySettings().HighContrast)
        {
            var colors = new UISettings();
            panel.Background = new SolidColorBrush(colors.GetColorValue(UIColorType.Background));
            text.Foreground = panel.BorderBrush = new SolidColorBrush(colors.GetColorValue(UIColorType.Foreground));
        }
        else
        {
            panel.Background = new SolidColorBrush(dark ? ColorHelper.FromArgb(255, 36, 36, 36) : Colors.White);
            panel.BorderBrush = new SolidColorBrush(dark ? ColorHelper.FromArgb(255, 82, 82, 82) : ColorHelper.FromArgb(255, 214, 214, 214));
            text.Foreground = new SolidColorBrush(dark ? Colors.White : Colors.Black);
        }

        text.Text = message;
        var scale = Math.Max(96u, GetDpiForWindow(handle)) / 96.0;
        Place(display, scale);
        var placedScale = Math.Max(96u, GetDpiForWindow(handle)) / 96.0;
        if (placedScale != scale) Place(display, placedScale);
        window.AppWindow.Show(false);
        hide.Stop();
        hide.Start();
    }

    private void Place(DisplayArea display, double scale)
    {
        var work = display.WorkArea;
        int width = Math.Min(work.Width, (int)Math.Round(360 * scale));
        int height = Math.Min(work.Height, (int)Math.Round(72 * scale));
        int margin = (int)Math.Round(96 * scale);
        window.AppWindow.MoveAndResize(new RectInt32(
            work.X + (work.Width - width) / 2,
            work.Y + Math.Max(0, work.Height - height - margin), width, height), display);
    }

    public void Dispose()
    {
        hide.Stop();
        window.Close();
    }

    [DllImport("user32.dll")] private static extern nint GetForegroundWindow();
    [DllImport("user32.dll")] private static extern uint GetDpiForWindow(nint window);
    [DllImport("user32.dll", EntryPoint = "GetWindowLongPtrW")] private static extern nint GetWindowLongPtr(nint window, int index);
    [DllImport("user32.dll", EntryPoint = "SetWindowLongPtrW")] private static extern nint SetWindowLongPtr(nint window, int index, nint value);
}
