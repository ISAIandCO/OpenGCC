using System.Net.NetworkInformation;
using System.Text.Json;
using Microsoft.UI.Xaml.Controls;
using Windows.Devices.Sensors;

namespace OpenGCC;

internal sealed partial class MainWindow
{
    private void AddObservations(StackPanel parent)
    {
        var local = Text();
        parent.Children.Add(ActionButton(T("CPU, GPU engines and network links", "CPU, движки GPU и сетевые подключения"),
            () => RunExclusiveAsync(async () =>
            {
                local.Text = T("Reading local counters…", "Чтение локальных счётчиков…");
                var counters = await backend.CallAsync("activity");
                var lines = new List<string>
                {
                    $"{DateTime.Now:T} · CPU {Reading(counters, "mhz", " MHz")} · {Reading(counters, "load", "%")}",
                    T("Top active engines by LUID and PID. Activity alone cannot explain a wake-up.",
                      "Активные движки по LUID и PID. По одному замеру нельзя установить причину пробуждения GPU.")
                };
                var engines = counters.Property("engines");
                if (engines.ValueKind != JsonValueKind.Array)
                    lines.Add(T("WDDM counters unavailable", "Счётчики WDDM недоступны"));
                else if (engines.GetArrayLength() == 0)
                    lines.Add(T("No active engine samples", "Нет замеров активных движков"));
                else foreach (var engine in engines.EnumerateArray())
                    lines.Add($"{engine.Text("luid")} · PID {engine.Number("pid")} · {engine.Text("kind")} · {engine.Number("busy")}%");
                try
                {
                    var value = LightSensor.GetDefault()?.GetCurrentReading()?.IlluminanceInLux;
                    lines.Add(value is >= 0 ? $"ALS · {value:N0} lx" : T("No light sensor reading", "Нет показания датчика света"));
                }
                catch (Exception) { lines.Add(T("Light sensor unavailable", "Датчик света недоступен")); }
                bool ru = russian;
                lines.AddRange(await Task.Run(() => LinkStatus(ru)));
                local.Text = string.Join('\n', lines);
            }), () => ready && !smoke));
        parent.Children.Add(local);
    }

    private static List<string> LinkStatus(bool ru)
    {
        var result = new List<string>();
        try
        {
            foreach (var adapter in NetworkInterface.GetAllNetworkInterfaces().Where(n =>
                n.OperationalStatus == OperationalStatus.Up && n.NetworkInterfaceType is
                    NetworkInterfaceType.Ethernet or NetworkInterfaceType.Wireless80211))
            {
                var stats = adapter.GetIPStatistics();
                string speed = adapter.Speed > 0 ? $"{adapter.Speed / 1e6:N0} Mbps" : "—";
                result.Add($"{adapter.NetworkInterfaceType} · {speed} · " +
                    (ru ? "Ошибки приёма / передачи" : "RX / TX errors") +
                    $" {stats.IncomingPacketsWithErrors} / {stats.OutgoingPacketsWithErrors}");
            }
            if (result.Count == 0) result.Add(ru ? "Нет активных линий Ethernet/Wi-Fi" : "No active Ethernet/Wi-Fi links");
        }
        catch (Exception) { result.Add(ru ? "Статистика сети недоступна" : "Network statistics unavailable"); }
        return result;
    }

    private Action AddSampleHistory()
    {
        var card = Card(T("Recent readings", "Последние показания"));
        var enable = new ToggleSwitch { Header = T("Keep 60 readings on this page", "Хранить 60 замеров на этой странице") };
        var readings = Text();
        var marks = Text();
        var samples = new Queue<string>();
        var markers = new Queue<string>();
        JsonElement previous = default;
        long lastUpdate = 0;
        var mark = new Button { Content = T("Mark noise or stutter", "Отметить шум или задержку"), IsEnabled = false };
        void Reset()
        {
            previous = telemetry;
            samples.Clear();
            markers.Clear();
            readings.Text = marks.Text = "";
            mark.IsEnabled = false;
        }
        enable.Toggled += (_, _) => Reset();
        mark.Click += (_, _) =>
        {
            if (samples.Count == 0 || Environment.TickCount64 - lastUpdate > 5000) { mark.IsEnabled = false; return; }
            if (markers.Count == 8) markers.Dequeue();
            markers.Enqueue("★ " + samples.Last());
            marks.Text = string.Join('\n', markers.Reverse());
        };
        var clear = new Button { Content = T("Clear samples and marks", "Удалить замеры и отметки") };
        clear.Click += (_, _) => Reset();
        card.Children.Add(enable);
        card.Children.Add(Text(T("Time · CPU load · CPU/GPU °C · Fan 1/2 RPM. In memory only. Frame times are not measured.",
            "Время · нагрузка CPU · CPU/GPU °C · вентиляторы 1/2 об/мин. Только в памяти. Время кадров не измеряется.")));
        card.Children.Add(mark);
        card.Children.Add(clear);
        card.Children.Add(marks);
        card.Children.Add(readings);
        card.Unloaded += (_, _) => { enable.IsOn = false; Reset(); };
        body.Children.Add(card);
        return () =>
        {
            if (!enable.IsOn || !Foreground || telemetry.ValueKind != JsonValueKind.Object || previous.Equals(telemetry)) return;
            previous = telemetry;
            lastUpdate = Environment.TickCount64;
            if (samples.Count == 60) samples.Dequeue();
            samples.Enqueue($"{DateTime.Now:T} · {Reading(telemetry, "cpu_load", "%")} · " +
                $"{Reading(telemetry, "cpu")}/{Reading(telemetry, "gpu")} · {Reading(telemetry, "rpm1")}/{Reading(telemetry, "rpm2")}");
            readings.Text = string.Join('\n', samples.Reverse());
            mark.IsEnabled = true;
        };
    }
}
