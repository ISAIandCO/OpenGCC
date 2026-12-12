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
        var picker = Choices(T("Scenario", "Сценарий"), Scenarios.Select(ScenarioName), selected);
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
        }, () => CanWrite && picker.SelectedIndex >= 0 &&
            (!Scenarios[picker.SelectedIndex].RequiresAc || system.Number("source") == 1), true));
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
                $"{T("Keyboard backlight", "Подсветка клавиатуры")} · {backlight}";
            access.Text = scenario.RequiresAc && !onAc ? T("This scenario requires AC power.", "Для этого сценария нужно питание от сети.") :
                CanWrite ? "" : T("Firmware access is required for cooling, GPU boost and keyboard settings.",
                    "Для охлаждения, ускорения GPU и подсветки нужен доступ к оборудованию.");
        };
    }

    private Task ApplyScenarioAsync(int index, TextBlock result) => RunExclusiveAsync(async () =>
    {
        var scenario = Scenarios[index];
        var state = await backend.CallAsync("state");
        if (state.Property("machine") is { ValueKind: JsonValueKind.Object } current) machine = current;
        system = state.Property("system");
        bool onAc = system.Number("source") == 1;
        if (system.Text("conflict") is { } conflict)
            throw new InvalidOperationException(T($"Hardware is controlled by {conflict}.", $"Оборудованием управляет {conflict}."));
        if (!CanWrite)
            throw new InvalidOperationException(AccessStatus());
        if (scenario.RequiresAc && !onAc)
            throw new InvalidOperationException(T("This scenario requires AC power.", "Для этого сценария нужно питание от сети."));

        var incomplete = new List<string>();
        async Task Apply(string name, string operation, object value, Action<JsonElement>? accept = null)
        {
            try
            {
                var response = await backend.CallAsync(operation, value);
                accept?.Invoke(response);
            }
            catch (Exception error) { incomplete.Add($"{name} · {error.Message}"); }
        }

        await Apply(T("Power", "Питание"), "power", PowerPresets[scenario.Power], data => system = data);
        await Apply(T("Display color", "Цвет дисплея"), "temperature", scenario.Kelvin, data => system = data);
        bool requiresNetworkPower = scenario.RequiresAc && system.Number("source") != 1;
        if (!requiresNetworkPower && CanWrite)
        {
            if (FirmwareSupports("cooling") && (scenario.Fan != "Curve" || FirmwareSupports("curve")))
                await Apply(T("Cooling", "Охлаждение"), "fan", scenario.Fan);
            if (FirmwareSupports("boost"))
                await Apply("NVIDIA Dynamic Boost", "boost", scenario.Nvidia);
            try
            {
                SetLighting(await backend.CallAsync("lighting"));
                if (lighting.ValueKind == JsonValueKind.Object)
                    await Apply(T("Keyboard backlight", "Подсветка клавиатуры"), "lightSet",
                        new int?[] { system.Number("source") == 1 ? scenario.KeyboardAc : scenario.KeyboardDc, null }, data => lighting = data);
                else incomplete.Add(T("Keyboard backlight unavailable.", "Подсветка клавиатуры недоступна."));
            }
            catch (Exception error) { incomplete.Add($"{T("Keyboard backlight", "Подсветка клавиатуры")} · {error.Message}"); }
        }
        else incomplete.Add(requiresNetworkPower
            ? T("AC power was removed during application.", "Во время применения отключили питание от сети.")
            : T("Cooling, GPU boost and keyboard require firmware access.",
                "Охлаждение, ускорение GPU и подсветка требуют доступа к оборудованию."));

        try { telemetry = await backend.CallAsync("sample"); }
        catch (Exception error) { incomplete.Add($"{T("Read-back", "Чтение параметров")} · {error.Message}"); }
        scenarioRevision++;
        if (incomplete.Count == 0) SaveSetting("LastScenario", index);
        result.Text = incomplete.Count == 0
            ? T($"{ScenarioName(scenario)} applied.", $"Сценарий «{ScenarioName(scenario)}» применён.")
            : T($"{ScenarioName(scenario)} · check the following settings.", $"Сценарий «{ScenarioName(scenario)}» · проверьте настройки ниже.") +
                "\n" + string.Join('\n', incomplete);
        if (page != Page.General) Report(result.Text, incomplete.Count > 0);
    });
}
