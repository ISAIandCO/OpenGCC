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
    private enum Page { General, Monitoring, Cooling, Battery, Automation, Lighting, Storage, Compatibility, Settings, Updates }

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
    private readonly DispatcherQueueTimer retry;
    private readonly DispatcherQueueTimer lease;
    private bool checkingLease;
    private List<(Control Control, Func<bool> Available)> availability = [];
    private TrayIcon? tray;
    private HotkeyOsd? osd;
    private Page page;
    private JsonElement machine, system, telemetry, devices, lighting, disks, curve;
    private bool russian, visible, ready, exiting, busy, connecting;
    private Task? pendingSample;
    private int retrySeconds = 1;
    private int refreshGeneration;
    private Action updatePage = () => { };

    public MainWindow(bool smoke)
    {
        this.smoke = smoke;
        russian = ReadSetting("Russian") is int saved ? saved == 1 : CultureInfo.CurrentUICulture.TwoLetterISOLanguageName == "ru";
        Title = "OpenGCC";
        AppWindow.SetIcon(IconPath);
        SystemBackdrop = new MicaBackdrop();
        var area = DisplayArea.GetFromWindowId(AppWindow.Id, DisplayAreaFallback.Nearest).WorkArea;
        var scale = Math.Max(96u, App.GetDpiForWindow(WinRT.Interop.WindowNative.GetWindowHandle(this))) / 96d;
        AppWindow.Resize(new SizeInt32(Math.Min(area.Width, (int)Math.Round(1120 * scale)),
            Math.Min(area.Height, (int)Math.Round(800 * scale))));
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
        lease = DispatcherQueue.CreateTimer();
        lease.Interval = TimeSpan.FromSeconds(15);
        lease.Tick += async (_, _) =>
        {
            if (checkingLease || !ready || exiting || smoke || machine.Flag("connected") != true) return;
            checkingLease = true;
            try { await backend.CallAsync("heartbeat"); }
            catch (Exception error) when (!exiting) { Report($"{DateTime.Now:HH:mm:ss} · {error.Message}", true); }
            catch (Exception) when (exiting) { }
            finally { checkingLease = false; }
        };
        retry = DispatcherQueue.CreateTimer();
        retry.IsRepeating = false;
        retry.Tick += async (_, _) =>
        {
            try { await ConnectAsync(); }
            catch (Exception error) { Report(error.Message, true); }
        };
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
        Page.Battery => T("Battery", "Аккумулятор"),
        Page.Compatibility => T("Compatibility", "Совместимость"),
        Page.Automation => T("Automation", "Автоматизация"),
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
        static string Glyph(Page item) => item switch
        {
            Page.General => "\uE80F", Page.Monitoring => "\uE9D9", Page.Cooling => "\uE81E",
            Page.Battery => "\uE83F", Page.Automation => "\uE945", Page.Lighting => "\uE706",
            Page.Storage => "\uEDA2", Page.Compatibility => "\uE9D5", Page.Updates => "\uE895",
            _ => "\uE713"
        };
        navigation.MenuItems.Clear();
        foreach (Page item in Enum.GetValues<Page>().Where(CanShowPage))
        {
            var entry = new NavigationViewItem { Content = PageTitle(item), Tag = item, Icon = new FontIcon { Glyph = Glyph(item) } };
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
        await ConnectAsync();
    }

    private async Task ConnectAsync()
    {
        if (connecting || ready || exiting) return;
        connecting = true;
        try
        {
            backend.Start(smoke);
            var state = await backend.CallAsync("state");
            if (exiting) return;
            var current = state.Property("machine");
            if (current.ValueKind == JsonValueKind.Object) machine = current;
            system = state.Property("system");
            ready = true;
            Render();
            if (!smoke && Foreground) await RefreshAsync();
            retrySeconds = 1;
        }
        catch (Exception error) when (!smoke && !exiting)
        {
            ready = false;
            Report(error.Message, true);
            try { await backend.StopAsync(); } catch (Exception stopError) { Report(stopError.Message, true); }
            ScheduleReconnect();
        }
        finally { connecting = false; }
    }

    private void ScheduleReconnect()
    {
        if (exiting || retry.IsRunning) return;
        retry.Interval = TimeSpan.FromSeconds(retrySeconds);
        retrySeconds = Math.Min(60, retrySeconds * 2);
        retry.Start();
    }

    public async Task RunSmokeTestAsync()
    {
        machine = await backend.CallAsync("probe");
        if (machine.Number("protocol") != 3 || machine.Flag("connected") != false || machine.Flag("writable") != false)
            throw new InvalidOperationException("Smoke session reached firmware.");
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
            ComboBox picker => new[] { picker },
            Panel panel => panel.Children.SelectMany(Pickers),
            _ => Array.Empty<ComboBox>()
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
                var apply = availability.Select(x => x.Control).OfType<Button>()
                    .Single(b => Equals(b.Content, T("Apply curve", "Применить кривую")));
                if (apply.IsEnabled)
                    throw new InvalidOperationException("Curve writes must be disabled on battery.");
            }
        }
        page = Page.General;
        Render();
        if (navigation.IsLoaded) SelectCurrentPage();
        if (!ReferenceEquals(body, initial) || charge.SelectedIndex != 0 || boost.SelectedIndex != 1 || temperature.SelectedIndex != 4)
            throw new InvalidOperationException("Navigation replaced the existing page and lost its draft.");
        var area = DisplayArea.GetFromWindowId(AppWindow.Id, DisplayAreaFallback.Nearest).WorkArea;
        if (AppWindow.Size.Width > area.Width || AppWindow.Size.Height > area.Height)
            throw new InvalidOperationException("The startup window exceeds the monitor's working area.");
        russian = !russian;
        pages.Clear();
        BuildNavigation();
        foreach (Page item in Enum.GetValues<Page>().Where(CanShowPage))
        {
            page = item;
            Render();
            if (title.Text != PageTitle(item) || body.Children.Count == 0)
                throw new InvalidOperationException($"Could not render the localized {item} page.");
        }
        system = savedSystem;
        telemetry = savedTelemetry;
        int generation = refreshGeneration;
        await backend.CallAsync("quit");
        using var recovery = new CancellationTokenSource(TimeSpan.FromSeconds(10));
        while (generation == refreshGeneration || !ready)
            await Task.Delay(50, recovery.Token);
        if ((await backend.CallAsync("state")).Property("system").ValueKind != JsonValueKind.Object)
            throw new InvalidOperationException("The read-only backend did not reconnect.");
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
        lease.Stop();
        retry.Stop();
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
    private bool CoolingSensors => page is Page.Monitoring or Page.Cooling || page == Page.Automation && automationSampling || page == Page.General && machine.Flag("connected") == true;
    private string? confirmedFanMode;
    private bool HasFirmwareProfile => machine.Text("firmware_profile") is not null;
    private bool FirmwareSupports(string key) => machine.Property("capabilities").Flag(key) == true;
    private bool CanWrite => ready && !smoke && machine.Flag("writable") == true && system.Flag("access") == true &&
        system.Text("conflict") is null;

    private void UpdateTimer()
    {
        updateBatteryVisibility?.Invoke();
        if (ready && Foreground && CoolingSensors && !exiting && !smoke) timer.Start();
        else timer.Stop();
    }

    private Task SampleAsync()
    {
        if (!ready || busy || !Foreground || !CoolingSensors || exiting) return Task.CompletedTask;
        if (pendingSample is { IsCompleted: false }) return pendingSample;
        return pendingSample = ReadSampleAsync(refreshGeneration);
    }

    private async Task ReadSampleAsync(int generation)
    {
        try
        {
            var data = await backend.CallAsync("sample");
            if (generation != refreshGeneration || exiting) return;
            telemetry = data;
            confirmedFanMode = data.Text("mode");
            UpdateControls();
        }
        catch (Exception error)
        {
            if (generation != refreshGeneration || exiting) return;
            telemetry = default;
            UpdateControls();
            if (machine.Flag("connected") == true) Report(error.Message, true);
        }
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
                    var deviceState = await backend.CallAsync("devices");
                    if (generation != refreshGeneration) return;
                    devices = deviceState;
                    if (machine.Flag("connected") == true) await SampleAsync();
                    break;
                case Page.Cooling:
                    var curveState = await backend.CallAsync("curveState");
                    if (generation != refreshGeneration) return;
                    curve = curveState;
                    await SampleAsync();
                    break;
                case Page.Monitoring:
                    await SampleAsync();
                    break;
                case Page.Lighting:
                    await DetectLightingAsync();
                    break;
                case Page.Storage:
                    var diskState = await backend.CallAsync("disks");
                    if (generation != refreshGeneration) return;
                    disks = diskState;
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
                if (!smoke && machine.Flag("connected") == true)
                {
                    lease.Interval = TimeSpan.FromSeconds(machine.Flag("curveQualified") == true && machine.Flag("writable") == true ? 2 : 15);
                    lease.Start();
                }
                else lease.Stop();
                if (machine.Flag("connected") != true)
                {
                    telemetry = curve = default;
                    confirmedFanMode = null;
                }
                UpdateControls();
                UpdateTimer();
                if (!smoke && FirmwareSupports("keyboardQuery")) _ = DetectLightingAsync();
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
            case "brightness":
                ApplyBrightnessState(data);
                UpdateControls();
                break;
            case "fanHotkey":
                confirmedFanMode = data.String();
                UpdateControls();
                Osd(ModeName(confirmedFanMode));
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
                else if (key == "Ai")
                {
                    Osd(T("Automatic GIGABYTE AI profiles are unavailable.", "Автоматические профили GIGABYTE AI недоступны."));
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
                refreshGeneration++;
                ready = false;
                machine = system = devices = telemetry = curve = disks = default;
                confirmedFanMode = null;
                SetLighting(default);
                Report(T("The hardware backend stopped. Reconnecting…", "Аппаратный модуль завершил работу. Восстанавливаю подключение…"), true);
                UpdateTimer();
                UpdateControls();
                ScheduleReconnect();
                break;
        }
    }

    private void ApplyBrightnessState(JsonElement data)
    {
        if (data.Number("brightness") is not int brightness) return;
        devices = JsonSerializer.SerializeToElement(new
        {
            brightness,
            volume = devices.Number("volume"),
            muted = devices.Flag("muted"),
            wifi = devices.Flag("wifi"),
            bluetooth = devices.Flag("bluetooth")
        });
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
        try
        {
            await action();
        }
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
                case Page.Battery: updatePage = BatteryHealthPage(); break;
                case Page.Automation: updatePage = AutomationPage(); break;
                case Page.Compatibility: updatePage = CompatibilityPage(); break;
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
        if (!HasFirmwareProfile) return T("No verified firmware profile for this hardware.", "Для этого оборудования нет подтверждённого профиля прошивки.");
        if (system.Text("conflict") is { } process) return T($"Hardware control is in use by {process}.", $"Оборудованием управляет {process}.");
        if (machine.Text("reason") is { } serviceError && serviceError.StartsWith("OpenGCC hardware service:", StringComparison.Ordinal))
            return T($"Hardware service unavailable. {serviceError[(serviceError.IndexOf(':') + 1)..].Trim()}",
                $"Служба оборудования недоступна. {serviceError[(serviceError.IndexOf(':') + 1)..].Trim()}");
        if (machine.Text("reason")?.Contains("80041010", StringComparison.OrdinalIgnoreCase) == true)
            return T("The OpenGCC firmware schema is missing. Install or repair the hardware service.",
                "Отсутствует схема прошивки OpenGCC. Установите или восстановите службу оборудования.");
        if (machine.Flag("writable") != true) return machine.Text("reason") ??
            T("Firmware write access is unavailable.", "Запись в прошивку недоступна.");
        return system.Flag("access") == true ? T("Firmware control enabled", "Управление прошивкой включено") :
            T("Enable hardware control in Settings.", "Включите управление оборудованием в настройках.");
    }

}
