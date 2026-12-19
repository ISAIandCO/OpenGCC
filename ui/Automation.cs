using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text.Json;
using Microsoft.UI.Xaml.Controls;

namespace OpenGCC;

internal sealed partial class MainWindow
{
    private bool automationSampling;

    private Action AutomationPage()
    {
        var engine = new RuleEngine();
        var clock = Stopwatch.StartNew();
        var card = Card(T("Automation preview", "Предпросмотр автоматизации"));
        var enabled = new ToggleSwitch { Header = T("Preview rules", "Предпросмотр правил") };
        var executable = new TextBox
        {
            Header = T("Foreground executable, for example game.exe", "Исполняемый файл активного окна, например game.exe"),
            MaxLength = 128,
            IsSpellCheckEnabled = false
        };
        string none = T("No scenario", "Без сценария");
        string[] acNames = [none, .. Scenarios.Select(ScenarioName)];
        string[] dcNames = [none, .. Scenarios.Skip(3).Select(ScenarioName)];
        var appAc = Choices(T("Application on AC", "Приложение от сети"), acNames, 0);
        var appDc = Choices(T("Application on battery", "Приложение от батареи"), dcNames, 0);
        var sourceAc = Choices(T("Fallback on AC", "Профиль от сети по умолчанию"), acNames, 0);
        var sourceDc = Choices(T("Fallback on battery", "Профиль от батареи по умолчанию"), dcNames, 0);
        var preview = Text();
        var history = Text();
        var pause = new Button { Content = T("Pause for 15 minutes", "Пауза на 15 минут") };
        var resume = new Button { Content = T("Resume preview", "Возобновить предпросмотр") };
        var clear = new Button { Content = T("Clear history", "Очистить историю") };
        var keepHistory = new ToggleSwitch
        {
            Header = T("Keep recent decisions in memory", "Хранить последние решения в памяти"),
            IsOn = true
        };
        var records = new Queue<(TimeSpan When, string Line)>();
        PreviewDecision? lastDecision = null;
        ThermalReading? reading = null;
        JsonElement lastReading = default;
        nint hook = 0;
        bool loaded = false;
        bool windowHook = false;
        int monitorCount = 0;
        const nuint automationWindowHookId = 0x4F474343;
        nint window = WinRT.Interop.WindowNative.GetWindowHandle(this);
        var previewTimer = DispatcherQueue.CreateTimer();
        previewTimer.Interval = TimeSpan.FromSeconds(1);
        AutomationWindowEvent onWindowEvent = (hwnd, message, wParam, lParam, _, _) =>
        {
            const uint displayChange = 0x007e;
            const uint deviceChange = 0x0219;
            const uint destroy = 0x0082;
            if (message is displayChange or deviceChange) DispatcherQueue.TryEnqueue(() =>
            {
                if (!loaded || !enabled.IsOn) return;
                monitorCount = GetSystemMetrics(80);
                UpdatePreview();
            });
            else if (message == destroy)
            {
                if (hook != 0) { _ = UnhookWinEvent(hook); hook = 0; }
                windowHook = false;
                previewTimer.Stop();
            }
            return AutomationDefSubclassProc(hwnd, message, wParam, lParam);
        };
        ForegroundEvent onForeground = (_, _, _, _, _, _, _) => DispatcherQueue.TryEnqueue(() =>
        {
            if (!loaded || !enabled.IsOn) return;
            ObserveForeground();
            UpdatePreview();
        });

        void ObserveForeground()
        {
            _ = GetWindowThreadProcessId(GetForegroundWindow(), out uint pid);
            string? name = null;
            string? identity = null;
            if (pid != 0 && pid != Environment.ProcessId)
            {
                try
                {
                    using var process = Process.GetProcessById((int)pid);
                    name = process.ProcessName + ".exe";
                    identity = $"{pid}/{process.StartTime.Ticks}";
                }
                catch (Exception error) when (error is ArgumentException or InvalidOperationException or System.ComponentModel.Win32Exception)
                {
                    name = identity = null;
                }
            }
            engine.Foreground(name, identity, clock.Elapsed);
        }

        void StopPreview()
        {
            automationSampling = false;
            UpdateTimer();
            if (hook != 0) { _ = UnhookWinEvent(hook); hook = 0; }
            if (windowHook)
            {
                _ = AutomationRemoveWindowSubclass(window, onWindowEvent, automationWindowHookId);
                windowHook = false;
            }
            previewTimer.Stop();
            engine.Foreground(null, null, clock.Elapsed);
            reading = null;
            lastReading = telemetry;
            lastDecision = null;
        }

        void UpdateHook()
        {
            if (!loaded || !enabled.IsOn || smoke)
            {
                StopPreview();
                return;
            }
            if (hook == 0)
            {
                const uint systemForeground = 3;
                const uint outOfContext = 0;
                hook = SetWinEventHook(systemForeground, systemForeground, 0, onForeground, 0, 0, outOfContext);
                if (hook != 0) ObserveForeground();
            }
            if (!windowHook)
            {
                windowHook = AutomationSetWindowSubclass(window, onWindowEvent, automationWindowHookId, 0);
                monitorCount = GetSystemMetrics(80);
            }
            automationSampling = true;
            UpdateTimer();
            previewTimer.Start();
        }

        string Reason(PreviewReason value) => value switch
        {
            PreviewReason.Protection => T("Protection or a manual operation has priority.", "Приоритет у защиты или ручной операции."),
            PreviewReason.Conflict => T("Another controller owns the hardware.", "Оборудованием управляет другое приложение."),
            PreviewReason.UnknownSupply => T("Power source is unknown.", "Источник питания неизвестен."),
            PreviewReason.Paused => T("Preview is paused.", "Предпросмотр приостановлен."),
            PreviewReason.Thermal => T("Sustained heat or fan speed. Consider a lower-power profile.",
                "Устойчиво высокая температура или скорость вентиляторов. Рассмотрите профиль с меньшей мощностью."),
            PreviewReason.Application => T("Foreground application rule.", "Правило активного приложения."),
            PreviewReason.Waiting => T("Waiting for a stable focus change.", "Ожидание устойчивой смены активного окна."),
            _ => T("Power-source rule.", "Правило источника питания.")
        };

        void UpdatePreview()
        {
            var now = clock.Elapsed;
            if (!lastReading.Equals(telemetry))
            {
                lastReading = telemetry;
                var sampled = telemetry.Property("sampledAtMs");
                long utc = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
                reading = sampled.ValueKind == JsonValueKind.Number && sampled.TryGetInt64(out long time) && time <= utc && time > utc - 6000
                    ? new ThermalReading(now - TimeSpan.FromMilliseconds(utc - time), telemetry.Number("cpu"),
                        telemetry.Number("gpu"), telemetry.Number("rpm1"), telemetry.Number("rpm2"))
                    : null;
            }
            if (!enabled.IsOn)
            {
                preview.Text = T("Manual mode. Enable preview to evaluate local rules.",
                    "Ручной режим. Включите предпросмотр для оценки локальных правил.");
                return;
            }
            int? Ac(ComboBox picker) => picker.SelectedIndex > 0 ? picker.SelectedIndex - 1 : null;
            int? Dc(ComboBox picker) => picker.SelectedIndex > 0 ? picker.SelectedIndex + 2 : null;
            string match = executable.Text.Trim();
            bool valid = match.EndsWith(".exe", StringComparison.OrdinalIgnoreCase) && match.Length > 4 &&
                match.IndexOfAny(Path.GetInvalidFileNameChars()) < 0;
            ApplicationRule[] rules = valid && hook != 0 ? [new(match, Ac(appAc), Dc(appDc))] : [];
            bool protection = busy || reading is { } recent && now - recent.At < TimeSpan.FromSeconds(6) &&
                (recent.Cpu >= 95 || recent.Gpu >= 90) || system.Flag("recovery") == true || machine.Flag("recovery") == true;
            int? source = system.Number("source");
            var decision = engine.Evaluate(now, source, protection, system.Text("conflict") is not null,
                reading, rules, Ac(sourceAc), Dc(sourceDc));
            string line = Reason(decision.Reason);
            string supply = source == 1 ? T("AC", "Сеть") : source == 0 ? T("Battery", "Батарея") : T("Unknown", "Неизвестно");
            string details = "";
            if (decision.Scenario is int index)
            {
                var scenario = Scenarios[index];
                line += $" {ScenarioName(scenario)}.";
                string plan = scenario.Power switch
                {
                    1 => T("Performance", "Производительность"),
                    2 => T("Battery saver", "Экономия"),
                    _ => T("Balanced", "Баланс")
                };
                details = $"\n{T("Windows power profile", "Профиль питания Windows")} · {plan}";
                if (decision.Reason != PreviewReason.Thermal)
                {
                    details += $"\n{T("Cooling", "Охлаждение")} · {ModeName(scenario.Fan)}\n" +
                        $"NVIDIA Dynamic Boost · {FlagLabel(scenario.Nvidia)}\n" +
                        $"{T("Color temperature", "Цветовая температура")} · " + (scenario.Kelvin > 0 ? $"{scenario.Kelvin} K" : T("Original color", "Исходный цвет"));
                    if (ScenarioHardwareBlock(scenario) is { } blocked) details += $"\n{blocked}";
                }
                if (ScenarioPowerPreset(scenario) is not { } preset)
                    details += "\n" + T("The provider did not supply this Windows power preset.", "Провайдер не предоставил этот профиль питания Windows.");
                else if (decision.Reason != PreviewReason.Thermal && (scenario.Nvidia || ScenarioSafety.MayRaisePower(ScenarioPowerValues(system), preset)))
                    details += "\n" + T("Higher power requires confirmed spin-up from both fans.",
                        "Для повышения мощности нужно подтверждение раскрутки обоих вентиляторов.");
            }
            string topology = monitorCount > 0 ? $" · {T("Active monitors", "Активных мониторов")} {monitorCount}" : "";
            preview.Text = $"{supply}{topology} · {line}{details}\n" + T("Applied changes · 0", "Применённых изменений · 0");
            if (match.Length > 0 && !valid) preview.Text += "\n" + T("Enter an executable filename without a path.",
                "Укажите имя исполняемого файла без пути.");
            if (loaded && hook == 0) preview.Text += "\n" + T("Foreground events are unavailable.", "События активного окна недоступны.");
            if (reading is null || now - reading.Value.At >= TimeSpan.FromSeconds(6))
                preview.Text += "\n" + T("Thermal and acoustic preview awaits fresh telemetry.",
                    "Для предпросмотра температуры и шума нужны свежие показания.");
            if (keepHistory.IsOn && lastDecision != decision)
            {
                if (records.Count >= 12) records.Dequeue();
                records.Enqueue((now, $"{DateTimeOffset.Now:T} · {supply} · {line}"));
            }
            lastDecision = decision;
            while (records.TryPeek(out var oldest) && now - oldest.When >= TimeSpan.FromSeconds(120)) records.Dequeue();
            history.Text = string.Join('\n', records.Select(record => record.Line));
        }

        enabled.Toggled += (_, _) => { UpdateHook(); UpdatePreview(); };
        var inputs = new[] { appAc, appDc, sourceAc, sourceDc };
        foreach (var picker in inputs) picker.SelectionChanged += (_, _) => UpdatePreview();
        executable.TextChanged += (_, _) => UpdatePreview();
        pause.Click += (_, _) => { engine.Pause(clock.Elapsed + TimeSpan.FromMinutes(15)); UpdatePreview(); };
        resume.Click += (_, _) => { engine.Pause(null); ObserveForeground(); UpdatePreview(); };
        clear.Click += (_, _) => { records.Clear(); history.Text = ""; };
        keepHistory.Toggled += (_, _) => { if (!keepHistory.IsOn) { records.Clear(); history.Text = ""; } };
        previewTimer.Tick += (_, _) => UpdatePreview();
        card.Loaded += (_, _) => { loaded = true; UpdateHook(); UpdatePreview(); };
        card.Unloaded += (_, _) => { loaded = false; StopPreview(); };
        card.Children.Add(enabled);
        card.Children.Add(executable);
        foreach (var picker in inputs) card.Children.Add(picker);
        card.Children.Add(pause);
        card.Children.Add(resume);
        card.Children.Add(preview);
        card.Children.Add(keepHistory);
        card.Children.Add(clear);
        card.Children.Add(history);
        body.Children.Add(card);
        return UpdatePreview;
    }

    private delegate nint AutomationWindowEvent(nint hwnd, uint message, nuint wParam, nint lParam, nuint id, nuint data);
    [DllImport("comctl32.dll", EntryPoint = "SetWindowSubclass")]
    private static extern bool AutomationSetWindowSubclass(nint hwnd, AutomationWindowEvent callback, nuint id, nuint data);
    [DllImport("comctl32.dll", EntryPoint = "RemoveWindowSubclass")]
    private static extern bool AutomationRemoveWindowSubclass(nint hwnd, AutomationWindowEvent callback, nuint id);
    [DllImport("comctl32.dll", EntryPoint = "DefSubclassProc")]
    private static extern nint AutomationDefSubclassProc(nint hwnd, uint message, nuint wParam, nint lParam);
    [DllImport("user32.dll")] private static extern int GetSystemMetrics(int index);

    private delegate void ForegroundEvent(nint hook, uint type, nint hwnd, int objectId, int childId, uint threadId, uint time);
    [DllImport("user32.dll")] private static extern nint SetWinEventHook(uint first, uint last, nint module,
        ForegroundEvent callback, uint process, uint thread, uint flags);
    [DllImport("user32.dll")] private static extern bool UnhookWinEvent(nint hook);
    [DllImport("user32.dll")] private static extern nint GetForegroundWindow();
    [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(nint hwnd, out uint process);
}
