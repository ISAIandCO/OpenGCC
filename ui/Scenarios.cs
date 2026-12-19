using System.Text.Json;
using Microsoft.UI.Xaml.Controls;

namespace OpenGCC;

internal sealed partial class MainWindow
{
    private sealed record Scenario(string English, string Russian, int Power, string Fan, int Kelvin,
        bool Nvidia, int KeyboardAc, int KeyboardDc, bool RequiresAc);

    private int scenarioRevision;
    private static readonly Scenario[] Scenarios =
    [
        new("Creator", "Творчество", 0, "Gaming", 6500, false, 0, 0, true),
        new("Turbo", "Турбо", 1, "Maximum", 0, true, 0, 0, true),
        new("Gaming", "Игровой", 0, "Gaming", 6800, true, 0, 0, true),
        new("Meeting", "Совещание", 0, "Eco", 6500, false, 0, 67, false),
        new("Power Saving Silence", "Экономия и тишина", 2, "Eco", 0, false, 0, 0, false)
    ];

    private string ScenarioName(Scenario scenario) => T(scenario.English, scenario.Russian);

    private Action BuildScenarios()
    {
        var card = Card(T("Operating scenarios", "Сценарии работы"));
        int selected = ReadSetting("LastScenario") is int saved && saved >= 0 && saved < Scenarios.Length ? saved : 0;
        var picker = Choices(T("Scenario", "Сценарий"), Scenarios.Select(ScenarioName).ToArray(), selected);
        var parameters = Text();
        var lastRun = Text();
        var access = Text();
        card.Children.Add(picker);
        card.Children.Add(parameters);
        card.Children.Add(access);
        card.Children.Add(ActionButton(T("Apply scenario", "Применить сценарий"), () =>
        {
            int index = picker.SelectedIndex;
            return index < 0 ? Task.CompletedTask : ApplyScenarioAsync(index, lastRun);
        }, () => ready && picker.SelectedIndex >= 0, true));
        card.Children.Add(lastRun);
        picker.SelectionChanged += (_, _) => UpdateControls();
        body.Children.Add(card);
        return () =>
        {
            if (picker.SelectedIndex < 0) return;
            var scenario = Scenarios[picker.SelectedIndex];
            bool onAc = system.Number("source") == 1;
            string plan = scenario.Power switch
            {
                1 => T("Performance", "Производительность"),
                2 => T("Battery saver", "Экономия"),
                _ => T("Balanced", "Баланс")
            };
            string color = scenario.Kelvin > 0 ? $"{scenario.Kelvin} K" : T("Original color", "Исходный цвет");
            string backlight = $"{(onAc ? scenario.KeyboardAc : scenario.KeyboardDc)}%";
            parameters.Text = $"{T("Windows power profile", "Профиль питания Windows")} · {plan}\n" +
                $"{T("Cooling", "Охлаждение")} · {ModeName(scenario.Fan)}\n" +
                $"{T("Color temperature", "Цветовая температура")} · {color}\n" +
                $"NVIDIA Dynamic Boost · {FlagLabel(scenario.Nvidia)}\n" +
                $"{T("Keyboard backlight (optional)", "Подсветка клавиатуры (необязательно)")} · {backlight}";
            access.Text = scenario.RequiresAc && !onAc ? T("This scenario requires AC power.", "Для этого сценария нужно питание от сети.") :
                (ScenarioHardwareBlock(scenario) ?? "");
        };
    }

    private static int[]? ScenarioPowerValues(JsonElement data)
    {
        var values = data.Property("profile_values");
        if (values.ValueKind != JsonValueKind.Array || values.GetArrayLength() != 4) return null;
        var result = new int[4];
        for (int i = 0; i < result.Length; i++)
        {
            if (values[i].ValueKind != JsonValueKind.Number || !values[i].TryGetInt32(out int value)) return null;
            result[i] = value;
        }
        return result;
    }

    private string? ScenarioHardwareBlock(Scenario scenario)
    {
        if (system.Text("conflict") is not null)
            return T("Another controller owns the hardware.", "Оборудованием управляет другое приложение.");
        if (!CanWrite) return AccessStatus();
        if (!FirmwareSupports("cooling") || scenario.Fan == "Maximum" && machine.Flag("maximum") != true ||
            scenario.Fan == "Curve" && machine.Flag("curveQualified") != true)
            return T("The required cooling mode is unavailable or unqualified.",
                "Обязательный режим охлаждения недоступен или не прошёл квалификацию.");
        if (!FirmwareSupports("boost"))
            return T("The required Dynamic Boost control is unavailable.", "Обязательное управление Dynamic Boost недоступно.");
        return null;
    }

    private int[]? ScenarioPowerPreset(Scenario scenario)
    {
        var presets = PowerPresets;
        return scenario.Power < presets.Length && presets[scenario.Power] is { Length: 4 } preset ? preset : null;
    }

    private static bool ScenarioHasFreshSpinup(JsonElement sample)
    {
        var time = sample.Property("sampledAtMs");
        if (time.ValueKind != JsonValueKind.Number || !time.TryGetInt64(out long sampledAt)) return false;
        long now = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        return ScenarioSafety.CoolingConfirmed(now, sampledAt, sample.Flag("spinup") == true,
            sample.Number("rpm1"), sample.Number("rpm2"));
    }

    private Task ApplyScenarioAsync(int index, TextBlock result) => RunExclusiveAsync(async () =>
    {
        var scenario = Scenarios[index];
        string cooling = T("Cooling", "Охлаждение");
        string power = T("Windows power profile", "Профиль питания Windows");
        string color = T("Display color", "Цвет дисплея");
        const string boost = "NVIDIA Dynamic Boost";
        string[] required = [cooling, boost, power, color];
        var results = required.ToDictionary(name => name, _ => T("Skipped because a prerequisite failed.",
            "Пропущено из-за невыполненного предусловия."));
        string preflight = T("Preflight", "Проверка предусловий");
        string step = preflight;
        bool submitted = false;
        string spinupRequired = T("Higher power requires confirmed spin-up from both fans.",
            "Для повышения мощности нужно подтверждение раскрутки обоих вентиляторов.");
        bool complete = false;
        int? source = null;


        async Task ReadSystemAsync()
        {
            var state = await backend.CallAsync("state");
            if (state.Property("machine") is { ValueKind: JsonValueKind.Object } current) machine = current;
            system = state.Property("system");
        }

        void CheckPreconditions()
        {
            if (exiting) throw new OperationCanceledException(T("OpenGCC is closing.", "OpenGCC закрывается."));
            string? why = ScenarioHardwareBlock(scenario);
            if (why is not null) throw new InvalidOperationException(why);
            if (source is not (0 or 1) || system.Number("source") != source || scenario.RequiresAc && source != 1)
                throw new InvalidOperationException(T("Power source is unknown, changed, or incompatible with the scenario.",
                    "Источник питания неизвестен, изменился или несовместим со сценарием."));
        }

        async Task ReadCoolingAsync()
        {
            telemetry = await backend.CallAsync("sample");
            confirmedFanMode = telemetry.Text("mode");
        }

        void CheckCooling(bool requireSpinup)
        {
            if (telemetry.Text("mode") != scenario.Fan)
                throw new InvalidOperationException(T("Read-back did not confirm the cooling mode.", "Чтение не подтвердило режим охлаждения."));
            if (requireSpinup && !ScenarioHasFreshSpinup(telemetry)) throw new InvalidOperationException(spinupRequired);
        }

        async Task SetAsync(string operation, object value)
        {
            submitted = true;
            var data = await backend.CallAsync(operation, value);
            if (operation is "power" or "temperature") system = data;
        }

        void Confirm(string name) => results[name] = submitted
            ? T("Applied and confirmed.", "Применено и подтверждено.")
            : T("Already at the requested value.", "Запрошенное значение уже установлено.");

        try
        {
            await ReadSystemAsync();
            source = system.Number("source");
            CheckPreconditions();
            int[] requested = ScenarioPowerPreset(scenario) ?? throw new InvalidOperationException(T(
                "The provider did not supply this Windows power preset.", "Провайдер не предоставил этот профиль питания Windows."));
            await ReadCoolingAsync();
            if (telemetry.Text("mode") is null || telemetry.Flag("boost") is null ||
                ScenarioPowerValues(system) is null || system.Text("plan") is null)
                throw new InvalidOperationException(T("A required baseline value could not be read.", "Не удалось прочитать обязательное исходное значение."));

            string? originalPlan = system.Text("plan_id") ?? system.Text("plan");
            int[]? originalPower = ScenarioPowerValues(system);
            int? originalColor = system.Number("temperature");
            bool mayRaisePower = ScenarioSafety.MayRaisePower(originalPower, requested) ||
                scenario.Nvidia && telemetry.Flag("boost") != true;
            if (mayRaisePower && scenario.Fan != "Maximum" &&
                (telemetry.Text("mode") != scenario.Fan || !ScenarioHasFreshSpinup(telemetry)))
                throw new InvalidOperationException(spinupRequired);

            step = cooling;
            await ReadSystemAsync();
            CheckPreconditions();
            if (telemetry.Text("mode") != scenario.Fan) await SetAsync("fan", scenario.Fan);
            await ReadCoolingAsync();
            CheckCooling(false);
            Confirm(step);

            step = boost;
            submitted = false;
            await ReadSystemAsync();
            CheckPreconditions();
            await ReadCoolingAsync();
            if (telemetry.Flag("boost") != scenario.Nvidia)
            {
                CheckCooling(scenario.Nvidia);
                await ReadSystemAsync();
                CheckPreconditions();
                CheckCooling(scenario.Nvidia);
                await SetAsync("boost", scenario.Nvidia);
                await ReadCoolingAsync();
            }
            if (telemetry.Flag("boost") != scenario.Nvidia)
                throw new InvalidOperationException(T("Read-back did not confirm Dynamic Boost.", "Чтение не подтвердило Dynamic Boost."));
            Confirm(step);

            step = power;
            submitted = false;
            await ReadCoolingAsync();
            await ReadSystemAsync();
            CheckPreconditions();
            int[]? before = ScenarioPowerValues(system);
            if ((system.Text("plan_id") ?? system.Text("plan")) != originalPlan ||
                before is null || originalPower is null || !before.SequenceEqual(originalPower))
                throw new InvalidOperationException(T("The active power scheme changed after preflight.",
                    "Активная схема питания изменилась после предварительной проверки."));
            if (!before.SequenceEqual(requested))
            {
                CheckCooling(ScenarioSafety.MayRaisePower(before, requested));
                await SetAsync("power", requested);
            }
            if (ScenarioPowerValues(system)?.SequenceEqual(requested) != true || system.Text("plan") is null ||
                submitted && system.Flag("managed_plan") != true)
                throw new InvalidOperationException(T("Read-back did not confirm the active power plan and AC/DC values.",
                    "Чтение не подтвердило активную схему питания и значения для сети и батареи."));
            string? plan = system.Text("plan_id") ?? system.Text("plan");
            Confirm(step);

            step = color;
            submitted = false;
            await ReadSystemAsync();
            CheckPreconditions();
            if (system.Number("temperature") != originalColor && system.Number("temperature") != scenario.Kelvin)
                throw new InvalidOperationException(T("The display color changed after preflight.",
                    "Цвет дисплея изменился после предварительной проверки."));
            if (system.Number("temperature") != scenario.Kelvin) await SetAsync("temperature", scenario.Kelvin);
            if (system.Number("temperature") != scenario.Kelvin)
                throw new InvalidOperationException(T("Read-back did not confirm the display color.", "Чтение не подтвердило цвет дисплея."));
            Confirm(step);

            step = T("Final verification", "Итоговая проверка");
            submitted = false;
            await ReadCoolingAsync();
            await ReadSystemAsync();
            CheckPreconditions();
            CheckCooling(false);
            if ((system.Text("plan_id") ?? system.Text("plan")) != plan || ScenarioPowerValues(system)?.SequenceEqual(requested) != true ||
                system.Number("temperature") != scenario.Kelvin || telemetry.Flag("boost") != scenario.Nvidia)
                throw new InvalidOperationException(T("A required setting changed during the operation.", "Во время операции изменился обязательный параметр."));
            SaveSetting("LastScenario", index);
            complete = true;
        }
        catch (Exception error)
        {
            string status = submitted
                ? T("Awaiting reconciliation. Read the current setting before retrying.",
                    "Результат требует сверки. Перед повтором прочитайте текущее значение.")
                : T("Blocked or failed.", "Заблокировано или завершилось ошибкой.");
            results[step] = $"{status} {error.Message}";
        }
        scenarioRevision++;
        result.Text = (complete
            ? T($"{ScenarioName(scenario)} applied.", $"Сценарий «{ScenarioName(scenario)}» применён.")
            : T($"{ScenarioName(scenario)} did not complete.", $"Сценарий «{ScenarioName(scenario)}» не завершён.")) +
            "\n" + string.Join('\n', results.Select(item => $"{item.Key} · {item.Value}")) +
            "\n" + T("Keyboard backlight · optional, skipped because the lighting operation is unqualified.",
                "Подсветка клавиатуры · необязательно, пропущено до квалификации операции.");
        if (page != Page.General) Report(result.Text, !complete);
    });
}
