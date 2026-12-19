namespace OpenGCC;

internal enum BatterySupply { Unknown, Battery, External }

internal static class BatteryValues
{
    internal static uint? Capacity(uint raw) => raw == uint.MaxValue ? null : raw;
    internal static uint? Positive(uint raw) => raw is 0 or uint.MaxValue ? null : raw;
    internal static int? Rate(int raw) => raw == int.MinValue ? null : raw;
    internal static double? Percent(uint? value, uint? basis) =>
        value.HasValue && basis is > 0 ? 100d * value.Value / basis.Value : null;

    // Windows.System.Power.PowerSupplyStatus values: NotPresent, Inadequate, Adequate.
    internal static BatterySupply Supply(byte ac, int? supply, bool? packOnline) => (ac, supply, packOnline) switch
    {
        (0, 0, not true) => BatterySupply.Battery,
        (1, 1 or 2, not false) => BatterySupply.External,
        _ => BatterySupply.Unknown
    };
}

internal readonly record struct BatteryReading(double Seconds, BatterySupply Supply, string Generation,
    uint? Capacity, int? Rate, uint? Resolution, bool Relative, string? Workload);

internal readonly record struct BatteryDischarge(bool Strong, double Seconds, double Wh,
    double CapacityWatts, double? RateWatts);

internal readonly record struct BatteryRuntime(double Hours, double LowHours, double HighHours, int Samples);

internal sealed class BatteryTrend
{
    private const int IntervalSeconds = 5;
    private const int TransitionSeconds = 30;
    private const int WindowSeconds = 120;
    private const int ExtendedWindowSeconds = 240;
    private const int LongGapSeconds = 12;
    private readonly List<BatteryReading> samples = [];
    private double started;
    internal void Reset() => samples.Clear();

    internal void Add(BatteryReading sample)
    {
        if (sample.Supply == BatterySupply.Unknown || !sample.Capacity.HasValue || sample.Relative)
        {
            Reset();
            return;
        }

        if (samples.Count > 0)
        {
            var previous = samples[^1];
            double gap = sample.Seconds - previous.Seconds;
            if (sample.Supply != previous.Supply || sample.Generation != previous.Generation ||
                sample.Resolution != previous.Resolution || gap <= 0 || gap > LongGapSeconds)
                Reset();
            else if (gap < IntervalSeconds - 1)
                return;
        }

        if (samples.Count == 0) started = sample.Seconds;
        samples.Add(sample);
        while (sample.Seconds - samples[0].Seconds > 600) samples.RemoveAt(0);
    }

    private readonly record struct Window(BatteryReading[] Points, double Seconds, double Loss, int RateCount,
        int NegativeCount, double? RateWatts);

    private Window? Measure(double end, int length, string? comparableWorkload = null)
    {
        double start = end - length;
        if (start < started + TransitionSeconds) return null;
        var points = samples.Where(s => s.Seconds > start && s.Seconds <= end).ToArray();
        if (points.Length < length / IntervalSeconds * .8 ||
            points[0].Seconds > start + IntervalSeconds * 2 || points[^1].Seconds < end - IntervalSeconds ||
            (comparableWorkload is not null && points.Any(p => p.Workload != comparableWorkload)))
            return null;

        double elapsed = points[^1].Seconds - points[0].Seconds;
        if (elapsed < length * .8) return null;
        int valid = points.Count(p => p.Rate.HasValue);
        int negative = points.Count(p => p.Rate is < 0);
        double integral = 0, rateTime = 0;
        for (int i = 1; i < points.Length; i++)
        {
            if (points[i - 1].Rate is not int left || points[i].Rate is not int right) continue;
            double seconds = points[i].Seconds - points[i - 1].Seconds;
            integral -= (left + (double)right) / 2 * seconds;
            rateTime += seconds;
        }
        return new Window(points, elapsed, (double)points[0].Capacity!.Value - points[^1].Capacity!.Value,
            valid, negative, rateTime >= elapsed * .8 ? integral / rateTime / 1000 : null);
    }

    internal BatteryDischarge? Discharge()
    {
        if (samples.Count == 0 || samples[^1].Supply != BatterySupply.External ||
            samples[^1].Resolution is not > 0) return null;
        double end = samples[^1].Seconds;
        return Evaluate(WindowSeconds, strong: true) ?? Evaluate(ExtendedWindowSeconds, strong: false);

        BatteryDischarge? Evaluate(int seconds, bool strong)
        {
            if (Measure(end - seconds, seconds) is not { } first ||
                Measure(end, seconds) is not { } second) return null;
            foreach (var window in new[] { first, second })
            {
                if (window.Loss <= samples[^1].Resolution!.Value) return null;
                if (strong && (window.RateCount < window.Points.Length * .8 ||
                    window.NegativeCount * 2 <= window.RateCount)) return null;
                if (!strong && window.RateCount >= window.Points.Length * .8 &&
                    window.NegativeCount * 2 <= window.RateCount) return null;
            }
            if (!strong && first.RateCount >= first.Points.Length * .8 &&
                second.RateCount >= second.Points.Length * .8) return null;

            // Measure the full interval as well, including the boundary between the two evidence windows.
            if (Measure(end, seconds * 2) is not { } combined || combined.Loss <= samples[^1].Resolution!.Value)
                return null;
            return new BatteryDischarge(strong, combined.Seconds, combined.Loss / 1000,
                3.6 * combined.Loss / combined.Seconds, combined.RateWatts);
        }
    }

    internal BatteryRuntime? Runtime()
    {
        if (samples.Count == 0 || samples[^1].Supply != BatterySupply.Battery ||
            samples[^1].Workload is not { } workload || samples[^1].Capacity is not > 0 ||
            samples[^1].Resolution is not > 0 || samples[^1].Rate is not < 0 ||
            Measure(samples[^1].Seconds, WindowSeconds, workload) is not { } window ||
            window.Loss <= samples[^1].Resolution!.Value) return null;
        var rates = window.Points.Where(p => p.Rate is < 0).Select(p => -1d * p.Rate!.Value).Order().ToArray();
        if (rates.Length < window.Points.Length * .8) return null;
        double lower = Percentile(rates, .1), median = Percentile(rates, .5), upper = Percentile(rates, .9);
        if (upper > 1.6 * lower || Math.Abs(3600 * window.Loss / window.Seconds - median) > median * .5)
            return null;
        uint remaining = samples[^1].Capacity!.Value;
        return new BatteryRuntime(remaining / median, remaining / upper, remaining / lower, rates.Length);
    }

    internal (double EarlierWatts, double RecentWatts)? LowLoadDrain()
    {
        if (samples.Count == 0 || samples[^1].Supply != BatterySupply.Battery ||
            samples[^1].Resolution is not > 0 || samples[^1].Workload is not { } workload ||
            !workload.EndsWith("/0", StringComparison.Ordinal)) return null;
        double end = samples[^1].Seconds;
        if (Measure(end - WindowSeconds, WindowSeconds, workload) is not { } earlier ||
            Measure(end, WindowSeconds, workload) is not { } recent ||
            earlier.Loss <= samples[^1].Resolution!.Value || recent.Loss <= samples[^1].Resolution!.Value)
            return null;
        return (3.6 * earlier.Loss / earlier.Seconds, 3.6 * recent.Loss / recent.Seconds);
    }

    internal double? ChargingHours(uint? full, int targetPercent)
    {
        if (targetPercent is < 1 or > 100 || full is not > 0 || samples.Count == 0 ||
            samples[^1].Supply != BatterySupply.External || samples[^1].Rate is not > 0 ||
            samples[^1].Workload is not { } workload || samples[^1].Resolution is not > 0 ||
            Measure(samples[^1].Seconds, WindowSeconds, workload) is not { } window ||
            -window.Loss <= samples[^1].Resolution!.Value ||
            window.Points.Count(p => p.Rate is > 0) < window.Points.Length * .8) return null;
        double gainPerHour = -3600 * window.Loss / window.Seconds;
        double needed = full.Value * targetPercent / 100d - samples[^1].Capacity!.Value;
        return Math.Max(0, needed / gainPerHour);
    }

    private static double Percentile(double[] sorted, double fraction)
    {
        double position = (sorted.Length - 1) * fraction;
        int lower = (int)position;
        return sorted[lower] + (sorted[(int)Math.Ceiling(position)] - sorted[lower]) * (position - lower);
    }
}
