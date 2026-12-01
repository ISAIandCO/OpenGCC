using System.Diagnostics;
using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.Win32;

namespace OpenGCC;

internal sealed partial class MainWindow
{
    private static readonly int[][] PowerPresets = [[100, 100, 40, 70], [100, 100, 10, 45], [99, 85, 75, 90]];

    private static TextBlock Text(string value = "", int size = 14) =>
        new() { Text = value, FontSize = size, TextWrapping = TextWrapping.Wrap };

    private static Style Style(string name) => (Style)Application.Current.Resources[name];

    private static StackPanel Card(string heading)
    {
        var panel = new StackPanel
        {
            Padding = new Thickness(18),
            CornerRadius = new CornerRadius(12),
            BorderThickness = new Thickness(1),
            Spacing = 11,
            Style = Style("OpenGCCCard")
        };
        var title = Text(heading, 19);
        title.FontWeight = Microsoft.UI.Text.FontWeights.SemiBold;
        AutomationProperties.SetHeadingLevel(title, AutomationHeadingLevel.Level2);
        panel.Children.Add(title);
        return panel;
    }

    private void Pair(FrameworkElement first, FrameworkElement second)
    {
        var grid = new Grid { ColumnSpacing = 14, RowSpacing = 14 };
        grid.ColumnDefinitions.Add(new ColumnDefinition());
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(0) });
        grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        grid.Children.Add(first);
        grid.Children.Add(second);
        Grid.SetRow(second, 1);
        grid.SizeChanged += (_, args) =>
        {
            bool wide = args.NewSize.Width >= 680;
            grid.ColumnDefinitions[1].Width = wide ? new GridLength(1, GridUnitType.Star) : new GridLength(0);
            Grid.SetColumn(second, wide ? 1 : 0);
            Grid.SetRow(second, wide ? 0 : 1);
        };
        body.Children.Add(grid);
    }

    private Button ActionButton(string label, Func<Task> action, Func<bool>? available = null, bool accent = false)
    {
        var button = new Button { Content = label };
        if (accent) button.Style = Style("OpenGCCPrimaryButton");
        if (available is not null) availability.Add((button, available));
        button.Click += async (_, _) =>
        {
            try { await action(); }
            catch (Exception error) { Report(error.Message, true); }
        };
        return button;
    }

    private static ComboBox Choices(string label, IEnumerable<string> values, int selected = -1)
    {
        var combo = new ComboBox { Header = label, HorizontalAlignment = HorizontalAlignment.Stretch };
        foreach (string value in values) combo.Items.Add(value);
        combo.SelectedIndex = selected;
        return combo;
    }

    private static NumberBox NumberBox(string label, int min, int max, int value) =>
        new() { Header = label, Minimum = min, Maximum = max, Value = value, SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Compact };

    private string Reading(JsonElement data, string prop, string unit = "") =>
        data.Number(prop) is { } value ? $"{value}{unit}" : "—";

    private void BuildGeneral()
    {
        var power = Card(T("Power and charging", "Питание и зарядка"));
        var plan = Text();
        var profile = Choices(T("Windows power profile", "Профиль питания Windows"),
            [T("Balanced", "Баланс"), T("Performance", "Производительность"), T("Battery saver", "Экономия"), T("Custom", "Пользовательский")],
            system.Number("profile") ?? 0);
        var custom = new StackPanel { Spacing = 6 };
        var settings = new[]
        {
            NumberBox(T("CPU limit on AC (%)", "Предел CPU от сети (%)"), 50, 100, 100),
            NumberBox(T("CPU limit on battery (%)", "Предел CPU от аккумулятора (%)"), 50, 100, 100),
            NumberBox(T("Energy preference on AC (%)", "Оптимизация энергии от сети (%)"), 0, 100, 40),
            NumberBox(T("Energy preference on battery (%)", "Оптимизация энергии от аккумулятора (%)"), 0, 100, 70)
        };
        foreach (var box in settings) custom.Children.Add(box);
        bool profileEdited = false;
        void FillProfile()
        {
            var values = system.Property("profile_values");
            if (values.ValueKind == JsonValueKind.Array)
                for (int i = 0; i < settings.Length; i++) settings[i].Value = values[i].GetInt32();
        }
        FillProfile();
        custom.Visibility = profile.SelectedIndex == 3 ? Visibility.Visible : Visibility.Collapsed;
        profile.SelectionChanged += (_, _) =>
        {
            profileEdited = true;
            custom.Visibility = profile.SelectedIndex == 3 ? Visibility.Visible : Visibility.Collapsed;
        };
        power.Children.Add(plan);
        power.Children.Add(profile);
        power.Children.Add(custom);
        power.Children.Add(ActionButton(T("Apply profile", "Применить профиль"), async () =>
        {
            if (profile.SelectedIndex < 0 || settings.Any(box => double.IsNaN(box.Value))) return;
            int[] values = profile.SelectedIndex == 3 ? settings.Select(box => (int)box.Value).ToArray() : PowerPresets[profile.SelectedIndex];
            await RunAsync("power", values, data => { system = data; profileEdited = false; }, T("Power profile applied.", "Профиль питания применён."));
        }, () => ready, true));
        power.Children.Add(ActionButton(T("Restore previous plan", "Вернуть прежний план"),
            () => RunAsync("powerRestore", null, data => system = data, T("Windows plan restored.", "План Windows восстановлен.")), () => ready));
        var charge = Choices(T("Charge limit", "Предел заряда"), ["60%", "80%", "100%"]);
        var chargeNow = Text();
        availability.Add((charge, () => CanWrite && telemetry.Number("charge") is not null));
        power.Children.Add(charge);
        power.Children.Add(chargeNow);
        power.Children.Add(ActionButton(T("Apply limit", "Применить предел"), () =>
            RunAsync("charge", 60 + 20 * charge.SelectedIndex, sampleAfter: true),
            () => CanWrite && telemetry.Number("charge") is not null && charge.SelectedIndex >= 0));
        charge.SelectionChanged += (_, _) => UpdateControls();

        var screen = Card(T("Display and graphics", "Дисплей и графика"));
        var temperatures = Choices(T("Color temperature", "Цветовая температура"), ["5800 K", "6000 K", "6500 K", "6800 K", T("Custom", "Пользовательская")], 2);
        var customTemperature = NumberBox(T("White point (K)", "Точка белого (К)"), 5500, 7500, 6500);
        customTemperature.Visibility = Visibility.Collapsed;
        temperatures.SelectionChanged += (_, _) => customTemperature.Visibility = temperatures.SelectedIndex == 4 ? Visibility.Visible : Visibility.Collapsed;
        var currentTemperature = Text();
        screen.Children.Add(currentTemperature);
        screen.Children.Add(temperatures);
        screen.Children.Add(customTemperature);
        screen.Children.Add(ActionButton(T("Apply temperature", "Применить температуру"), () =>
        {
            int[] presets = [5800, 6000, 6500, 6800];
            var kelvin = temperatures.SelectedIndex == 4 ? customTemperature.Value : presets[Math.Max(0, temperatures.SelectedIndex)];
            return double.IsFinite(kelvin) ? RunAsync("temperature", (int)kelvin, data => system = data) : Task.CompletedTask;
        }, () => ready));
        screen.Children.Add(ActionButton(T("Restore original color", "Восстановить исходный цвет"),
            () => RunAsync("temperature", 0, data => system = data), () => ready));
        var boost = new ComboBox { Header = "AI GPU Boost", HorizontalAlignment = HorizontalAlignment.Stretch };
        boost.Items.Add(new ComboBoxItem { Content = "GIGABYTE AI GPU Boost", IsEnabled = false });
        boost.Items.Add(new ComboBoxItem { Content = "NVIDIA Dynamic Boost" });
        boost.Items.Add(new ComboBoxItem { Content = T("Off", "Выкл.") });
        var boostNow = Text();
        availability.Add((boost, () => CanWrite && telemetry.Flag("boost") is not null));
        screen.Children.Add(boost);
        screen.Children.Add(Text(T("GIGABYTE AI GPU Boost is managed by GCC profiles.", "Режимом GIGABYTE AI GPU Boost управляют профили GCC.")));
        screen.Children.Add(boostNow);
        screen.Children.Add(ActionButton(T("Apply boost setting", "Применить режим ускорения"),
            () => RunAsync("boost", boost.SelectedIndex == 1, sampleAfter: true),
            () => CanWrite && telemetry.Flag("boost") is not null && boost.SelectedIndex is 1 or 2));
        boost.SelectionChanged += (_, _) => UpdateControls();
        screen.Children.Add(ActionButton(T("Windows graphics settings", "Настройки графики Windows"), () => OpenSettingsAsync("ms-settings:display-advancedgraphics")));
        if (machine.Flag("target") == true)
            screen.Children.Add(ActionButton(T("NVIDIA Control Panel", "Панель управления NVIDIA"), () => OpenSettingsAsync(
                @"shell:AppsFolder\NVIDIACorp.NVIDIAControlPanel_56jybvy8sckqj!NVIDIACorp.NVIDIAControlPanel")));
        Pair(power, screen);

        var audio = Card(T("Display brightness and audio", "Яркость дисплея и звук"));
        var brightness = NumberBox(T("Brightness (%)", "Яркость (%)"), 0, 100, devices.Number("brightness") ?? 0);
        var volume = NumberBox(T("Volume (%)", "Громкость (%)"), 0, 100, devices.Number("volume") ?? 0);
        var observed = Text();
        audio.Children.Add(observed);
        audio.Children.Add(brightness);
        audio.Children.Add(ActionButton(T("Apply brightness", "Применить яркость"), () =>
            RunAsync("brightness", (int)brightness.Value, data => devices = data), () => ready && devices.Number("brightness") is not null));
        audio.Children.Add(volume);
        audio.Children.Add(ActionButton(T("Apply volume", "Применить громкость"), () =>
            RunAsync("volume", (int)volume.Value, data => devices = data), () => ready && devices.Number("volume") is not null));
        var mute = ActionButton(T("Mute", "Выключить звук"), () =>
            RunAsync("mute", devices.Flag("muted") != true, data => devices = data), () => ready && devices.Flag("muted") is not null);
        audio.Children.Add(mute);
        audio.Children.Add(ActionButton(T("Project to a display", "Вывод на экран"), () => OpenSettingsAsync(Path.Combine(Environment.SystemDirectory, "DisplaySwitch.exe"))));
        audio.Children.Add(ActionButton(T("Night light", "Ночной свет"), () => OpenSettingsAsync("ms-settings:nightlight")));

        var radios = Card(T("Wireless", "Беспроводная связь"));
        var wifi = ActionButton("Wi-Fi", () => RunAsync("wifi", devices.Flag("wifi") == false, data => devices = data),
            () => ready && devices.Flag("wifi") is not null);
        var bluetooth = ActionButton("Bluetooth", () => RunAsync("bluetooth", devices.Flag("bluetooth") == false, data => devices = data),
            () => ready && devices.Flag("bluetooth") is not null);
        radios.Children.Add(wifi);
        radios.Children.Add(ActionButton(T("Wi-Fi settings", "Настройки Wi-Fi"), () => OpenSettingsAsync("ms-settings:network-wifi")));
        radios.Children.Add(bluetooth);
        radios.Children.Add(ActionButton(T("Bluetooth settings", "Настройки Bluetooth"), () => OpenSettingsAsync("ms-settings:bluetooth")));
        Pair(audio, radios);
        JsonElement lastDevices = default;
        updatePage = () =>
        {
            plan.Text = T("Active plan", "Активный план") + " · " + (system.Text("plan") ?? "—");
            if (!profileEdited && custom.Visibility == Visibility.Collapsed) FillProfile();
            chargeNow.Text = T("Firmware limit", "Предел в прошивке") + " · " + Reading(telemetry, "charge", "%");
            currentTemperature.Text = system.Number("temperature") switch
            {
                0 => T("Original color", "Исходный цвет"),
                int kelvin => $"{kelvin} K",
                _ => T("Color setting unavailable", "Настройка цвета недоступна")
            };
            boostNow.Text = "NVIDIA Dynamic Boost · " + FlagLabel(telemetry.Flag("boost"));
            observed.Text = $"{T("Brightness", "Яркость")} {Reading(devices, "brightness", "%")}    {T("Volume", "Громкость")} {Reading(devices, "volume", "%")}";
            if (!devices.Equals(lastDevices))
            {
                lastDevices = devices;
                if (devices.Number("brightness") is { } currentBrightness) brightness.Value = currentBrightness;
                if (devices.Number("volume") is { } currentVolume) volume.Value = currentVolume;
            }
            mute.Content = devices.Flag("muted") == true ? T("Unmute", "Включить звук") : T("Mute", "Выключить звук");
            wifi.Content = "Wi-Fi · " + FlagLabel(devices.Flag("wifi"));
            bluetooth.Content = "Bluetooth · " + FlagLabel(devices.Flag("bluetooth"));
        };
    }

    private string FlagLabel(bool? enabled) => enabled switch
    {
        true => T("On", "Вкл."),
        false => T("Off", "Выкл."),
        _ => "—"
    };

    private static Task OpenSettingsAsync(string uri)
    {
        Process.Start(new ProcessStartInfo(uri) { UseShellExecute = true })?.Dispose();
        return Task.CompletedTask;
    }

    private void BuildMonitoring()
    {
        var cpu = Card(T("CPU and memory", "CPU и память"));
        var gpu = Card(T("Graphics and cooling", "Графика и охлаждение"));
        var cpuTemp = Text(size: 26);
        var cpuLoad = Text();
        var memory = Text();
        var gpuTemp = Text(size: 26);
        var fans = Text();
        var mode = Text();
        foreach (var item in new[] { cpuTemp, cpuLoad, memory }) cpu.Children.Add(item);
        foreach (var item in new[] { gpuTemp, fans, mode }) gpu.Children.Add(item);
        Pair(cpu, gpu);
        updatePage = () =>
        {
            cpuTemp.Text = $"CPU · {Reading(telemetry, "cpu", " °C")}";
            cpuLoad.Text = T("Processor utilization", "Загрузка процессора") + " · " + Reading(telemetry, "cpu_load", "%");
            memory.Text = T("Memory in use", "Использование памяти") + " · " + Reading(telemetry, "memory", "%");
            gpuTemp.Text = $"GPU · {Reading(telemetry, "gpu", " °C")}";
            fans.Text = FanReadings();
            mode.Text = T("Cooling mode", "Профиль охлаждения") + " · " + ModeName(telemetry.Text("mode"));
        };
    }

    private string FanReadings()
    {
        string rpm = T(" RPM", " об/мин");
        return $"{T("Fan 1", "Вентилятор 1")} · {Reading(telemetry, "rpm1", rpm)}   {Reading(telemetry, "duty1", "%")}\n" +
            $"{T("Fan 2", "Вентилятор 2")} · {Reading(telemetry, "rpm2", rpm)}   {Reading(telemetry, "duty2", "%")}";
    }

    private void BuildLighting()
    {
        var panel = Card(T("Keyboard backlight", "Подсветка клавиатуры"));
        var details = Text();
        var level = Choices(T("Brightness", "Яркость"), [T("Off", "Выкл."), T("Low", "Низкая"), T("High", "Высокая")]);
        var color = Choices(T("Static color", "Постоянный цвет"),
            [T("White", "Белый"), T("Red", "Красный"), T("Green", "Зелёный"), T("Blue", "Синий"), T("Amber", "Янтарный")]);
        availability.Add((level, () => CanWrite && lighting.ValueKind == JsonValueKind.Object));
        availability.Add((color, () => CanWrite && lighting.Flag("rgb") == true));
        panel.Children.Add(details);
        panel.Children.Add(level);
        panel.Children.Add(color);
        panel.Children.Add(ActionButton(T("Apply lighting", "Применить подсветку"),
            () => RunAsync("lightSet", new int?[] { level.SelectedIndex, lighting.Flag("rgb") == true && color.SelectedIndex >= 0 ? color.SelectedIndex : null },
                data => lighting = data), () => CanWrite && lighting.ValueKind == JsonValueKind.Object && level.SelectedIndex >= 0, true));
        level.SelectionChanged += (_, _) => UpdateControls();
        var previous = default(JsonElement);
        updatePage = () =>
        {
            details.Text = lighting.ValueKind == JsonValueKind.Object
                ? T("Current brightness", "Текущая яркость") + " · " + (level.Items[lighting.Number("brightness") is int index and >= 0 and <= 2 ? index : 0])
                : T("No supported keyboard lighting controller was detected.", "Поддерживаемый контроллер подсветки не обнаружен.");
            if (!lighting.Equals(previous))
            {
                previous = lighting;
                level.SelectedIndex = lighting.Number("brightness") is int brightness and >= 0 and <= 2 ? brightness : -1;
                color.SelectedIndex = lighting.Number("palette") is int entry and >= 0 and <= 4 ? entry : -1;
            }
        };
        body.Children.Add(panel);
    }

    private void BuildStorage()
    {
        var panel = Card(T("Physical drives", "Физические накопители"));
        var list = new StackPanel { Spacing = 12 };
        panel.Children.Add(list);
        var previous = default(JsonElement);
        updatePage = () =>
        {
            if (list.Children.Count > 0 && previous.Equals(disks)) return;
            previous = disks;
            list.Children.Clear();
            if (disks.ValueKind != JsonValueKind.Array || disks.GetArrayLength() == 0)
            {
                list.Children.Add(Text(T("Drive information unavailable.", "Сведения о накопителях недоступны.")));
                return;
            }
            foreach (var disk in disks.EnumerateArray())
            {
                var type = disk.Number("type") switch { 3 => "HDD", 4 => "SSD", 5 => "SCM", _ => "—" };
                var health = disk.Number("health") switch
                {
                    0 => T("Healthy", "Исправен"),
                    1 => T("Warning", "Предупреждение"),
                    2 => T("Unhealthy", "Неисправен"),
                    _ => T("Unknown", "Неизвестно")
                };
                var size = disk.Property("bytes").TryGetUInt64(out ulong bytes) ? $"{bytes / (1024d * 1024 * 1024):N1} {T("GiB", "ГиБ")}" : "—";
                var bus = disk.Number("bus") switch { 17 => "NVMe", 11 => "SATA", 7 => "USB", 10 => "SAS", _ => null };
                var firmware = disk.Text("firmware");
                var details = new[] { type, bus, size, health, string.IsNullOrWhiteSpace(firmware) ? null : $"FW {firmware}" };
                list.Children.Add(Text(disk.Text("name") ?? T("Unnamed drive", "Накопитель"), 16));
                list.Children.Add(Text(string.Join("   /   ", details.OfType<string>())));
            }
        };
        panel.Children.Add(ActionButton(T("Refresh", "Обновить"), () => RunAsync("disks", null, data => disks = data), () => ready));
        body.Children.Add(panel);
    }

    private void BuildSettings()
    {
        var appearance = Card(T("Appearance", "Оформление"));
        var theme = Choices(T("Theme", "Тема"), [T("System", "Системная"), T("Light", "Светлая"), T("Dark", "Тёмная")],
            ReadSetting("Theme") is int savedTheme and >= 0 and <= 2 ? savedTheme : 0);
        theme.SelectionChanged += (_, _) =>
        {
            if (theme.SelectedIndex < 0) return;
            root.RequestedTheme = (ElementTheme)theme.SelectedIndex;
            SaveSetting("Theme", theme.SelectedIndex);
        };
        var language = Choices(T("Language", "Язык"), ["English", "Русский"], russian ? 1 : 0);
        language.SelectionChanged += (_, _) =>
        {
            if (language.SelectedIndex < 0) return;
            russian = language.SelectedIndex == 1;
            SaveSetting("Russian", russian ? 1 : 0);
            tray?.SetLabels(T("Open", "Открыть"), T("Exit", "Выход"));
            BuildNavigation();
            Render();
        };
        appearance.Children.Add(theme);
        appearance.Children.Add(language);
        appearance.Children.Add(Preference(T("Hotkey on-screen display", "Экранная индикация клавиш"), ReadSetting("FanOsd") is not 0,
            enabled => SaveSetting("FanOsd", enabled ? 1 : 0)));

        var startup = Card(T("Startup and tray", "Автозапуск и область уведомлений"));
        startup.Children.Add(Preference(T("Start with Windows", "Запускать вместе с Windows"), AutoStart(null), enabled => AutoStart(enabled)));
        startup.Children.Add(Preference(T("Close to tray", "Сворачивать в область уведомлений при закрытии"),
            ReadSetting("CloseToTray") is not 0, enabled => SaveSetting("CloseToTray", enabled ? 1 : 0)));
        Pair(appearance, startup);
        var firmware = Card(T("AORUS hardware access", "Доступ к оборудованию AORUS"));
        var detail = Text();
        firmware.Children.Add(detail);
        firmware.Children.Add(ActionButton(T("Check access again", "Проверить доступ ещё раз"),
            async () => { await RunAsync("probe", null, data => machine = data); await RefreshAsync(); }, () => ready));
        var elevate = ActionButton(T("Restart as administrator", "Перезапустить от имени администратора"), async () =>
        {
            var process = new ProcessStartInfo(Environment.ProcessPath!) { UseShellExecute = true, Verb = "runas" };
            process.ArgumentList.Add("--wait-for");
            process.ArgumentList.Add(Environment.ProcessId.ToString());
            using var elevated = Process.Start(process);
            if (elevated is not null) await ExitAsync();
        });
        firmware.Children.Add(elevate);
        firmware.Children.Add(ActionButton(T("Enable hardware control", "Включить управление оборудованием"),
            () => RunAsync("hardwareAccess", true, data => system = data),
            () => ready && machine.Flag("writable") == true && system.Text("conflict") is null && system.Flag("access") != true, true));
        firmware.Children.Add(ActionButton(T("Disable hardware control", "Выключить управление оборудованием"),
            () => RunAsync("hardwareAccess", false, data => system = data), () => ready && system.Flag("access") == true));
        body.Children.Add(firmware);
        updatePage = () =>
        {
            detail.Text = AccessStatus();
            elevate.Visibility = NeedsElevation ? Visibility.Visible : Visibility.Collapsed;
        };
    }

    private ToggleSwitch Preference(string label, bool current, Action<bool> apply)
    {
        var toggle = new ToggleSwitch { Header = label, IsOn = current, OnContent = T("On", "Вкл."), OffContent = T("Off", "Выкл.") };
        bool reverting = false;
        toggle.Toggled += (_, _) =>
        {
            if (reverting || smoke) return;
            try { apply(toggle.IsOn); }
            catch (Exception error)
            {
                Report(error.Message, true);
                reverting = true;
                toggle.IsOn = !toggle.IsOn;
                reverting = false;
            }
        };
        return toggle;
    }

    private static bool AutoStart(bool? enabled)
    {
        const string path = @"Software\Microsoft\Windows\CurrentVersion\Run";
        using var key = Registry.CurrentUser.OpenSubKey(path, enabled is not null);
        var ownCommand = $"\"{Environment.ProcessPath}\" ";
        bool current = key?.GetValue("OpenGCC") is string command &&
            command.StartsWith(ownCommand, StringComparison.OrdinalIgnoreCase);
        if (enabled is null) return current;
        using var created = key is null ? Registry.CurrentUser.CreateSubKey(path) : null;
        var writable = key ?? created ?? throw new InvalidOperationException("Cannot open Windows startup settings.");
        if (enabled.Value) writable.SetValue("OpenGCC", ownCommand + "--start-hidden");
        else if (current) writable.DeleteValue("OpenGCC", false);
        return enabled.Value;
    }
}
