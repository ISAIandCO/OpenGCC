using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.Storage.Pickers;

namespace OpenGCC;

internal sealed partial class MainWindow
{
    private Action CompatibilityPage()
    {
        var card = Card(T("Windows diagnostics", "Диагностика Windows"));
        card.Children.Add(Text(T(
            "Collect a local snapshot of Windows, firmware identifiers, memory, storage, power and recent system event categories. The hardware service is optional.",
            "Соберите локальный снимок Windows, идентификаторов прошивки, памяти, накопителей, питания и категорий недавних системных событий. Служба оборудования необязательна.")));
        var limitations = Text();
        card.Children.Add(limitations);
        var status = Text(T("Ready to collect.", "Можно начать сбор."));
        var preview = new TextBox
        {
            Header = T("Export preview", "Предпросмотр экспорта"),
            IsReadOnly = true,
            TextWrapping = TextWrapping.Wrap,
            AcceptsReturn = true,
            MaxHeight = 380,
        };
        var changes = new TextBox
        {
            Header = T("Before → after", "До → после"),
            IsReadOnly = true,
            TextWrapping = TextWrapping.Wrap,
            AcceptsReturn = true,
            MaxHeight = 340,
            PlaceholderText = T("Open a baseline and collect or open a second snapshot.",
                "Откройте исходный отчёт и соберите или откройте второй снимок."),
        };
        var actions = new StackPanel { Spacing = 8 };
        PassiveReport? captured = null;
        PassiveReport? before = null;
        PassiveReport? after = null;
        bool busy = false;

        string CandidateLabel(PassiveReport value) => value.Candidate switch
        {
            "se4-reference" => T("Identity matches the SE4 FB0F reference.", "Идентификация соответствует эталону SE4 FB0F."),
            "se4-unqualified" => T("SE4 identity or firmware needs qualification.", "Идентификация или прошивка SE4 требует проверки."),
            "ke4-unqualified" => T("KE4 candidate. OEM operations need separate qualification.", "Предполагаемая KE4. Операции OEM требуют отдельной проверки."),
            "xe4-unqualified" => T("XE4 candidate. OEM operations need separate qualification.", "Предполагаемая XE4. Операции OEM требуют отдельной проверки."),
            _ => T("Platform is unknown or outside the tested scope.", "Платформа не определена или не входит в число проверенных."),
        };

        void ShowChanges()
        {
            if (before is null || after is null) return;
            var differences = before.Compare(after).Select(change =>
                $"{change.Field}    {change.Before ?? "—"} → {change.After ?? "—"}");
            string details = string.Join(Environment.NewLine, differences);
            changes.Text = details.Length == 0 ? T("The report fields match.", "Поля отчётов совпадают.") : details;
        }

        var collect = new Button { Content = T("Collect snapshot", "Собрать снимок"), Style = Style("OpenGCCPrimaryButton") };
        var save = new Button { Content = T("Save preview…", "Сохранить предпросмотр…"), IsEnabled = false };
        var openBefore = new Button { Content = T("Open before…", "Открыть отчёт «до»…") };
        var openAfter = new Button { Content = T("Open after…", "Открыть отчёт «после»…") };
        var buttons = new[] { collect, save, openBefore, openAfter };

        async Task WithStatus(Func<Task> action, string error)
        {
            if (busy) return;
            busy = true;
            foreach (var button in buttons) button.IsEnabled = false;
            try { await action(); }
            catch (Exception) { status.Text = error; }
            finally
            {
                busy = false;
                foreach (var button in buttons) button.IsEnabled = true;
                save.IsEnabled = captured is not null;
            }
        }

        collect.Click += async (_, _) => await WithStatus(async () =>
        {
            status.Text = T("Collecting Windows data…", "Сбор данных Windows…");
            string? version = typeof(MainWindow).Assembly.GetName().Version?.ToString();
            captured = await Task.Run(() => PassiveInventory.CaptureAsync(version));
            after = captured;
            preview.Text = captured.Json();
            string provider = captured["provider"] switch
            {
                "partial" => T(" Some Windows providers were unavailable.", " Некоторые источники Windows недоступны."),
                "unavailable" => T(" Windows inventory provider is unavailable.", " Источник инвентаризации Windows недоступен."),
                "timeout" => T(" Windows inventory provider timed out.", " Истекло время ожидания источника инвентаризации Windows."),
                _ => "",
            };
            status.Text = CandidateLabel(captured) + provider;
            ShowChanges();
        }, T("Windows diagnostics could not be collected.", "Не удалось собрать диагностику Windows."));

        save.Click += async (_, _) => await WithStatus(async () =>
        {
            if (captured is null) return;
            var picker = new FileSavePicker { SuggestedFileName = "OpenGCC-compatibility.json" };
            picker.FileTypeChoices.Add("JSON", [".json"]);
            WinRT.Interop.InitializeWithWindow.Initialize(picker, WinRT.Interop.WindowNative.GetWindowHandle(this));
            var selected = await picker.PickSaveFileAsync();
            if (selected is null) return;
            await Windows.Storage.FileIO.WriteTextAsync(selected, preview.Text);
            status.Text = T("Preview saved.", "Предпросмотр сохранён.");
        }, T("Could not save the report.", "Не удалось сохранить отчёт."));

        async Task OpenAsync(bool baseline)
        {
            var picker = new FileOpenPicker();
            picker.FileTypeFilter.Add(".json");
            WinRT.Interop.InitializeWithWindow.Initialize(picker, WinRT.Interop.WindowNative.GetWindowHandle(this));
            var file = await picker.PickSingleFileAsync();
            if (file is null) return;
            using var stream = await file.OpenStreamForReadAsync();
            var value = await PassiveReport.ReadAsync(stream);
            if (baseline) before = value;
            else after = value;
            status.Text = T("Snapshot loaded. ", "Снимок загружен. ") + CandidateLabel(value);
            ShowChanges();
        }

        string importError = T("Could not open the report. Choose a valid Compatibility/1 or Diagnostics/3 JSON file (up to 128 KiB).",
            "Не удалось открыть отчёт. Выберите действительный JSON Compatibility/1 или Diagnostics/3 размером до 128 КиБ.");
        openBefore.Click += async (_, _) => await WithStatus(() => OpenAsync(true), importError);
        openAfter.Click += async (_, _) => await WithStatus(() => OpenAsync(false), importError);

        foreach (var button in buttons) actions.Children.Add(button);
        card.Children.Add(actions);
        card.Children.Add(status);
        card.Children.Add(Text(T("Reports grant no hardware access. A dash or null means the information is unknown.",
            "Отчёты не предоставляют доступа к оборудованию. Прочерк или null означают, что данные неизвестны.")));
        card.Children.Add(preview);
        card.Children.Add(changes);
        body.Children.Add(card);
        return () => limitations.Text = AccessStatus() + "\n" +
            T("No verified fixed submaximum PWM, separate curves, keyboard feature reports, PL1/PL2 writes, voltage offsets, GPU clocks or MUX switching. Use firmware Setup for boot options.",
              "Не подтверждены фиксированный ШИМ ниже максимума, раздельные кривые, HID-профили клавиатуры, запись PL1/PL2, смещения напряжения, частоты GPU и переключение MUX. Параметры загрузки доступны в настройках прошивки.");
    }
}