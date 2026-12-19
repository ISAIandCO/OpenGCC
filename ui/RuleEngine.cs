namespace OpenGCC;

internal enum PreviewReason
{
    Protection, Conflict, UnknownSupply, Paused, Thermal, Application, Supply, Waiting
}

internal readonly record struct PreviewDecision(PreviewReason Reason, int? Scenario = null);
internal readonly record struct ApplicationRule(string Executable, int? Ac, int? Dc);
internal readonly record struct ThermalReading(TimeSpan At, int? Cpu, int? Gpu, int? Fan1, int? Fan2);

internal static class ScenarioSafety
{
    internal static bool MayRaisePower(IReadOnlyList<int>? current, IReadOnlyList<int> requested) =>
        current is null || current.Count != 4 || requested[0] > current[0] || requested[1] > current[1] ||
            requested[2] < current[2] || requested[3] < current[3];

    internal static bool CoolingConfirmed(long now, long? sampledAt, bool spinup, int? fan1, int? fan2) =>
        sampledAt <= now && sampledAt > now - 6000 && spinup && fan1 is > 0 && fan2 is > 0;
}

internal sealed class RuleEngine
{
    private static readonly TimeSpan Entry = TimeSpan.FromSeconds(3);
    private static readonly TimeSpan Exit = TimeSpan.FromSeconds(15);
    private static readonly TimeSpan Hold = TimeSpan.FromSeconds(30);
    private static readonly TimeSpan Freshness = TimeSpan.FromSeconds(6);
    private static readonly TimeSpan ThermalEntry = TimeSpan.FromSeconds(10);

    private string? foreground;
    private string? foregroundIdentity;
    private TimeSpan foregroundSince;
    private TimeSpan? pauseUntil;
    private PreviewDecision? previous;
    private TimeSpan? switchedAt;
    private int? lastSource;
    private TimeSpan? thermalSince;
    private TimeSpan thermalStarted;
    private TimeSpan? lastSample;
    private bool thermal;

    internal void Foreground(string? executable, string? identity, TimeSpan now)
    {
        if (string.Equals(foregroundIdentity, identity, StringComparison.Ordinal)) return;
        foreground = executable;
        foregroundIdentity = identity;
        foregroundSince = now;
    }

    internal void Pause(TimeSpan? until)
    {
        pauseUntil = until;
        previous = null;
    }

    internal PreviewDecision Evaluate(TimeSpan now, int? source, bool protection, bool conflict,
        ThermalReading? reading, IReadOnlyList<ApplicationRule> rules, int? acDefault, int? dcDefault)
    {
        if (source != lastSource)
        {
            lastSource = source;
            previous = null;
            switchedAt = null;
            foregroundSince = now;
        }
        if (protection) return Block(PreviewReason.Protection, now);
        if (conflict) return Block(PreviewReason.Conflict, now);
        if (source is not (0 or 1)) return Block(PreviewReason.UnknownSupply, now);
        if (pauseUntil > now) return Block(PreviewReason.Paused, now);

        UpdateThermal(now, reading);
        if (thermal) return new(PreviewReason.Thermal, 4);

        int? target = null;
        foreach (var rule in rules)
        {
            if (!string.Equals(rule.Executable, foreground, StringComparison.OrdinalIgnoreCase)) continue;
            target = source == 1 ? rule.Ac : rule.Dc;
            if (Allowed(target, source.Value)) break;
            target = null;
        }
        int? fallback = source == 1 ? acDefault : dcDefault;
        if (!Allowed(fallback, source.Value)) fallback = null;
        var next = target.HasValue ? new PreviewDecision(PreviewReason.Application, target) : new(PreviewReason.Supply, fallback);
        if (target.HasValue && now - foregroundSince < Entry)
            return previous ?? new(PreviewReason.Waiting);
        if (previous is { } current && next != current)
        {
            if (current.Reason == PreviewReason.Application && now - foregroundSince < Exit || now - switchedAt < Hold)
                return current;
        }
        if (previous != next)
        {
            if (previous.HasValue) switchedAt = now;
            previous = next;
        }
        return next;
    }

    private static bool Allowed(int? target, int source) => target is >= 0 and <= 4 && (source == 1 || target >= 3);

    private PreviewDecision Block(PreviewReason reason, TimeSpan now)
    {
        previous = null;
        foregroundSince = now;
        ResetThermal();
        return new(reason);
    }

    private void ResetThermal()
    {
        thermalSince = lastSample = null;
        thermal = false;
    }

    private void UpdateThermal(TimeSpan now, ThermalReading? reading)
    {
        if (reading is not { } sample || sample.At > now || now - sample.At >= Freshness ||
            sample is { Cpu: null, Gpu: null, Fan1: null, Fan2: null })
        {
            ResetThermal();
            return;
        }
        if (lastSample is { } observed && sample.At - observed >= Freshness) ResetThermal();
        if (lastSample == sample.At) return;
        lastSample = sample.At;
        bool high = sample.Cpu >= 80 || sample.Gpu >= 78 || sample.Fan1 >= 4500 || sample.Fan2 >= 4500;
        bool low = !high && (sample.Cpu is null or <= 70) && (sample.Gpu is null or <= 68) &&
            (sample.Fan1 is null or <= 3500) && (sample.Fan2 is null or <= 3500);
        if (!thermal)
        {
            thermalSince = high ? thermalSince ?? sample.At : null;
            if (sample.At - thermalSince >= ThermalEntry) { thermal = true; thermalStarted = now; }
        }
        else if (low && now - thermalStarted >= Hold) thermal = false;
    }
}
