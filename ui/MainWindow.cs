using System.Globalization;
using System.Text.Json;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Microsoft.Win32;
using Windows.Graphics;

namespace OpenGCC;

internal sealed partial class MainWindow : Window
{
    private enum Page { General, Monitoring, Cooling, Lighting, Storage, Settings, Updates }

    private sealed record PageView(StackPanel Body, List<(Control Control, Func<bool> Available)> Availability, Action Update);

    private static readonly string IconPath = Path.Combine(AppContext.BaseDirectory, "Assets", "OpenGCC.ico");
    private readonly bool smoke;
    private readonly Backend backend = new();
    private readonly Grid root = new();
    private readonly NavigationView navigation = new() { IsSettingsVisible = false, IsBackButtonVisible = NavigationViewBackButtonVisible.Collapsed };
    private readonly ContentControl pageHost = new() { HorizontalContentAlignment = HorizontalAlignment.Stretch };
    private readonly Dictionary<Page, PageView> pages = [];
    private StackPanel body = null!;
    private readonly TextBlock title = new() { FontSize = 32, FontWeight = Microsoft.UI.Text.FontWeights.SemiBold };
    private readonly TextBlock summary = new() { TextWrapping = TextWrapping.Wrap };
    private readonly InfoBar status = new() { IsClosable = true };
    private readonly DispatcherQueueTimer timer;
    private List<(Control Control, Func<bool> Available)> availability = [];
    private TrayIcon? tray;
    private HotkeyOsd? osd;
    private Page page;
    private JsonElement machine, system, telemetry, devices, lighting, disks, curve;
    private bool russian, visible, ready, exiting, busy, sampling;
    private int refreshGeneration;
    private Action updatePage = () => { };

    public MainWindow(bool smoke)
    {
        this.smoke = smoke;
        russian = ReadSetting("Russian") is int saved ? saved == 1 : CultureInfo.CurrentUICulture.TwoLetterISOLanguageName == "ru";
        Title = "OpenGCC";
        AppWindow.SetIcon(IconPath);
        SystemBackdrop = new MicaBackdrop();
        AppWindow.Resize(new SizeInt32(1120, 800));
        AppWindow.Closing += (sender, args) =>
        {
            if (exiting) return;
            args.Cancel = true;
            if (tray?.Connected == true && ReadSetting("CloseToTray") is not 0) HideWindow();
            else _ = ExitAsync();
        };
        Activated += (sender, args) =>
        {
            if (ready && visible && args.WindowActivationState != WindowActivationState.Deactivated)
                _ = RefreshAsync();
        };
        AppWindow.Changed += (_, args) =>
        {
            if (args.DidPresenterChange || args.DidVisibilityChange) UpdateTimer();
        };
        var content = new StackPanel { Padding = new Thickness(25, 18, 25, 25), Spacing = 14 };
        content.Children.Add(title);
        content.Children.Add(summary);
        content.Children.Add(status);
        content.Children.Add(pageHost);
        navigation.Content = new ScrollViewer { Content = content, VerticalScrollBarVisibility = ScrollBarVisibility.Auto };
        navigation.Loaded += (_, _) => SelectCurrentPage();
        navigation.SelectionChanged += (sender, args) =>
        {
            if (args.SelectedItem is NavigationViewItem { Tag: Page next } && next != page)
            {
                page = next;
                Render();
                if (ready) _ = RefreshAsync();
            }
        };
        TitleBar? chrome = null;
        if (AppWindowTitleBar.IsCustomizationSupported())
        {
            chrome = new TitleBar
            {
                Title = Title,
                IsPaneToggleButtonVisible = true,
                IconSource = new ImageIconSource
                {
                    ImageSource = new BitmapImage(new Uri("ms-appx:///Assets/OpenGCC.png"))
                }
            };
            chrome.PaneToggleRequested += (_, _) => navigation.IsPaneOpen = !navigation.IsPaneOpen;
            navigation.IsPaneToggleButtonVisible = false;
            root.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
            root.RowDefinitions.Add(new RowDefinition());
            root.Children.Add(chrome);
            Grid.SetRow(navigation, 1);
        }
        root.Children.Add(navigation);
        Content = root;
        if (chrome is not null)
        {
            ExtendsContentIntoTitleBar = true;
            SetTitleBar(chrome);
            AppWindow.TitleBar.ButtonBackgroundColor = Microsoft.UI.Colors.Transparent;
            AppWindow.TitleBar.ButtonInactiveBackgroundColor = Microsoft.UI.Colors.Transparent;
            root.ActualThemeChanged += (_, _) => SyncTitleBarTheme();
        }
        root.RequestedTheme = ReadSetting("Theme") switch { 1 => ElementTheme.Light, 2 => ElementTheme.Dark, _ => ElementTheme.Default };
        SyncTitleBarTheme();
        timer = DispatcherQueue.CreateTimer();
        timer.Interval = TimeSpan.FromSeconds(2);
        timer.Tick += async (_, _) => await SampleAsync();
        backend.Notification += (kind, data) => DispatcherQueue.TryEnqueue(() => OnBackend(kind, data));
        BuildNavigation();
        Render();
    }

    private void SyncTitleBarTheme()
    {
        if (ExtendsContentIntoTitleBar)
            AppWindow.TitleBar.PreferredTheme = root.ActualTheme switch
            {
                ElementTheme.Light => TitleBarTheme.Light,
                ElementTheme.Dark => TitleBarTheme.Dark,
                _ => TitleBarTheme.UseDefaultAppMode
            };
    }

    private string T(string english, string ru) => russian ? ru : english;

    private static object? ReadSetting(string key) => Registry.GetValue(@"HKEY_CURRENT_USER\Software\OpenGCC", key, null);
    private static void SaveSetting(string key, int value) => Registry.SetValue(@"HKEY_CURRENT_USER\Software\OpenGCC", key, value, RegistryValueKind.DWord);

    private string PageTitle(Page item) => item switch
    {
        Page.General => T("General", "Общие"),
        Page.Monitoring => T("Monitoring", "Мониторинг"),
        Page.Cooling => T("Cooling", "Охлаждение"),
        Page.Lighting => T("Lighting", "Подсветка"),
        Page.Storage => T("Storage", "Накопители"),
        Page.Updates => T("Updates", "Обновления"),
        _ => T("Settings", "Настройки")
    };

    private void BuildNavigation()
    {
        var glyphs = new[] { "\uE80F", "\uE9D9", "\uE81E", "\uE706", "\uEDA2", "\uE713", "\uE895" };
        navigation.MenuItems.Clear();
        foreach (Page item in Enum.GetValues<Page>().Where(CanShowPage))
        {
            var entry = new NavigationViewItem { Content = PageTitle(item), Tag = item, Icon = new FontIcon { Glyph = glyphs[(int)item] } };
            navigation.MenuItems.Add(entry);
        }
        if (navigation.IsLoaded) SelectCurrentPage();
    }

    private bool CanShowPage(Page item) => item != Page.Lighting || lighting.ValueKind == JsonValueKind.Object;

    private void SelectCurrentPage() => navigation.SelectedItem = navigation.MenuItems
        .OfType<NavigationViewItem>().FirstOrDefault(item => item.Tag is Page selected && selected == page);

    private void SetLighting(JsonElement data)
    {
        bool wasVisible = CanShowPage(Page.Lighting);
        lighting = data;
        if (wasVisible == CanShowPage(Page.Lighting)) return;
        if (!CanShowPage(page))
        {
            page = Page.General;
            Render();
        }
        BuildNavigation();
    }

    private async Task DetectLightingAsync()
    {
        try { SetLighting(await backend.CallAsync("lighting")); }
        catch { SetLighting(default); }
    }

    public async Task InitializeAsync()
    {
        if (!smoke)
        {
            tray = new TrayIcon(WinRT.Interop.WindowNative.GetWindowHandle(this), IconPath, ShowWindow, () => _ = ExitAsync(),
                T("Open", "Открыть"), T("Exit", "Выход"));
            if (!tray.Connected)
            {
                tray.Dispose();
                tray = null;
                ShowWindow();
                Report(T("Windows could not add the tray icon.", "Windows не смогла добавить значок в область уведомлений."), true);
            }
        }
        backend.Start(smoke);
        var state = await backend.CallAsync("state");
        var current = state.Property("machine");
        if (current.ValueKind == JsonValueKind.Object) machine = current;
        system = state.Property("system");
        ready = true;
        Render();
        if (!smoke && visible) await RefreshAsync();
    }

    public async Task RunSmokeTestAsync()
    {
        await backend.CallAsync("probe");
        await backend.CallAsync("devices");
        await backend.CallAsync("sample");
        await backend.CallAsync("disks");
        var initial = body;
        var savedSystem = system;
        var savedTelemetry = telemetry;
        system = JsonSerializer.SerializeToElement(new { temperature = 6800, profile = 1, source = 1 });
        telemetry = JsonSerializer.SerializeToElement(new { charge = 100, boost = true, mode = "Gaming" });
        UpdateControls();
        IEnumerable<ComboBox> Pickers(UIElement element) => element switch
        {
            ComboBox picker => [picker],
            Panel panel => panel.Children.SelectMany(Pickers),
            _ => []
        };
        ComboBox Picker(string header) => Pickers(initial).Single(picker => Equals(picker.Header, header));
        var charge = Picker(T("Charge limit", "Предел заряда"));
        var boost = Picker("AI GPU Boost");
        var temperature = Picker(T("Color temperature", "Цветовая температура"));
        if (charge.SelectedIndex != 2 || boost.SelectedIndex != 1 || temperature.SelectedIndex != 4 ||
            Picker(T("Scenario", "Сценарий")).Items.Count != 5)
            throw new InvalidOperationException("General controls did not display the current settings.");
        charge.SelectedIndex = 0;
        system = JsonSerializer.SerializeToElement(new { temperature = 6800, profile = 1, source = 0 });
        if (navigation.MenuItems.OfType<NavigationViewItem>().Any(item => Equals(item.Tag, Page.Lighting)))
            throw new InvalidOperationException("The lighting tab appeared without a valid device profile.");
        foreach (Page item in Enum.GetValues<Page>().Where(CanShowPage))
        {
            page = item;
            Render();
            if (navigation.IsLoaded) SelectCurrentPage();
            if (body.Children.Count == 0 || title.Text != PageTitle(item))
                throw new InvalidOperationException($"Could not render {item}.");
            if (item == Page.Cooling)
            {
                var modes = Pickers(body).Single(picker => Equals(picker.Header, T("Select mode", "Выбор режима")));
                if (modes.Items.Count != 5 || modes.Items.OfType<ComboBoxItem>().Any(mode => !mode.IsEnabled))
                    throw new InvalidOperationException("The cooling mode list changed on battery.");
            }
        }
        page = Page.General;
        Render();
        if (navigation.IsLoaded) SelectCurrentPage();
        if (!ReferenceEquals(body, initial) || charge.SelectedIndex != 0 || boost.SelectedIndex != 1 || temperature.SelectedIndex != 4)
            throw new InvalidOperationException("Navigation replaced the existing page and lost its draft.");
        system = savedSystem;
        telemetry = savedTelemetry;
    }

    public void ShowWindow()
    {
        if (exiting) return;
        visible = true;
        AppWindow.Show();
        if (AppWindow.Presenter is OverlappedPresenter presenter && presenter.State == OverlappedPresenterState.Minimized)
            presenter.Restore();
        Activate();
        UpdateTimer();
    }

    private void HideWindow()
    {
        visible = false;
        AppWindow.Hide();
        UpdateTimer();
    }

    public async Task ExitAsync()
    {
        if (exiting) return;
        exiting = true;
        timer.Stop();
        try
        {
            await backend.StopAsync();
        }
        catch (Exception error)
        {
            if (!smoke && visible)
            {
                var dialog = new ContentDialog
                {
                    Title = T("Hardware backend", "Аппаратный модуль"),
                    Content = error.Message,
                    CloseButtonText = T("Exit", "Выход"),
                    XamlRoot = root.XamlRoot
                };
                await dialog.ShowAsync();
            }
        }
        finally
        {
            tray?.Dispose();
            osd?.Dispose();
            Close();
        }
    }

    private bool Foreground => visible && AppWindow.Presenter is not OverlappedPresenter { State: OverlappedPresenterState.Minimized };
    private bool CoolingSensors => page is Page.Monitoring or Page.Cooling || page == Page.General && machine.Flag("connected") == true;
    private bool CanWrite => ready && !smoke && machine.Flag("writable") == true && system.Flag("access") == true &&
        system.Text("conflict") is null;

    private void UpdateTimer()
    {
        if (ready && Foreground && CoolingSensors && !exiting && !smoke) timer.Start();
        else timer.Stop();
    }

    private async Task SampleAsync()
    {
        if (busy || sampling || !Foreground || exiting) return;
        sampling = true;
        try
        {
            telemetry = await backend.CallAsync("sample");
            UpdateControls();
        }
        catch (Exception error)
        {
            if (machine.Flag("connected") == true) Report(error.Message, true);
        }
        finally { sampling = false; }
    }

    private async Task RefreshAsync()
    {
        if (!ready || smoke || busy || exiting) return;
        int generation = ++refreshGeneration;
        Page requested = page;
        try
        {
            var state = await backend.CallAsync("state");
            if (generation != refreshGeneration) return;
            system = state.Property("system");
            UpdateControls();
            switch (requested)
            {
                case Page.General:
                    devices = await backend.CallAsync("devices");
                    if (machine.Flag("connected") == true) await SampleAsync();
                    break;
                case Page.Cooling:
                    curve = await backend.CallAsync("curveState");
                    await SampleAsync();
                    break;
                case Page.Monitoring:
                    await SampleAsync();
                    break;
                case Page.Lighting:
                    await DetectLightingAsync();
                    break;
                case Page.Storage:
                    disks = await backend.CallAsync("disks");
                    break;
            }
            UpdateControls();
        }
        catch (Exception error)
        {
            if (generation == refreshGeneration) Report(error.Message, true);
        }
    }

    private void OnBackend(string kind, JsonElement data)
    {
        if (exiting) return;
        switch (kind)
        {
            case "machine":
                machine = data;
                UpdateControls();
                ShowComponentSetupPrompt();
                UpdateTimer();
                if (!smoke && machine.Flag("target") == true) _ = DetectLightingAsync();
                if (Foreground) _ = RefreshAsync();
                break;
            case "system":
                system = data;
                UpdateControls();
                if (Foreground && CoolingSensors) _ = SampleAsync();
                break;
            case "devices":
                devices = data;
                UpdateControls();
                break;
            case "fanHotkey":
                Osd(ModeName(data.String()));
                if (Foreground) _ = SampleAsync();
                break;
            case "touchpad":
                Osd(data.ValueKind == JsonValueKind.True ? T("Touchpad on", "Тачпад включён") : T("Touchpad off", "Тачпад выключен"));
                break;
            case "hotkey":
                var key = data.String();
                if (key == "KeyboardLight")
                {
                    Osd(T("Keyboard lighting", "Подсветка клавиатуры"));
                    if (Foreground && page == Page.Lighting) _ = RefreshAsync();
                }
                else if (key is "Wifi" or "BrightnessDown" or "BrightnessUp")
                {
                    if (Foreground && page == Page.General) _ = RefreshAsync();
                }
                break;
            case "changed":
                if (Foreground) _ = SampleAsync();
                break;
            case "error":
                Report(data.String() ?? T("Hardware error", "Аппаратная ошибка"), true);
                break;
            case "exit":
                ready = false;
                machine = default;
                telemetry = default;
                Report(T("The hardware backend stopped.", "Аппаратный модуль завершил работу."), true);
                UpdateTimer();
                UpdateControls();
                break;
        }
    }

    private void Osd(string message)
    {
        if (smoke || ReadSetting("FanOsd") is 0) return;
        try
        {
            osd ??= new HotkeyOsd();
            osd.Show(message, root.ActualTheme);
        }
        catch (Exception error) { Report(error.Message, true); }
    }

    public void Report(string message, bool error = false)
    {
        status.Message = message;
        status.Severity = error ? InfoBarSeverity.Error : InfoBarSeverity.Success;
        status.IsOpen = true;
    }

    private async Task RunAsync(string op, object? value, Action<JsonElement>? result = null,
        string? message = null, bool sampleAfter = false) => await RunExclusiveAsync(async () =>
    {
        var data = await backend.CallAsync(op, value);
        result?.Invoke(data);
        if (message is not null) Report(message);
    }, sampleAfter);

    private async Task RunExclusiveAsync(Func<Task> action, bool sampleAfter = false)
    {
        if (!ready || busy || exiting) return;
        Page startedOn = page;
        refreshGeneration++;
        busy = true;
        UpdateControls();
        try { await action(); }
        catch (Exception error) { Report(error.Message, true); }
        finally
        {
            busy = false;
            UpdateControls();
        }
        if (startedOn != page) await RefreshAsync();
        else if (sampleAfter) await SampleAsync();
    }

    private void Render()
    {
        title.Text = PageTitle(page);
        if (!pages.TryGetValue(page, out var view))
        {
            body = new StackPanel { Spacing = 18, MaxWidth = 1120 };
            availability = [];
            updatePage = () => { };
            switch (page)
            {
                case Page.General: BuildGeneral(); break;
                case Page.Monitoring: BuildMonitoring(); break;
                case Page.Cooling: BuildCooling(); break;
                case Page.Lighting: BuildLighting(); break;
                case Page.Storage: BuildStorage(); break;
                case Page.Settings: BuildSettings(); break;
                case Page.Updates: BuildComponentUpdates(); break;
            }
            view = new(body, availability, updatePage);
            pages.Add(page, view);
        }
        body = view.Body;
        availability = view.Availability;
        updatePage = view.Update;
        if (!ReferenceEquals(pageHost.Content, body))
        {
            pageHost.Content = body;
            status.IsOpen = false;
        }
        UpdateControls();
        UpdateTimer();
    }

    private void UpdateControls()
    {
        var supply = system.Number("source") switch
        {
            1 => T("AC power", "Питание от сети"),
            0 => T("On battery", "Питание от аккумулятора"),
            _ => T("Power source unavailable", "Источник питания неизвестен")
        };
        if (system.Number("battery") is { } percent) supply += $" · {percent}%";
        summary.Text = $"{machine.Text("label") ?? "OpenGCC"}   /   {supply}";
        updatePage();
        foreach (var (control, available) in availability) control.IsEnabled = !busy && available();
    }

    private string ModeName(string? mode) => mode switch
    {
        "Normal" => T("Standard", "Стандартный"),
        "Gaming" => T("Performance", "Производительный"),
        "Eco" => T("Quiet", "Экономичный"),
        "Maximum" => T("Turbo", "Турбо"),
        "Curve" => T("Custom curve", "Пользовательская кривая"),
        "Fixed" => T("Fixed speed", "Фиксированная скорость"),
        "Other" => T("Other", "Другой"),
        _ => "—"
    };

    private string AccessStatus()
    {
        if (!ready) return T("Connecting to the hardware backend…", "Подключение к аппаратному модулю…");
        if (machine.Flag("target") != true) return T("AORUS 5 SE4 was not detected.", "AORUS 5 SE4 не обнаружен.");
        if (system.Text("conflict") is { } process) return T($"Hardware control is in use by {process}.", $"Оборудованием управляет {process}.");
        if (NeedsElevation) return T("Windows requires administrator approval for firmware access in this session.",
            "Для доступа к прошивке в этом сеансе нужно подтверждение администратора.");
        if (machine.Flag("writable") != true) return machine.Text("reason") ??
            T("AORUS firmware write access is unavailable.", "Запись в прошивку AORUS недоступна.");
        return system.Flag("access") == true ? T("AORUS hardware control enabled", "Управление оборудованием AORUS включено") :
            T("Enable hardware control in Settings.", "Включите управление оборудованием в настройках.");
    }

    private bool NeedsElevation => machine.Text("reason")?.Contains("80041003", StringComparison.OrdinalIgnoreCase) == true &&
        !new System.Security.Principal.WindowsPrincipal(System.Security.Principal.WindowsIdentity.GetCurrent())
            .IsInRole(System.Security.Principal.WindowsBuiltInRole.Administrator);
}
