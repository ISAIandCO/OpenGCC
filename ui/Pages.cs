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
    private int[][] PowerPresets => system.Property("presets") is { ValueKind: JsonValueKind.Array } presets
        ? presets.Deserialize<int[][]>() ?? [] : [];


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

    private static ComboBox Choices(string label, string[] values, int selected = -1)
    {
        var combo = new ComboBox { Header = label, HorizontalAlignment = HorizontalAlignment.Stretch };
        foreach (string value in values) combo.Items.Add(value);
        combo.SelectedIndex = selected;
        return combo;
    }

    private static NumberBox NumberBox(string label, int min, int max, int value) =>
        new() { Header = label, Minimum = min, Maximum = max, Value = value, SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Compact };

    private static Action<T> FollowReadback<T>(Func<T> read, Action<T> write, Func<int>? revision = null)
    {
        T previous = read();
        int? applied = revision?.Invoke();
        return value =>
        {
            var current = read();
            int? latest = revision?.Invoke();
            bool following = applied != latest || EqualityComparer<T>.Default.Equals(current, previous);
            previous = value;
            applied = latest;
            if (following && !EqualityComparer<T>.Default.Equals(current, value)) write(value);
        };
    }

    private Action<int> FollowSelection(ComboBox input, bool scenarioSetting = false) =>
        FollowReadback(() => input.SelectedIndex, value => input.SelectedIndex = value, scenarioSetting ? () => scenarioRevision : null);

    private Action<double> FollowNumber(NumberBox input, bool scenarioSetting = false) =>
        FollowReadback(() => input.Value, value => input.Value = value, scenarioSetting ? () => scenarioRevision : null);

    private string Reading(JsonElement data, string prop, string unit = "") =>
        data.Number(prop) is { } value ? $"{value}{unit}" : "—";

    private void BuildGeneral()
    {
        var updateScenarios = BuildScenarios();
        var power = Card(T("Power and charging", "Питание и зарядка"));
        var plan = Text();
        var profile = Choices(T("Windows power profile", "Профиль питания Windows"),
            [T("Balanced", "Баланс"), T("Performance", "Производительность"), T("Battery saver", "Экономия"), T("Custom", "Пользовательский")],
            system.Number("profile") ?? -1);
        var custom = new StackPanel { Spacing = 6 };
        var settings = new[]
        {
            NumberBox(T("CPU limit on AC (%)", "Предел CPU от сети (%)"), 50, 100, 100),
            NumberBox(T("CPU limit on battery (%)", "Предел CPU от аккумулятора (%)"), 50, 100, 100),
            NumberBox(T("Energy preference on AC (%)", "Оптимизация энергии от сети (%)"), 0, 100, 40),
            NumberBox(T("Energy preference on battery (%)", "Оптимизация энергии от аккумулятора (%)"), 0, 100, 70)
        };
        foreach (var box in settings) custom.Children.Add(box);
        var setProfile = FollowSelection(profile, scenarioSetting: true);
        var setPowerValues = settings.Select(box => FollowNumber(box, scenarioSetting: true)).ToArray();
        void FillProfile()
        {
            var values = system.Property("profile_values");
            if (values.ValueKind == JsonValueKind.Array)
                for (int i = 0; i < settings.Length; i++) setPowerValues[i](values[i].GetInt32());
        }
        FillProfile();
        custom.Visibility = profile.SelectedIndex == 3 ? Visibility.Visible : Visibility.Collapsed;
        profile.SelectionChanged += (_, _) =>
        {
            custom.Visibility = profile.SelectedIndex == 3 ? Visibility.Visible : Visibility.Collapsed;
            UpdateControls();
        };
        power.Children.Add(plan);
        power.Children.Add(profile);
        power.Children.Add(custom);
        power.Children.Add(ActionButton(T("Apply profile", "Применить профиль"), async () =>
        {
            if (profile.SelectedIndex < 0 || profile.SelectedIndex == 3 && settings.Any(box => !double.IsFinite(box.Value))) return;
            int[] values = profile.SelectedIndex == 3 ? settings.Select(box => (int)box.Value).ToArray() : PowerPresets[profile.SelectedIndex];
            await RunAsync("power", values, data => system = data, T("Power profile applied.", "Профиль питания применён."));
        }, () => ready && profile.SelectedIndex >= 0 && (profile.SelectedIndex == 3 || profile.SelectedIndex < PowerPresets.Length), true));
        power.Children.Add(ActionButton(T("Restore previous plan", "Вернуть прежний план"),
            () => RunAsync("powerRestore", null, data => system = data, T("Windows plan restored.", "План Windows восстановлен.")),
            () => ready && system.Flag("managed_plan") == true));
        var charge = Choices(T("Charge limit", "Предел заряда"), ["60%", "80%", "100%"]);
        var setCharge = FollowSelection(charge);
        var chargeNow = Text();
        availability.Add((charge, () => CanWrite && FirmwareSupports("charge") && telemetry.Number("charge") is not null));
        power.Children.Add(charge);
        power.Children.Add(chargeNow);
        power.Children.Add(ActionButton(T("Apply limit", "Применить предел"), () =>
            RunAsync("charge", 60 + 20 * charge.SelectedIndex, sampleAfter: true),
            () => CanWrite && FirmwareSupports("charge") && telemetry.Number("charge") is not null && charge.SelectedIndex >= 0));
        charge.SelectionChanged += (_, _) => UpdateControls();

        var screen = Card(T("Display and graphics", "Дисплей и графика"));
        int[] temperaturePresets = [0, 5800, 6000, 6500, 6800];
        var temperatures = Choices(T("Color temperature", "Цветовая температура"),
            [T("Original color", "Исходный цвет"), "5800 K", "6000 K", "6500 K", "6800 K", T("Custom", "Пользовательская")]);
        var customTemperature = NumberBox(T("White point (K)", "Точка белого (К)"), 5500, 7500, 6500);
        var setTemperature = FollowSelection(temperatures, scenarioSetting: true);
        var setCustomTemperature = FollowNumber(customTemperature, scenarioSetting: true);
        customTemperature.Visibility = Visibility.Collapsed;
        temperatures.SelectionChanged += (_, _) =>
        {
            customTemperature.Visibility = temperatures.SelectedIndex == temperaturePresets.Length ? Visibility.Visible : Visibility.Collapsed;
            UpdateControls();
        };
        var currentTemperature = Text();
        screen.Children.Add(currentTemperature);
        screen.Children.Add(temperatures);
        screen.Children.Add(customTemperature);
        screen.Children.Add(ActionButton(T("Apply temperature", "Применить температуру"), () =>
        {
            if (temperatures.SelectedIndex < 0) return Task.CompletedTask;
            var kelvin = temperatures.SelectedIndex == temperaturePresets.Length ? customTemperature.Value : temperaturePresets[temperatures.SelectedIndex];
            return double.IsFinite(kelvin) ? RunAsync("temperature", (int)kelvin, data => system = data) : Task.CompletedTask;
        }, () => ready && temperatures.SelectedIndex >= 0));
        screen.Children.Add(ActionButton(T("Restore original color", "Восстановить исходный цвет"),
            () => RunAsync("temperature", 0, data => system = data), () => ready));
        var boost = new ComboBox { Header = "AI GPU Boost", HorizontalAlignment = HorizontalAlignment.Stretch };
        boost.Items.Add(new ComboBoxItem { Content = "GIGABYTE AI GPU Boost", IsEnabled = false });
        boost.Items.Add(new ComboBoxItem { Content = "NVIDIA Dynamic Boost" });
        boost.Items.Add(new ComboBoxItem { Content = T("Off", "Выкл.") });
        var setBoost = FollowSelection(boost, scenarioSetting: true);
        var boostNow = Text();
        availability.Add((boost, () => CanWrite && FirmwareSupports("boost") && telemetry.Flag("boost") is not null));
        screen.Children.Add(boost);
        screen.Children.Add(Text(T("GIGABYTE AI GPU Boost is managed by GCC profiles.", "Режимом GIGABYTE AI GPU Boost управляют профили GCC.")));
        screen.Children.Add(boostNow);
        screen.Children.Add(ActionButton(T("Apply boost setting", "Применить режим ускорения"),
            () => RunAsync("boost", boost.SelectedIndex == 1, sampleAfter: true),
            () => CanWrite && FirmwareSupports("boost") && telemetry.Flag("boost") is not null && boost.SelectedIndex is 1 or 2));
        boost.SelectionChanged += (_, _) => UpdateControls();
        screen.Children.Add(ActionButton(T("Windows graphics settings", "Настройки графики Windows"), () => OpenSettingsAsync("ms-settings:display-advancedgraphics")));
        var nvidiaPanel = ActionButton(T("NVIDIA Control Panel", "Панель управления NVIDIA"), () => OpenSettingsAsync(
            @"shell:AppsFolder\NVIDIACorp.NVIDIAControlPanel_56jybvy8sckqj!NVIDIACorp.NVIDIAControlPanel"));
        screen.Children.Add(nvidiaPanel);
        Pair(power, screen);

        var audio = Card(T("Display brightness and audio", "Яркость дисплея и звук"));
        var brightness = NumberBox(T("Brightness (%)", "Яркость (%)"), 0, 100, devices.Number("brightness") ?? 0);
        var volume = NumberBox(T("Volume (%)", "Громкость (%)"), 0, 100, devices.Number("volume") ?? 0);
        var setBrightness = FollowNumber(brightness);
        var setVolume = FollowNumber(volume);
        var observed = Text();
        audio.Children.Add(observed);
        audio.Children.Add(brightness);
        audio.Children.Add(ActionButton(T("Apply brightness", "Применить яркость"), () =>
            RunAsync("brightness", (int)brightness.Value, ApplyBrightnessState), () => ready && devices.Number("brightness") is not null));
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
        updatePage = () =>
        {
            updateScenarios();
            plan.Text = T("Active plan", "Активный план") + " · " + (system.Text("plan") ?? "—");
            setProfile(system.Number("profile") ?? -1);
            FillProfile();
            chargeNow.Text = T("Firmware limit", "Предел в прошивке") + " · " + Reading(telemetry, "charge", "%");
            setCharge(telemetry.Number("charge") switch { 60 => 0, 80 => 1, 100 => 2, _ => -1 });
            int? kelvin = system.Number("temperature");
            currentTemperature.Text = kelvin switch
            {
                0 => T("Original color", "Исходный цвет"),
                int value => $"{value} K",
                _ => T("Color setting unavailable", "Настройка цвета недоступна")
            };
            if (kelvin is int actual)
            {
                int preset = Array.IndexOf(temperaturePresets, actual);
                if (preset < 0) setCustomTemperature(actual);
                setTemperature(preset < 0 ? temperaturePresets.Length : preset);
            }
            else setTemperature(-1);
            boostNow.Text = T("Firmware flag", "Флаг прошивки") + " · " + FlagLabel(telemetry.Flag("boost")) +
                T(" · Power gain not measured", " · Прирост мощности не измерен");
            setBoost(telemetry.Flag("boost") switch { true => 1, false => 2, _ => -1 });
            nvidiaPanel.Visibility = machine.Flag("nvidia") == true ? Visibility.Visible : Visibility.Collapsed;
            observed.Text = $"{T("Brightness", "Яркость")} {Reading(devices, "brightness", "%")}    {T("Volume", "Громкость")} {Reading(devices, "volume", "%")}";
            if (devices.Number("brightness") is { } currentBrightness) setBrightness(currentBrightness);
            if (devices.Number("volume") is { } currentVolume) setVolume(currentVolume);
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
        var graphics = Card(T("Display routing and processor policy", "Маршруты дисплеев и параметры процессора"));
        var readings = Text();
        graphics.Children.Add(Text(T("A single DXGI and NVML query may wake the GPU. Scan-out does not identify the rendering GPU. MUX and disconnected ports remain unknown.",
            "Разовый запрос DXGI и NVML может разбудить GPU. Вывод изображения и рендеринг могут выполняться на разных GPU. MUX и отключённые порты не определены.")));
        graphics.Children.Add(ActionButton(T("Read once", "Считать один раз"), () => RunExclusiveAsync(async () =>
        {
            readings.Text = T("Reading…", "Чтение…");
            var policy = await backend.CallAsync("cpuPolicy");
            string PairText(string key)
            {
                var pair = policy.Property(key);
                return pair.ValueKind == JsonValueKind.Array && pair.GetArrayLength() == 2
                    ? string.Join(" / ", pair.EnumerateArray().Select(v => v.ValueKind == JsonValueKind.Number ? v.GetRawText() : "—")) : "—";
            }
            var lines = new List<string> { $"PowrProf · AC / DC · PERFEPP1 {PairText("epp1")} · PERFBOOSTMODE {PairText("boost")}" };
            readings.Text = string.Join('\n', lines);
            var adapters = await backend.CallAsync("topology");
            foreach (var adapter in adapters.EnumerateArray())
            {
                lines.Add($"DXGI · {adapter.Text("name")} · {adapter.Text("luid")}");
                foreach (var output in adapter.Property("outputs").EnumerateArray())
                {
                    var rate = output.Number("denominator") is > 0
                        ? $"{output.Number("numerator")}/{output.Number("denominator")} Hz" : "—";
                    lines.Add($"   {output.Text("source")} → {output.Text("connection")} #{output.Number("target")} · {rate}");
                }
            }
            readings.Text = string.Join('\n', lines);
            bool ru = russian;
            lines.Add(await Task.Run(() => GraphicsSnapshot.Read(adapters, ru)));
            lines.Add(T($"One sample at {DateTime.Now:T}. Ampere laptop GPU power uses a one-second average. A limit does not establish write access or a Boost gain.",
                $"Разовый замер в {DateTime.Now:T}. Мощность мобильных Ampere усредняется за секунду. Значение лимита не подтверждает возможность записи или прирост от Boost."));
            readings.Text = string.Join('\n', lines);
        }), () => ready && !smoke, true));
        graphics.Children.Add(readings);
        graphics.Children.Add(ActionButton(T("Windows graphics preferences", "Параметры графики Windows"),
            () => OpenSettingsAsync("ms-settings:display-advancedgraphics"), () => !smoke));
        graphics.Children.Add(ActionButton(T("Advanced display settings", "Дополнительные параметры дисплея"),
            () => OpenSettingsAsync("ms-settings:display-advanced"), () => !smoke));
        AddObservations(graphics);
        body.Children.Add(graphics);
        var recordSample = AddSampleHistory();
        updatePage = () =>
        {
            recordSample();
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
        string warning = telemetry.Number("rpm2") == 0 && telemetry.Number("duty2") is > 0
            ? T(" · Rotation unconfirmed. Check fan 2.", " · Вращение не подтверждено. Проверьте вентилятор 2.")
            : "";
        return $"{T("Fan 1", "Вентилятор 1")} · {Reading(telemetry, "rpm1", rpm)}   {Reading(telemetry, "duty1", "%")}\n" +
            $"{T("Fan 2", "Вентилятор 2")} · {Reading(telemetry, "rpm2", rpm)}   {Reading(telemetry, "duty2", "%")}{warning}";
    }

    private void BuildLighting()
    {
        var panel = Card(T("Keyboard backlight", "Подсветка клавиатуры"));
        var details = Text();
        var level = NumberBox(T("Brightness (%)", "Яркость (%)"), 0, 100, lighting.Number("brightness") ?? 0);
        var color = Choices(T("Static color", "Постоянный цвет"),
            [T("White", "Белый"), T("Red", "Красный"), T("Green", "Зелёный"), T("Blue", "Синий"), T("Amber", "Янтарный")]);
        var setLevel = FollowNumber(level, scenarioSetting: true);
        var setColor = FollowSelection(color);
        availability.Add((level, () => CanWrite && lighting.ValueKind == JsonValueKind.Object));
        availability.Add((color, () => CanWrite && lighting.Flag("rgb") == true));
        panel.Children.Add(details);
        panel.Children.Add(level);
        panel.Children.Add(color);
        panel.Children.Add(ActionButton(T("Apply lighting", "Применить подсветку"),
            () => RunAsync("lightSet", new int?[] { (int)level.Value, lighting.Flag("rgb") == true && color.SelectedIndex >= 0 ? color.SelectedIndex : null },
                data => { lighting = data; if (lighting.Number("brightness") is int percent) level.Value = percent; }),
            () => CanWrite && lighting.ValueKind == JsonValueKind.Object && double.IsFinite(level.Value), true));
        level.ValueChanged += (_, _) => UpdateControls();
        updatePage = () =>
        {
            details.Text = lighting.ValueKind == JsonValueKind.Object
                ? T("Current brightness", "Текущая яркость") + " · " + Reading(lighting, "brightness", "%")
                : T("No supported keyboard lighting controller was detected.", "Поддерживаемый контроллер подсветки не обнаружен.");
            if (lighting.Number("brightness") is int brightness) setLevel(brightness);
            setColor(lighting.Number("palette") is int entry and >= 0 and <= 4 ? entry : -1);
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
                var counters = new List<string>();
                if (disk.Number("wear") is int wear)
                    counters.Add($"{T("Estimated life remaining", "Остаток ресурса (оценка)")} · {Math.Max(0, 100 - wear)}%");
                else if (type == "SSD" || bus == "NVMe")
                    counters.Add(T("Estimated life remaining · —", "Остаток ресурса (оценка) · —"));
                if (disk.Number("temperature") is int celsius)
                    counters.Add($"{T("Temperature", "Температура")} · {celsius} °C");
                if (disk.Property("power_on_hours") is { ValueKind: JsonValueKind.Number } hours && hours.TryGetUInt64(out ulong time))
                    counters.Add($"{T("Power-on time", "Наработка")} · {time:N0} {T("h", "ч")}");
                if (disk.Property("bytes_written") is { ValueKind: JsonValueKind.Number } write && write.TryGetUInt64(out ulong written))
                    counters.Add($"{T("Written", "Записано")} · {written / 1_000_000_000_000d:N2} {T("TB", "ТБ")}");
                if (disk.Property("bytes_read") is { ValueKind: JsonValueKind.Number } read && read.TryGetUInt64(out ulong readBytes))
                    counters.Add($"{T("Read", "Прочитано")} · {readBytes / 1_000_000_000_000d:N2} {T("TB", "ТБ")}");
                if (bus == "NVMe" && disk.Number("warning") is int warnings)
                {
                    counters.Add($"{T("Critical warning bits", "Флаги предупреждений")} · 0x{warnings:X2}");
                    if (disk.Number("wear") is int used)
                        counters.Add($"{T("Endurance used (estimate)", "Использовано ресурса (оценка)")} · {used}%");
                    if (disk.Number("spare") is int spare)
                        counters.Add($"{T("Available spare", "Доступный резерв")} · {spare}%");
                    foreach (var (key, label) in new[] {
                        ("media_errors", T("Media errors", "Ошибки носителя")),
                        ("unsafe_shutdowns", T("Unsafe shutdowns", "Аварийные отключения")),
                        ("warning_minutes", T("Warning temperature, min", "Повышенная температура, мин")),
                        ("critical_minutes", T("Critical temperature, min", "Критическая температура, мин")) })
                        if (disk.Property(key) is { ValueKind: JsonValueKind.Number } count && count.TryGetUInt64(out var n))
                            counters.Add($"{label} · {n:N0}");
                }
                if (counters.Count > 0) list.Children.Add(Text(string.Join("   /   ", counters)));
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
            pages.Clear();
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
        var refreshComponentSetup = AddComponentSetup(firmware);
        firmware.Children.Add(ActionButton(T("Enable hardware control", "Включить управление оборудованием"),
            () => RunAsync("hardwareAccess", true, data => system = data),
            () => ready && machine.Flag("writable") == true && system.Text("conflict") is null && system.Flag("access") != true, true));
        firmware.Children.Add(ActionButton(T("Disable hardware control", "Выключить управление оборудованием"),
            () => RunAsync("hardwareAccess", false, data => system = data), () => ready && system.Flag("access") == true));
        body.Children.Add(firmware);
        updatePage = () =>
        {
            detail.Text = AccessStatus();
            refreshComponentSetup();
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
