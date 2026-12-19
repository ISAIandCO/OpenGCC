using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.Win32.SafeHandles;
using Windows.System.Power;

namespace OpenGCC;

internal sealed partial class MainWindow
{
    private Action? updateBatteryVisibility;

    private Action BatteryHealthPage()
    {
        var overview = Card(T("Power source", "Источник питания"));
        var sourceText = Text(T("Reading Windows power status…", "Чтение состояния питания Windows…"));
        var refresh = new Button { Content = T("Refresh", "Обновить") };
        overview.Children.Add(sourceText);
        overview.Children.Add(refresh);
        body.Children.Add(overview);

        var capacity = Card(T("Battery capacity", "Ёмкость аккумуляторов"));
        var meters = new StackPanel { Spacing = 12 };
        var remember = new ToggleSwitch { Header = T("Keep local capacity history", "Хранить историю ёмкости на этом компьютере"),
            IsOn = ReadSetting("RememberCapacity") is 1 };
        capacity.Children.Add(remember);
        capacity.Children.Add(meters);
        body.Children.Add(capacity);

        var observation = Card(T("Battery trends", "Тенденции аккумулятора"));
        var watch = new ToggleSwitch { Header = T("Sample every 5 seconds while this page is visible",
            "Измерять каждые 5 секунд, пока видна эта страница") };
        var deadline = new TimePicker
        {
            Header = T("Target time today or tomorrow", "Целевое время сегодня или завтра"),
            Time = DateTime.Now.AddHours(1).TimeOfDay
        };
        var target = new NumberBox { Header = T("Target charge (%)", "Целевой заряд (%)"), Minimum = 1, Maximum = 100, Value = 80 };
        var trendsText = Text();
        observation.Children.Add(watch);
        observation.Children.Add(deadline);
        observation.Children.Add(target);
        observation.Children.Add(trendsText);
        body.Children.Add(observation);

        var diagnostics = Card(T("Windows sleep and battery diagnostics", "Диагностика сна и аккумулятора Windows"));
        var notes = Text(T("Reports stay in your OpenGCC local data folder. Some reports require administrator access or Modern Standby.",
            "Отчёты сохраняются в локальной папке данных OpenGCC. Для некоторых отчётов нужны права администратора или Modern Standby."));
        var reportOutput = new TextBox { IsReadOnly = true, AcceptsReturn = true, TextWrapping = TextWrapping.Wrap, MaxHeight = 220,
            Visibility = Visibility.Collapsed };
        diagnostics.Children.Add(notes);
        var reportButtons = new StackPanel { Spacing = 6 };
        diagnostics.Children.Add(reportButtons);
        diagnostics.Children.Add(reportOutput);
        body.Children.Add(diagnostics);

        var dispatch = DispatcherQueue;
        var timer = dispatch.CreateTimer();
        timer.Interval = TimeSpan.FromSeconds(5);
        var analyses = new Dictionary<string, BatteryTrend>(StringComparer.Ordinal);
        var provider = new WindowsBatteryProvider();
        var history = new BatteryCapacityHistory();
        remember.Toggled += (_, _) =>
        {
            if (smoke) return;
            try { SaveSetting("RememberCapacity", remember.IsOn ? 1 : 0); }
            catch (Exception error) { Report(error.Message, true); }
        };
        WindowsBatteryProvider.Snapshot? snapshot = null;
        WindowsBatteryProvider.Snapshot? previous = null;
        bool active = false, pageLoaded = false, working = false, needed = false, reset = false, subscribed = false;
        int activation = 0;
        var pageBody = body;
        string? chargePolicy = null;
        double? cpu = null;
        bool reporting = false;

        AddPowerCommand(T("Available sleep states", "Доступные режимы сна"), "/a");
        AddPowerCommand(T("Battery report", "Отчёт об аккумуляторе"), "/batteryreport", "battery");
        AddPowerCommand(T("Modern Standby report", "Отчёт Modern Standby"), "/sleepstudy", "sleepstudy");
        AddPowerCommand(T("Last wake", "Последнее пробуждение"), "/lastwake");
        AddPowerCommand(T("Sleep blockers", "Препятствия для сна"), "/requests");

        bool CanObserve() => pageLoaded && page == Page.Battery && Foreground && !smoke && !exiting;

        void AddPowerCommand(string label, string verb, string? filePrefix = null)
        {
            var button = new Button { Content = label };
            reportButtons.Children.Add(button);
            button.Click += async (_, _) =>
            {
                if (smoke || exiting || reporting) return;
                reporting = true;
                reportOutput.Visibility = Visibility.Visible;
                reportOutput.Text = T("Running powercfg…", "Выполняется powercfg…");
                try
                {
                    var (output, file) = await RunBatteryPowerCfgAsync(verb, filePrefix);
                    reportOutput.Text = output;
                    if (file is not null)
                        Process.Start(new ProcessStartInfo(file) { UseShellExecute = true });
                }
                catch (Exception error)
                {
                    reportOutput.Text = T("Windows diagnostics could not complete.", "Диагностика Windows не завершилась.") +
                        Environment.NewLine + error.Message;
                }
                finally { reporting = false; }
            };
        }

        void RenderBattery()
        {
            if (snapshot is not { } current) return;
            var supply = current.Source switch
            {
                BatterySupply.External => T("External power", "Внешнее питание"),
                BatterySupply.Battery => T("Battery power", "Питание от аккумулятора"),
                _ => T("Power source unknown or Windows readings disagree", "Источник неизвестен или показания Windows расходятся")
            };
            var charger = current.SupplyStatus switch
            {
                0 => T("No supply reported", "Windows не видит блок питания"),
                1 => T("Supply reported inadequate", "Windows сообщает о недостаточном питании"),
                2 => T("Supply reported adequate", "Windows сообщает о достаточном питании"),
                _ => T("Supply status unavailable", "Состояние блока питания недоступно")
            };
            sourceText.Text = $"{supply} · {charger}\n" +
                T("Charger type and negotiated power: unknown", "Тип блока питания и согласованная мощность: неизвестны") + "\n" +
                $"{T("Windows charge", "Заряд по данным Windows")} · {FormatPercent(current.Charge)}   /   " +
                $"{T("Firmware limit", "Ограничение прошивки")} · {chargePolicy ?? "—"}\n" +
                $"{T("Observed", "Измерено")} · {current.Time.ToLocalTime():T}";
            meters.Children.Clear();
            if (current.Packs.Length == 0 && current.NoBattery && !current.Incomplete)
                meters.Children.Add(Text(T("Windows reports no system battery.", "Windows не обнаружила системный аккумулятор.")));
            else if (current.Packs.Length == 0 || current.Incomplete)
                meters.Children.Add(Text(T("Some battery information is unavailable from Windows Battery Class.",
                    "Часть сведений об аккумуляторах недоступна через Windows Battery Class.")));
            int number = 0;
            var results = new List<string>();
            foreach (var pack in current.Packs)
            {
                number++;
                var label = $"{T("Battery", "Аккумулятор")} {number}";
                var health = BatteryValues.Percent(pack.Full, pack.Design);
                var state = BatteryValues.Percent(pack.Capacity, pack.Full);
                string unit = pack.Relative ? T("relative units", "отн. ед.") : T("mWh", "мВт·ч");
                string flow = pack.Rate switch
                {
                    null => T("Unknown", "Неизвестен"),
                    0 => T("Zero flow", "Переток отсутствует"),
                    > 0 => T("Charging", "Заряжается") + " · " + FormatRate(pack.Rate.Value),
                    < 0 => T("Discharging", "Разряжается") + " · " + FormatRate(pack.Rate.Value)
                };
                meters.Children.Add(Text(label, 16));
                meters.Children.Add(Text($"{T("Charge", "Заряд")} · {FormatPercent(state)}   /   " +
                    $"{T("Health (full vs. design)", "Состояние (полная к проектной)")} · {FormatPercent(health)}   /   " +
                    $"{T("Estimated wear", "Оценка износа")} · {FormatPercent(health.HasValue ? Math.Max(0, 100 - health.Value) : null)}"));
                meters.Children.Add(Text($"{T("Remaining / full / design", "Остаток / полная / проектная ёмкость")} · " +
                    $"{FormatCapacity(pack.Capacity)} / {FormatCapacity(pack.Full)} / {FormatCapacity(pack.Design)} {unit}   /   " +
                    $"{T("Cycles", "Циклы")} · {pack.Cycles?.ToString() ?? "—"}"));
                meters.Children.Add(Text($"{T("Energy flow", "Переток энергии")} · {flow}   /   " +
                    $"{T("Pack reports external power", "Контроллер батареи сообщает о внешнем питании")} · " +
                    (pack.Online == true ? T("Yes", "Да") : T("Unavailable", "Нет данных"))));
                if (health is > 100)
                    meters.Children.Add(Text(T("Full capacity is above the design value. Gauge calibration can account for the difference.",
                        "Полная ёмкость выше проектной. Разница может быть связана с калибровкой контроллера.")));
                if (pack.Identity is { } identity && history.Find(identity, pack.Relative) is { Count: > 0 } entries)
                {
                    var recent = entries.TakeLast(5).Select(point => $"{point.Date.ToLocalTime():d} · {point.Full:N0} {unit}");
                    meters.Children.Add(Text(T("Full capacity history", "История полной ёмкости") + " · " + string.Join("  /  ", recent)));
                }

                if (!watch.IsOn || !analyses.TryGetValue(pack.Slot, out var trend)) continue;
                if (trend.Discharge() is { } loss)
                {
                    string confidence = loss.Strong ? T("Sustained discharge on external power", "Устойчивый разряд при внешнем питании") :
                        T("Capacity fell on external power (limited Rate data)", "Ёмкость снизилась при внешнем питании (мало данных Rate)");
                    results.Add($"{label} · {confidence} · {loss.Seconds:N0} {T("s", "с")} · {loss.Wh:N2} {T("Wh lost", "Вт·ч потеряно")}\n" +
                        $"{T("From capacity", "По ёмкости")} · {loss.CapacityWatts:N2} {T("W", "Вт")}   /   " +
                        $"{T("From signed Rate", "По Rate с учётом знака")} · " +
                        (loss.RateWatts is double watts ? $"{watts:N2} {T("W", "Вт")}" : "—"));
                }
                if (trend.LowLoadDrain() is { } drain)
                    results.Add($"{label} · {T("Discharge below 15% CPU, two 120 s windows", "Разряд при загрузке ЦП ниже 15%, два интервала по 120 с")} · " +
                        $"{drain.EarlierWatts:N2} → {drain.RecentWatts:N2} {T("W", "Вт")}");
                if (current.Packs.Length == 1 && trend.Runtime() is { } runtime)
                {
                    var until = NextTargetTime() - DateTime.Now;
                    string targetStatus = until.TotalHours <= runtime.LowHours ? T("Target within the measured range", "Времени до цели достаточно по нижней оценке") :
                        until.TotalHours > runtime.HighHours ? T("Estimated runtime falls short of target", "Оценочного времени работы до цели недостаточно") :
                        T("Target may be reachable at comparable load", "Цель может быть достижима при сопоставимой нагрузке");
                    results.Add($"{label} · {runtime.Hours:N1} {T("h", "ч")} ({runtime.LowHours:N1}–{runtime.HighHours:N1}) · " +
                        $"{runtime.Samples} {T("readings", "замеров")} · {targetStatus}");
                }
                if (!double.IsNaN(target.Value) && trend.ChargingHours(pack.Full, (int)target.Value) is double hours)
                {
                    if (hours == 0) results.Add($"{label} · {T("Target charge reached", "Целевой заряд достигнут")}");
                    else if (hours <= 24)
                    {
                        DateTime start = NextTargetTime().AddHours(-hours);
                        string when = start <= DateTime.Now ? T("Latest estimated start has passed", "Расчётное время начала уже прошло") :
                            $"{T("Estimated latest start", "Расчётное время начала")} · {start:g}";
                        results.Add($"{label} · {hours:N1} {T("h to target at the observed gain", "ч до цели при наблюдаемом приросте")} · {when}\n" +
                            T("Estimate assumes the same charging conditions and awake time.", "Оценка предполагает прежние условия зарядки и работу без сна."));
                    }
                }

                string FormatRate(int rate) => pack.Relative ? $"{rate:N0} {T("relative units/h", "отн. ед./ч")}" :
                    $"{rate / 1000d:N2} {T("W", "Вт")}";
            }

            var context = cpu is double load ? $"{T("CPU", "ЦП")} · {load:N0}%" : $"{T("CPU load unavailable", "Загрузка ЦП неизвестна")}";
            string profile = current.PlanName ?? system.Text("plan") ?? "—";
            trendsText.Text = !watch.IsOn ? T("Start observation to estimate discharge or runtime.", "Включите наблюдение для оценки разряда или времени работы.") :
                $"{T("Active plan", "Активный план")} · {profile}   /   {context}\n" +
                (results.Count == 0 ? T("Collecting comparable readings. Estimates depend on available capacity, rate and gauge resolution.",
                    "Собираются сопоставимые замеры. Для оценки нужны показания ёмкости, скорости и разрешения датчика.") :
                    string.Join("\n\n", results));
        }

        DateTime NextTargetTime()
        {
            DateTime now = DateTime.Now;
            DateTime today = now.Date + deadline.Time;
            return today > now ? today : today.AddDays(1);
        }

        void RenderPolicy()
        {
            chargePolicy = ready && telemetry.Number("charge") is int percent ? $"{percent}%" : null;
            RenderBattery();
        }

        async Task ReadAsync()
        {
            if (!CanObserve() || working || !needed) return;
            needed = false;
            working = true;
            int capturedActivation = activation;
            bool observing = watch.IsOn;
            try
            {
                var current = await Task.Run(provider.Read);
                if (!CanObserve() || capturedActivation != activation) return;

                if (reset || current.Incomplete || current.Source == BatterySupply.Unknown)
                {
                    analyses.Clear();
                    previous = null;
                    reset = false;
                }
                if (!observing || !watch.IsOn) previous = null;
                if (previous is { } last &&
                    (current.Generation != last.Generation ||
                     Math.Abs((current.Seconds - last.Seconds) - (current.AwakeSeconds - last.AwakeSeconds)) > 1 ||
                     Math.Abs((current.Time - last.Time).TotalSeconds - (current.Seconds - last.Seconds)) > 2))
                {
                    analyses.Clear();
                    previous = null;
                }
                cpu = previous is { } older ? current.CpuLoad(older) : null;
                // The native plan identifier works independently of the OpenGCC backend.
                string? workload = current.Plan is Guid id && cpu is double load
                    ? $"{id}/{(load < 15 ? 0 : load < 35 ? 1 : load < 65 ? 2 : 3)}"
                    : null;
                if (observing && watch.IsOn && !current.Incomplete && double.IsFinite(current.AwakeSeconds))
                {
                    foreach (var pack in current.Packs)
                    {
                        if (!analyses.TryGetValue(pack.Slot, out var trend))
                            analyses.Add(pack.Slot, trend = new BatteryTrend());
                        trend.Add(new BatteryReading(current.Seconds, current.Source, pack.Generation,
                            pack.Capacity, pack.Rate, pack.Resolution, pack.Relative, workload));
                    }
                    previous = current;
                }
                snapshot = current;
                if (remember.IsOn && history.Record(current.Packs, current.Time)) history.Save();
                RenderPolicy();
            }
            catch (Exception error) when (error is InvalidOperationException or ExternalException or IOException or UnauthorizedAccessException)
            {
                if (CanObserve() && capturedActivation == activation)
                {
                    snapshot = previous = null;
                    analyses.Clear();
                    meters.Children.Clear();
                    sourceText.Text = T("Battery readings unavailable.", "Показания аккумулятора недоступны.");
                    trendsText.Text = "—";
                }
            }
            finally
            {
                working = false;
                if (needed && CanObserve()) _ = ReadAsync();
            }
        }

        void Request(bool restart = false)
        {
            if (!CanObserve()) return;
            if (restart)
            {
                activation++;
                reset = true;
                analyses.Clear();
                previous = null;
                RenderBattery();
            }
            needed = true;
            _ = ReadAsync();
        }

        void SupplyChanged(object? sender, object args)
        {
            // Adequate/Inadequate can itself change when flow changes while connected.
            bool detached;
            try { detached = PowerManager.PowerSupplyStatus == PowerSupplyStatus.NotPresent; }
            catch (Exception error) when (error is InvalidOperationException or ExternalException) { detached = true; }
            dispatch.TryEnqueue(() => Request(restart: detached));
        }
        void ChargeChanged(object? sender, object args) => dispatch.TryEnqueue(() => Request());

        void SyncBatteryVisibility()
        {
            bool now = CanObserve();
            if (now == active) return;
            active = now;
            activation++;
            if (now)
            {
                try
                {
                    PowerManager.PowerSupplyStatusChanged += SupplyChanged;
                    try { PowerManager.RemainingChargePercentChanged += ChargeChanged; }
                    catch
                    {
                        PowerManager.PowerSupplyStatusChanged -= SupplyChanged;
                        throw;
                    }
                    subscribed = true;
                }
                catch (Exception error) when (error is InvalidOperationException or ExternalException) { }
                sourceText.Text = T("Reading Windows power status…", "Чтение состояния питания Windows…");
                Request(restart: true);
                if (watch.IsOn) timer.Start();
            }
            else
            {
                timer.Stop();
                needed = false;
                if (subscribed)
                {
                    PowerManager.PowerSupplyStatusChanged -= SupplyChanged;
                    PowerManager.RemainingChargePercentChanged -= ChargeChanged;
                    subscribed = false;
                }
                analyses.Clear();
                meters.Children.Clear();
                snapshot = previous = null;
                trendsText.Text = "";
            }
        }

        timer.Tick += (_, _) =>
        {
            SyncBatteryVisibility();
            if (watch.IsOn) Request();
        };
        watch.Toggled += (_, _) =>
        {
            if (!CanObserve()) return;
            if (watch.IsOn)
            {
                timer.Start();
                Request(restart: true);
            }
            else
            {
                timer.Stop();
                previous = null;
                analyses.Clear();
                RenderBattery();
            }
        };
        capacity.Children.Add(ActionButton(T("Delete capacity history", "Удалить историю ёмкости"), () =>
        {
            remember.IsOn = false;
            history.Clear();
            meters.Children.Clear();
            Request();
            return Task.CompletedTask;
        }, () => !smoke));
        refresh.Click += (_, _) => Request();
        deadline.TimeChanged += (_, _) => RenderBattery();
        target.ValueChanged += (_, _) => RenderBattery();
        pageBody.Loaded += (_, _) =>
        {
            pageLoaded = true;
            updateBatteryVisibility = SyncBatteryVisibility;
            SyncBatteryVisibility();
        };
        pageBody.Unloaded += (_, _) =>
        {
            pageLoaded = false;
            SyncBatteryVisibility();
            if (updateBatteryVisibility == (Action)SyncBatteryVisibility) updateBatteryVisibility = null;
        };
        return () =>
        {
            SyncBatteryVisibility();
            string? oldPolicy = chargePolicy;
            chargePolicy = ready && telemetry.Number("charge") is int percent ? $"{percent}%" : null;
            if (oldPolicy != chargePolicy) RenderBattery();
        };
    }

    private static string FormatPercent(double? value) => value.HasValue ? $"{value:N1}%" : "—";
    private static string FormatCapacity(uint? value) => value.HasValue ? $"{value:N0}" : "—";

    private async Task<(string Output, string? File)> RunBatteryPowerCfgAsync(string verb, string? filePrefix)
    {
        string? path = null;
        if (filePrefix is not null)
        {
            string folder = Path.Combine(BatteryCapacityHistory.DataFolder, "PowerReports");
            Directory.CreateDirectory(folder);
            path = Path.Combine(folder, $"{filePrefix}-{DateTime.Now:yyyyMMdd-HHmmss-fff}.html");
        }
        var start = new ProcessStartInfo(Path.Combine(Environment.SystemDirectory, "powercfg.exe"))
        {
            RedirectStandardOutput = true, RedirectStandardError = true, UseShellExecute = false, CreateNoWindow = true
        };
        start.ArgumentList.Add(verb);
        if (path is not null)
        {
            start.ArgumentList.Add("/output");
            start.ArgumentList.Add(path);
        }
        using var process = Process.Start(start) ?? throw new InvalidOperationException();
        Task<string> output = process.StandardOutput.ReadToEndAsync();
        Task<string> error = process.StandardError.ReadToEndAsync();
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(45));
        try { await process.WaitForExitAsync(timeout.Token); }
        catch (OperationCanceledException)
        {
            if (!process.HasExited) process.Kill();
            throw new TimeoutException(T("powercfg timed out.", "Истекло время ожидания powercfg."));
        }
        string text = ((await output) + Environment.NewLine + (await error)).Trim();
        if (process.ExitCode != 0)
            return ($"{T("Exit code", "Код завершения")} {process.ExitCode}\n{text}", null);
        return (string.IsNullOrWhiteSpace(text) ? T("Completed.", "Готово.") : text,
            path is not null && File.Exists(path) ? path : null);
    }
}


internal sealed class WindowsBatteryProvider
{
    internal sealed record Pack(string Slot, uint Tag, string? Identity, uint? Design, uint? Full,
        uint? Capacity, int? Rate, uint? Resolution, uint? Cycles, bool Relative, bool? Online)
    {
        internal string Generation => $"{Slot}/{Tag}/{Identity}";
    }

    internal sealed record Snapshot(DateTimeOffset Time, double Seconds, double AwakeSeconds,
        BatterySupply Source, int? SupplyStatus, byte? Charge, bool NoBattery, bool Incomplete, Pack[] Packs,
        Guid? Plan, string? PlanName, ulong Idle, ulong Kernel, ulong User, bool CpuAvailable)
    {
        internal string Generation => string.Join("|", Packs.Select(pack => pack.Generation));

        internal double? CpuLoad(Snapshot previous)
        {
            if (!CpuAvailable || !previous.CpuAvailable || Idle < previous.Idle ||
                Kernel < previous.Kernel || User < previous.User) return null;
            double total = Kernel - previous.Kernel + (double)(User - previous.User);
            double idle = Idle - previous.Idle;
            return total > 0 && idle <= total ? 100 * (1 - idle / total) : null;
        }
    }

    private static readonly Guid BatteryInterface = new("72631e54-78a4-11d0-bcf7-00aa00b7b32a");
    private const uint QueryTag = 0x294040;
    private const uint QueryInformation = 0x294044;
    private const uint QueryStatus = 0x29404C;
    private const uint SystemBattery = 0x80000000;
    private const uint RelativeCapacity = 0x40000000;
    private const uint ShortTermBattery = 0x20000000;
    private Guid? lastPlan;
    private string? lastPlanName;

    internal Snapshot Read()
    {
        bool statusOk = GetSystemPowerStatus(out var systemStatus);
        int? supplyStatus = null;
        try { supplyStatus = (int)PowerManager.PowerSupplyStatus; }
        catch (Exception error) when (error is InvalidOperationException or ExternalException) { }
        var (packs, incomplete) = ReadPacks();
        // Drivers can omit the online flag while a pack is discharging even when Windows reports AC.
        // An explicitly online pack is evidence, while an absent online bit is inconclusive.
        bool? packOnline = packs.Any(pack => pack.Online == true) ? true : null;
        BatterySupply source = statusOk ? BatteryValues.Supply(systemStatus.Ac, supplyStatus, packOnline) : BatterySupply.Unknown;
        byte? percent = statusOk && systemStatus.Charge <= 100 && (systemStatus.Flags & 128) == 0 ? systemStatus.Charge : null;
        if (!GetSystemPowerStatus(out var finalStatus) || finalStatus.Ac != systemStatus.Ac)
        {
            source = BatterySupply.Unknown;
            incomplete = true;
        }
        bool cpuAvailable = GetSystemTimes(out ulong idle, out ulong kernel, out ulong user);
        Guid? plan = ActivePlan();
        if (plan != lastPlan)
        {
            lastPlan = plan;
            lastPlanName = plan is Guid id ? ReadPlanName(id) : null;
        }
        double awake = QueryUnbiasedInterruptTime(out ulong interruptTime) ? interruptTime / 10_000_000d : double.NaN;
        return new Snapshot(DateTimeOffset.Now, Environment.TickCount64 / 1000d, awake, source, supplyStatus, percent,
            statusOk && systemStatus.Flags != byte.MaxValue && (systemStatus.Flags & 128) != 0, incomplete, packs, plan, lastPlanName, idle, kernel, user, cpuAvailable);
    }

    private static (Pack[], bool Incomplete) ReadPacks()
    {
        var ids = BatteryInterface;
        nint set = SetupDiGetClassDevs(ref ids, 0, 0, 0x12); // DIGCF_PRESENT | DIGCF_DEVICEINTERFACE
        if (set == -1) return ([], true);
        var packs = new List<Pack>();
        bool incomplete = false;
        try
        {
            for (uint index = 0; index < 64; index++)
            {
                var iface = new DeviceInterface { Size = (uint)Marshal.SizeOf<DeviceInterface>() };
                if (!SetupDiEnumDeviceInterfaces(set, 0, ref ids, index, ref iface))
                {
                    if (Marshal.GetLastWin32Error() != 259) incomplete = true; // ERROR_NO_MORE_ITEMS
                    return (packs.OrderBy(pack => pack.Slot, StringComparer.Ordinal).ToArray(), incomplete);
                }

                _ = SetupDiGetDeviceInterfaceDetail(set, ref iface, 0, 0, out uint size, 0);
                if (size is < 8 or > 32768)
                {
                    incomplete = true;
                    continue;
                }
                nint detail = Marshal.AllocHGlobal((int)size);
                try
                {
                    // SP_DEVICE_INTERFACE_DETAIL_DATA_W cbSize is 8 on x64, 6 on x86.
                    // DevicePath begins after the DWORD on both.
                    Marshal.WriteInt32(detail, nint.Size == 8 ? 8 : 6);
                    if (!SetupDiGetDeviceInterfaceDetail(set, ref iface, detail, size, out _, 0) ||
                        Marshal.PtrToStringUni(detail + 4) is not { Length: > 0 } path)
                    {
                        incomplete = true;
                        continue;
                    }
                    var result = ReadPack(path);
                    incomplete |= result.Incomplete;
                    if (result.Pack is not null) packs.Add(result.Pack);
                }
                finally { Marshal.FreeHGlobal(detail); }
            }
            return (packs.OrderBy(pack => pack.Slot, StringComparer.Ordinal).ToArray(), true);
        }
        finally { SetupDiDestroyDeviceInfoList(set); }
    }

    private static (Pack? Pack, bool Incomplete) ReadPack(string path)
    {
        using var battery = CreateFile(path, 0x80000000, 3, 0, 3, 0, 0); // GENERIC_READ, share read/write, OPEN_EXISTING
        if (battery.IsInvalid) return (null, true);
        var zero = new byte[4];
        if (!Io(battery, QueryTag, zero, 4, out var tagData, out _, 4))
        {
            int error = Marshal.GetLastWin32Error();
            return (null, error is not (2 or 433)); // Empty slot or a removed device
        }
        uint tag = U32(tagData, 0);
        if (tag == 0) return (null, false);
        var info = new byte[12];
        BitConverter.GetBytes(tag).CopyTo(info, 0);
        if (!Io(battery, QueryInformation, info, 36, out var metadata, out _, 36)) return (null, true);
        uint capabilities = U32(metadata, 0);
        if ((capabilities & SystemBattery) == 0 || (capabilities & ShortTermBattery) != 0) return (null, false);

        var request = new byte[20]; // BATTERY_WAIT_STATUS, timeout = 0.
        BitConverter.GetBytes(tag).CopyTo(request, 0);
        bool hasStatus = Io(battery, QueryStatus, request, 16, out var status, out _, 16);
        bool? online = hasStatus && (U32(status, 0) & 1) != 0 ? true : null;
        uint? capacity = hasStatus ? BatteryValues.Capacity(U32(status, 4)) : null;
        int? rate = hasStatus ? BatteryValues.Rate(BitConverter.ToInt32(status, 12)) : null;

        info[4] = 1; // BatteryGranularityInformation
        uint? resolution = null;
        if (Io(battery, QueryInformation, info, 32, out var scales, out int scalesLength, 8) && scalesLength % 8 == 0)
        {
            for (int offset = 0; offset < scalesLength; offset += 8)
            {
                if (BatteryValues.Positive(U32(scales, offset)) is uint granularity)
                    resolution = Math.Max(resolution ?? 0, granularity);
            }
        }

        string? identity = null;
        info[4] = 7; // BatteryUniqueID
        if (Io(battery, QueryInformation, info, 1024, out var id, out int idLength, 4) && idLength % 2 == 0)
        {
            string unique = Encoding.Unicode.GetString(id, 0, idLength).Split('\0', 2)[0].Trim();
            if (unique.Length > 0)
                identity = Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(unique)));
        }

        // If any query crossed a tag change, discard the mixed snapshot and retry on the next read.
        if (!Io(battery, QueryTag, zero, 4, out var currentTag, out _, 4) || U32(currentTag, 0) != tag)
            return (null, true);

        return (new Pack(path, tag, identity, BatteryValues.Positive(U32(metadata, 12)),
            BatteryValues.Positive(U32(metadata, 16)), capacity, rate, resolution,
            BatteryValues.Positive(U32(metadata, 32)), (capabilities & RelativeCapacity) != 0, online), !hasStatus);
    }

    private static uint U32(byte[] data, int offset) => BitConverter.ToUInt32(data, offset);

    private static bool Io(SafeFileHandle device, uint code, byte[] input, int outputSize,
        out byte[] output, out int returned, int minimum)
    {
        output = new byte[outputSize];
        return DeviceIoControl(device, code, input, input.Length, output, output.Length, out returned, 0) &&
            returned >= minimum && returned <= outputSize;
    }

    private static Guid? ActivePlan()
    {
        if (PowerGetActiveScheme(0, out nint result) != 0 || result == 0) return null;
        try { return Marshal.PtrToStructure<Guid>(result); }
        finally { LocalFree(result); }
    }

    private static string? ReadPlanName(Guid plan)
    {
        uint size = 0;
        _ = PowerReadFriendlyName(0, ref plan, 0, 0, null, ref size);
        if (size is < 2 or > 4096) return null;
        var name = new byte[size];
        return PowerReadFriendlyName(0, ref plan, 0, 0, name, ref size) == 0 && size <= name.Length
            ? Encoding.Unicode.GetString(name, 0, (int)size).TrimEnd('\0')
            : null;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct DeviceInterface
    {
        internal uint Size;
        internal Guid InterfaceClass;
        internal uint Flags;
        internal nint Reserved;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct SystemStatus
    {
        internal byte Ac, Flags, Charge, Saver;
        internal uint Life, FullLife;
    }

    [DllImport("setupapi.dll", SetLastError = true, EntryPoint = "SetupDiGetClassDevsW")]
    private static extern nint SetupDiGetClassDevs(ref Guid guid, nint enumerator, nint owner, uint flags);
    [DllImport("setupapi.dll", SetLastError = true)]
    private static extern bool SetupDiEnumDeviceInterfaces(nint set, nint device, ref Guid guid, uint index, ref DeviceInterface data);
    [DllImport("setupapi.dll", SetLastError = true, EntryPoint = "SetupDiGetDeviceInterfaceDetailW")]
    private static extern bool SetupDiGetDeviceInterfaceDetail(nint set, ref DeviceInterface data,
        nint detail, uint size, out uint needed, nint device);
    [DllImport("setupapi.dll", SetLastError = true)]
    private static extern bool SetupDiDestroyDeviceInfoList(nint set);
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode, EntryPoint = "CreateFileW")]
    private static extern SafeFileHandle CreateFile(string path, uint access, uint share, nint security,
        uint creation, uint flags, nint template);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool DeviceIoControl(SafeFileHandle device, uint code, byte[] input, int inputSize,
        [Out] byte[] output, int outputSize, out int returned, nint overlapped);
    [DllImport("kernel32.dll")]
    private static extern bool GetSystemPowerStatus(out SystemStatus status);
    [DllImport("kernel32.dll")]
    private static extern bool GetSystemTimes(out ulong idle, out ulong kernel, out ulong user);
    [DllImport("kernel32.dll")]
    private static extern bool QueryUnbiasedInterruptTime(out ulong time);
    [DllImport("powrprof.dll")]
    private static extern uint PowerGetActiveScheme(nint key, out nint guid);
    [DllImport("powrprof.dll")]
    private static extern uint PowerReadFriendlyName(nint key, ref Guid plan, nint subgroup, nint setting,
        [Out] byte[]? buffer, ref uint size);
    [DllImport("kernel32.dll")]
    private static extern nint LocalFree(nint memory);
}

internal sealed class BatteryCapacityHistory
{
    public sealed record Point(DateTimeOffset Date, uint Full, bool Relative);

    internal static string DataFolder => Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "OpenGCC");
    private static string HistoryFile => Path.Combine(DataFolder, "battery-capacity.json");
    private Dictionary<string, List<Point>>? entries;

    internal IReadOnlyList<Point> Find(string identity, bool relative)
    {
        return Entries.TryGetValue(identity, out var points) ? points.Where(point => point.Relative == relative).ToArray() : [];
    }

    internal bool Record(WindowsBatteryProvider.Pack[] packs, DateTimeOffset time)
    {
        bool changed = false;
        foreach (var pack in packs)
        {
            if (pack.Identity is not { } identity || pack.Full is not uint full) continue;
            if (!Entries.TryGetValue(identity, out var points))
                Entries.Add(identity, points = []);
            var last = points.LastOrDefault(point => point.Relative == pack.Relative);
            if (last == null || last.Full != full && time - last.Date >= TimeSpan.FromMinutes(10))
            {
                points.Add(new Point(time, full, pack.Relative));
                if (points.Count > 64) points.RemoveAt(0);
                changed = true;
            }
        }

        while (Entries.Count > 32)
        {
            var oldest = Entries.MinBy(entry => entry.Value.LastOrDefault()?.Date);
            Entries.Remove(oldest.Key);
            changed = true;
        }
        return changed;
    }

    internal void Clear()
    {
        File.Delete(HistoryFile);
        entries = [];
    }

    internal void Save()
    {
        string temporary = HistoryFile + "." + Guid.NewGuid().ToString("N") + ".tmp";
        try
        {
            Directory.CreateDirectory(DataFolder);
            File.WriteAllText(temporary, JsonSerializer.Serialize(Entries));
            File.Move(temporary, HistoryFile, overwrite: true);
        }
        finally
        {
            try { File.Delete(temporary); }
            catch (Exception error) when (error is IOException or UnauthorizedAccessException) { }
        }
    }

    private Dictionary<string, List<Point>> Entries => entries ??= Load();

    private static Dictionary<string, List<Point>> Load()
    {
        try
        {
            var file = new FileInfo(HistoryFile);
            if (file.Exists && file.Length < 1024 * 1024)
            {
                var loaded = JsonSerializer.Deserialize<Dictionary<string, List<Point>>>(File.ReadAllText(file.FullName));
                if (loaded is not null)
                    return loaded.Where(item => item.Key.Length == 64 && item.Value is not null &&
                            item.Value.All(point => point is not null))
                        .ToDictionary(item => item.Key, item => item.Value.TakeLast(64).ToList());
            }
        }
        catch (Exception error) when (error is IOException or UnauthorizedAccessException or JsonException) { }
        return [];
    }
}
