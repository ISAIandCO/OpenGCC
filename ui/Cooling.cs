using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Shapes;
using Windows.Foundation;

namespace OpenGCC;

internal sealed partial class MainWindow
{
    private int FullDuty => machine.Number("maxDuty") is > 0 and <= 255 ? machine.Number("maxDuty")!.Value : 229;

    private void BuildCooling()
    {
        var modes = Card(T("Fan modes", "Режимы вентиляторов"));
        var active = Text(size: 22);
        var sensors = Text();
        var access = Text();
        modes.Children.Add(active);
        modes.Children.Add(sensors);
        modes.Children.Add(access);
        string[] modesInOrder = ["Normal", "Maximum", "Curve", "Gaming", "Eco"];
        var mode = Choices(T("Select mode", "Выбор режима"), modesInOrder.Select(ModeName).ToArray());
        var setMode = FollowSelection(mode, scenarioSetting: true);
        modes.Children.Add(mode);
        modes.Children.Add(ActionButton(T("Apply mode", "Применить режим"), () =>
        {
            string requested = modesInOrder[mode.SelectedIndex];
            return RunAsync("fan", requested, _ => confirmedFanMode = requested, sampleAfter: true);
        }, () => CanWrite && FirmwareSupports("cooling") && mode.SelectedIndex >= 0 &&
            (modesInOrder[mode.SelectedIndex] != "Curve" || FirmwareSupports("curve")) &&
            (modesInOrder[mode.SelectedIndex] != "Maximum" || FirmwareSupports("maximum")), true));
        mode.SelectionChanged += (_, _) => UpdateControls();
        modes.Children.Add(Text(T("Fn + Esc selects the next available mode.", "Fn + Esc включает следующий доступный режим.")));

        var editor = Card(T("Custom fan curve", "Пользовательская кривая"));
        var origin = Text();
        var chart = new Canvas { Height = 255, Style = Style("OpenGCCCurveBackground") };
        AutomationProperties.SetName(chart, T("Fan duty by temperature", "Скорость вентилятора по температуре"));
        editor.Children.Add(origin);
        editor.Children.Add(Text(T("Read the curve, edit its points, then apply on AC power. Both axes run from 0 to 100. The last point must have nonzero PWM. Low fan speeds may cause overheating. The saved curve is restored at startup.",
            "Считайте кривую, измените точки и примените при питании от сети. Обе шкалы от 0 до 100. У последней точки ШИМ должен быть выше нуля. Слишком низкие обороты могут привести к перегреву. Сохранённая кривая восстанавливается при запуске.")));
        editor.Children.Add(chart);
        var pointPicker = Choices(T("Control point", "Точка кривой"), []);
        var temperature = NumberBox(T("Temperature (°C)", "Температура (°C)"), 0, 100, 0);
        var speed = NumberBox(T("PWM (%)", "ШИМ (%)"), 0, 100, 0);
        editor.Children.Add(pointPicker);
        editor.Children.Add(temperature);
        editor.Children.Add(speed);
        var points = Array.Empty<(int Temperature, int Duty)>();
        bool settingPicker = false;
        int dragIndex = -1;
        var dragMarker = new Ellipse { Width = 14, Height = 14, Opacity = 0.65, IsHitTestVisible = false, Style = Style("OpenGCCCurvePoint") };
        bool editable() => ready && curve.Flag("editable") == true && points.Length > 0;
        availability.Add((pointPicker, editable));
        availability.Add((temperature, editable));
        availability.Add((speed, editable));
        pointPicker.SelectionChanged += (_, _) =>
        {
            if (settingPicker || pointPicker.SelectedIndex < 0 || pointPicker.SelectedIndex >= points.Length) return;
            var point = points[pointPicker.SelectedIndex];
            temperature.Value = point.Temperature;
            speed.Value = point.Duty * 100d / FullDuty;
            DrawChart();
        };
        editor.Children.Add(ActionButton(T("Update point", "Обновить точку"), () => EditPointAsync(
            pointPicker.SelectedIndex, temperature.Value, speed.Value), editable));
        editor.Children.Add(ActionButton(T("Read firmware curve", "Считать кривую из прошивки"),
            () => RunAsync("curve", null, data => curve = data), () => machine.Flag("connected") == true && FirmwareSupports("curve_read")));
        editor.Children.Add(ActionButton(T("Reset edits", "Сбросить правки"),
            () => RunAsync("curveReset", null, data => curve = data), editable));
        editor.Children.Add(ActionButton(T("Apply curve", "Применить кривую"),
            () => RunAsync("curveSet", null, data =>
            {
                curve = data;
                confirmedFanMode = "Curve";
            }, message: T("Curve applied and verified.", "Кривая применена и проверена."), sampleAfter: true),
            () => CanWrite && FirmwareSupports("curve") && FirmwareSupports("curve_write") &&
                system.Number("source") == 1 && curve.Flag("applicable") == true, true));
        Pair(modes, editor);

        Task EditPointAsync(int index, double temp, double percent)
        {
            if (index < 0 || index >= points.Length || !double.IsFinite(temp) || !double.IsFinite(percent))
                return Task.CompletedTask;
            return RunAsync("curveEdit", new[] { index, (int)Math.Round(Math.Clamp(temp, 0, 100)),
                (int)Math.Round(Math.Clamp(percent, 0, 100) * FullDuty / 100) }, data => curve = data);
        }

        const int left = 39, top = 22, right = 19, bottom = 35;
        Point Plot(double degrees, double duty)
        {
            return new Point(left + Math.Max(0, chart.ActualWidth - left - right) * degrees / 100,
                top + (chart.Height - top - bottom) * (1 - duty / FullDuty));
        }

        void DrawChart()
        {
            if (chart.ActualWidth <= left + right || dragIndex >= 0) return;
            chart.Children.Clear();
            void Line(Point a, Point b, string style)
            {
                chart.Children.Add(new Line { X1 = a.X, X2 = b.X, Y1 = a.Y, Y2 = b.Y, Style = Style(style) });
            }
            void Label(string value, double x, double y)
            {
                var label = Text(value, 11);
                label.Style = Style("OpenGCCCurveLabel");
                Canvas.SetLeft(label, x);
                Canvas.SetTop(label, y);
                chart.Children.Add(label);
            }
            Label(T("PWM (%)", "ШИМ (%)"), 6, 1);
            Label("°C", Math.Max(left, chart.ActualWidth - 24), chart.Height - 18);
            for (int step = 0; step <= 100; step += 20)
            {
                var vertical = Plot(step, 0);
                var horizontal = Plot(0, step * FullDuty / 100d);
                Line(vertical, Plot(step, FullDuty), "OpenGCCCurveGrid");
                Line(horizontal, Plot(100, step * FullDuty / 100d), "OpenGCCCurveGrid");
                Label($"{step}", vertical.X - 7, chart.Height - bottom + 4);
                Label($"{step}", 8, horizontal.Y - 8);
            }
            if (telemetry.Number("cpu") is int cpu and >= 0 and <= 100)
                Line(Plot(cpu, 0), Plot(cpu, FullDuty), "OpenGCCCurveTemperature");
            if (points.Length == 0) return;
            var graph = new Polyline { Style = Style("OpenGCCCurvePath") };
            graph.Points.Add(Plot(0, points[0].Duty));
            foreach (var point in points) graph.Points.Add(Plot(point.Temperature, point.Duty));
            graph.Points.Add(Plot(100, points[^1].Duty));
            chart.Children.Add(graph);
            for (int i = 0; i < points.Length; i++)
            {
                var (degrees, duty) = points[i];
                var pixel = Plot(degrees, duty);
                double size = i == pointPicker.SelectedIndex ? 12 : 8;
                var marker = new Ellipse { Width = size, Height = size, Style = Style("OpenGCCCurvePoint") };
                Canvas.SetLeft(marker, pixel.X - size / 2);
                Canvas.SetTop(marker, pixel.Y - size / 2);
                chart.Children.Add(marker);
            }
        }

        chart.SizeChanged += (_, _) => DrawChart();
        chart.PointerPressed += (_, args) =>
        {
            if (!editable() || busy) return;
            var pressed = args.GetCurrentPoint(chart).Position;
            for (int i = 0; i < points.Length; i++)
            {
                var pixel = Plot(points[i].Temperature, points[i].Duty);
                if (Math.Pow(pixel.X - pressed.X, 2) + Math.Pow(pixel.Y - pressed.Y, 2) > 15 * 15) continue;
                pointPicker.SelectedIndex = i;
                if (chart.CapturePointer(args.Pointer))
                {
                    dragIndex = i;
                    Canvas.SetLeft(dragMarker, pixel.X - dragMarker.Width / 2);
                    Canvas.SetTop(dragMarker, pixel.Y - dragMarker.Height / 2);
                    chart.Children.Add(dragMarker);
                }
                args.Handled = true;
                break;
            }
        };
        chart.PointerMoved += (_, args) =>
        {
            if (dragIndex < 0) return;
            var pixel = args.GetCurrentPoint(chart).Position;
            Canvas.SetLeft(dragMarker, Math.Clamp(pixel.X, left, Math.Max(left, chart.ActualWidth - right)) - dragMarker.Width / 2);
            Canvas.SetTop(dragMarker, Math.Clamp(pixel.Y, top, chart.Height - bottom) - dragMarker.Height / 2);
        };
        chart.PointerReleased += async (_, args) =>
        {
            if (dragIndex < 0) return;
            int index = dragIndex;
            var pixel = args.GetCurrentPoint(chart).Position;
            dragIndex = -1;
            chart.ReleasePointerCapture(args.Pointer);
            await EditPointAsync(index, (pixel.X - left) * 100 / Math.Max(1, chart.ActualWidth - left - right),
                100 - (pixel.Y - top) * 100 / (chart.Height - top - bottom));
        };
        chart.PointerCaptureLost += (_, _) => { dragIndex = -1; DrawChart(); };

        string? previous = null;
        int? previousCpu = null;
        updatePage = () =>
        {
            string? observedMode = confirmedFanMode ?? telemetry.Text("mode");
            active.Text = ModeName(observedMode);
            if (observedMode == "Curve" && telemetry.Flag("thermalOverride") == true)
                active.Text += T(" · Temporary 100% PWM", " · Временно 100% ШИМ");
            if (observedMode == "Maximum")
                active.Text += " · " + (telemetry.Flag("spinup") switch
                {
                    true => T("Both fans rotating", "Оба вентилятора вращаются"),
                    false => T("Check each fan", "Проверьте оба вентилятора"),
                    _ => T("Rotation unconfirmed", "Вращение не подтверждено")
                });
            setMode(Array.IndexOf(modesInOrder, observedMode));
            sensors.Text = $"CPU {Reading(telemetry, "cpu", " °C")}    GPU {Reading(telemetry, "gpu", " °C")}\n{FanReadings()}";
            access.Text = AccessStatus();
            var data = curve.Property("points");
            origin.Text = curve.Flag("editable") == true
                ? curve.Flag("valid") == true
                    ? T("Drag a point or edit its temperature and PWM.", "Перетащите точку или измените её температуру и ШИМ.")
                    : T("For a valid draft, put points in temperature order with non-decreasing PWM and a nonzero final PWM.",
                        "Для корректного черновика расположите точки по температуре, задайте неубывающий ШИМ и ненулевой ШИМ последней точки.")
                : data.ValueKind == JsonValueKind.Array
                    ? T("Saved preview. Read the active firmware curve to edit it.", "Сохранённая кривая. Для правки считайте активную кривую из прошивки.")
                    : T("Read the active firmware curve to edit it.", "Считайте активную кривую из прошивки для редактирования.");
            string? snapshot = curve.ValueKind == JsonValueKind.Object ? curve.GetRawText() : null;
            if (snapshot != previous)
            {
                previous = snapshot;
                points = data.ValueKind == JsonValueKind.Array
                    ? data.EnumerateArray().Select(item => (item[0].GetInt32(), item[1].GetInt32())).ToArray()
                    : [];
                int selected = Math.Clamp(pointPicker.SelectedIndex, 0, Math.Max(0, points.Length - 1));
                settingPicker = true;
                pointPicker.Items.Clear();
                for (int i = 0; i < points.Length; i++)
                    pointPicker.Items.Add($"{i + 1}   ·   {points[i].Temperature} °C   /   {points[i].Duty * 100d / FullDuty:N0}%");
                pointPicker.SelectedIndex = points.Length == 0 ? -1 : selected;
                settingPicker = false;
                if (points.Length > 0)
                {
                    temperature.Value = points[selected].Temperature;
                    speed.Value = points[selected].Duty * 100d / FullDuty;
                }
                DrawChart();
            }
            int? cpu = telemetry.Number("cpu");
            if (previousCpu != cpu)
            {
                previousCpu = cpu;
                DrawChart();
            }
        };
    }
}
