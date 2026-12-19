using OpenGCC;

static TimeSpan At(int seconds) => TimeSpan.FromSeconds(seconds);
int checkCount = 0;
void Equal<T>(T actual, T expected, string assertion)
{
    checkCount++;
    if (!EqualityComparer<T>.Default.Equals(actual, expected))
        throw new InvalidOperationException($"{assertion}: expected {expected}, observed {actual}.");
}

static PreviewDecision Decision(PreviewReason reason, int? scenario = null) => new(reason, scenario);

ApplicationRule[] rules = [new("game.exe", 2, null), new("game.exe", 1, 3)];
var engine = new RuleEngine();
PreviewDecision Evaluate(int now, int? source = 1, bool conflict = false, bool protection = false) =>
    engine.Evaluate(At(now), source, protection, conflict, null, rules, 0, 4);

engine.Foreground("launcher.exe", "100/1", At(0));
Equal(Evaluate(0), Decision(PreviewReason.Supply, 0), "Launcher does not match the game executable");
engine.Foreground("GAME.EXE", "101/1", At(1));
Equal(Evaluate(3), Decision(PreviewReason.Supply, 0), "Focus must stabilize");
Equal(Evaluate(4), Decision(PreviewReason.Application, 2), "First matching rule wins after three seconds");
engine.Foreground("launcher.exe", "100/1", At(5));
Equal(Evaluate(20), Decision(PreviewReason.Application, 2), "Routine switch has a minimum hold");
Equal(Evaluate(34), Decision(PreviewReason.Supply, 0), "Exited profile after minimum hold");
engine.Foreground("game.exe", "101/1", At(35));
Equal(Evaluate(65), Decision(PreviewReason.Application, 2), "Stable focus re-enters the application rule");
engine.Foreground("game.exe", "101/2", At(66));
Equal(Evaluate(66, 0), Decision(PreviewReason.Waiting), "AC loss cancels the AC rule immediately");
Equal(Evaluate(69, 0), Decision(PreviewReason.Application, 3), "Only a DC-compatible application rule can win");
Equal(Evaluate(70, 0, conflict: true), Decision(PreviewReason.Conflict), "Ownership has priority over applications");
Equal(Evaluate(71, 0, conflict: true, protection: true), Decision(PreviewReason.Protection), "Protection has priority over ownership");
engine.Pause(At(100));
Equal(Evaluate(72, 0), Decision(PreviewReason.Paused), "Manual pause applies immediately");
Equal(Evaluate(73, null), Decision(PreviewReason.UnknownSupply), "Unknown supply suppresses all scenario previews");
Equal(Evaluate(100, 0), Decision(PreviewReason.Waiting), "Expired manual pause reevaluates the restored supply");
Equal(Evaluate(103, 0), Decision(PreviewReason.Application, 3), "Stable conditions are eligible again after pause");

var thermal = new RuleEngine();
PreviewDecision Heat(int now, int? cpu, int? rpm = null) => thermal.Evaluate(At(now), 1, false, false,
    cpu is null && rpm is null ? null : new ThermalReading(At(now), cpu, null, rpm, null), [], 0, 4);
Equal(Heat(0, 82), Decision(PreviewReason.Supply, 0), "Temperature spike alone does not suggest a change");
Equal(Heat(3, 70), Decision(PreviewReason.Supply, 0), "Brief spike clears");
foreach (int t in new[] { 10, 14, 18 })
    Equal(Heat(t, 80), Decision(PreviewReason.Supply, 0), "Heat must persist for ten seconds");
Equal(Heat(20, 80), Decision(PreviewReason.Thermal, 4), "Sustained heat recommends reduced power");
Equal(Heat(22, 72), Decision(PreviewReason.Thermal, 4), "Exit threshold differs from entry threshold");
Equal(Heat(23, 69), Decision(PreviewReason.Thermal, 4), "Lower temperature preserves the minimum hold");
Equal(Heat(24, null), Decision(PreviewReason.Supply, 0), "Missing readings stop thermal optimization immediately");
foreach (int t in new[] { 30, 34, 38 })
    Equal(Heat(t, null, 4800), Decision(PreviewReason.Supply, 0), "RPM also requires sustained samples");
Equal(Heat(40, null, 4800), Decision(PreviewReason.Thermal, 4), "Sustained RPM recommends reduced power");
Equal(thermal.Evaluate(At(46), 1, false, false, new ThermalReading(At(40), null, null, 4800, null), [], 0, 4),
    Decision(PreviewReason.Supply, 0), "Replayed stale sample cancels thermal optimization");

Equal(ScenarioSafety.CoolingConfirmed(10000, 9500, true, 1800, 0), false, "Zero RPM on either fan blocks higher power");
Equal(ScenarioSafety.CoolingConfirmed(10000, 9500, true, null, 1800), false, "Missing RPM on either fan blocks higher power");
Equal(ScenarioSafety.CoolingConfirmed(10000, 9500, false, 1800, 1800), false, "RPM snapshots alone do not prove spin-up");
Equal(ScenarioSafety.CoolingConfirmed(10000, 9500, true, 1800, 1800), true, "Both channels and spin-up proof are required");
Equal(ScenarioSafety.CoolingConfirmed(10000, 4000, true, 1800, 1800), false, "Expired read-back blocks higher power");
Equal(ScenarioSafety.CoolingConfirmed(10000, 10001, true, 1800, 1800), false, "Future provider timestamps are invalid");
Equal(ScenarioSafety.CoolingConfirmed(10000, null, true, 1800, 1800), false, "Missing timestamps are invalid");
Equal(ScenarioSafety.MayRaisePower([100, 100, 40, 70], [100, 100, 10, 45]), true, "More aggressive EPP can raise power");
Equal(ScenarioSafety.MayRaisePower([100, 100, 40, 70], [99, 85, 75, 90]), false, "Less aggressive AC and DC settings are allowed");
Equal(ScenarioSafety.MayRaisePower([100, 85, 40, 90], [100, 100, 40, 90]), true, "DC changes are also guarded");
Equal(ScenarioSafety.MayRaisePower(null, [99, 85, 75, 90]), true, "Unknown baseline is guarded");
Console.WriteLine($"{checkCount} rule-engine and scenario-safety checks passed.");
