using OpenGCC;

int checks = 0;
void Check(bool condition, string description)
{
    if (!condition) throw new InvalidOperationException(description);
    checks++;
}

BatteryReading Reading(int time, uint capacity, int? rate = -6000,
    BatterySupply source = BatterySupply.External, string generation = "A/1/serial",
    uint? resolution = 10, bool relative = false, string? workload = "balanced/0") =>
    new(time, source, generation, capacity, rate, resolution, relative, workload);

BatteryTrend Series(int duration, Func<int, BatteryReading> sample, Func<int, bool>? exclude = null)
{
    var trend = new BatteryTrend();
    for (int time = 0; time <= duration; time += 5)
    {
        if (exclude?.Invoke(time) != true) trend.Add(sample(time));
    }
    return trend;
}

Check(BatteryValues.Capacity(0) == 0, "A remaining capacity of zero is meaningful");
Check(BatteryValues.Capacity(uint.MaxValue) is null && BatteryValues.Positive(0) is null, "Unknown capacities");
Check(BatteryValues.Rate(int.MinValue) is null && BatteryValues.Rate(0) == 0, "Unknown and zero flow are distinct");
Check(BatteryValues.Percent(800, 1000) == 80 && BatteryValues.Percent(1000, 800) == 125, "Separate charge and health ratios");
Check(BatteryValues.Percent(100, 0) is null && BatteryValues.Percent(null, 100) is null, "Missing ratios");
Check(BatteryValues.Supply(0, 0, null) == BatterySupply.Battery, "Corroborated battery source");
Check(BatteryValues.Supply(1, 1, null) == BatterySupply.External, "Inadequate supply still supplies external power");
Check(BatteryValues.Supply(1, 2, true) == BatterySupply.External, "Corroborated external source");
Check(BatteryValues.Supply(0, 0, true) == BatterySupply.Unknown &&
      BatteryValues.Supply(0, 2, null) == BatterySupply.Unknown &&
      BatteryValues.Supply(1, null, null) == BatterySupply.Unknown &&
      BatteryValues.Supply(255, 2, null) == BatterySupply.Unknown, "Unknown or contradictory sources");

var strong = Series(270, time => Reading(time, 50_000 - (uint)(time * 5 / 3)));
var discharge = strong.Discharge();
Check(discharge is { Strong: true }, "Two non-overlapping windows after the power transition");
Check(discharge is { } d && Math.Abs(d.CapacityWatts - 6) < .05 &&
      Math.Abs(d.Wh - .392) < .01 && d.RateWatts == 6, "200 mWh in 120 seconds is about six watts");
Check(Series(265, time => Reading(time, 50_000 - (uint)(time * 5 / 3))).Discharge() is null,
    "The exclusion interval must finish before the first window");
Check(Series(330, time => Reading(time, 50_000, 0)).Discharge() is null, "Zero flow at a charge limit");
Check(Series(330, time => Reading(time, 50_000 - (uint)(time / 30), -500)).Discharge() is null,
    "Changes below reported resolution are inconclusive");
Check(Series(330, time => Reading(time, 50_000 - (uint)time, resolution: null)).Discharge() is null,
    "Unknown gauge resolution is not invented");
Check(Series(330, time => Reading(time, 50_000 - (uint)time, relative: true)).Discharge() is null,
    "Relative readings cannot become Wh or W");
Check(Series(330, time => Reading(time, 50_000 - (uint)time, 0)).Discharge() is null,
    "Known zero Rate contradicts the discharge classification");
Check(Series(525, time => Reading(time, 50_000 - (uint)time, null)).Discharge() is { Strong: false, RateWatts: null },
    "Two longer windows with missing Rate produce limited confidence");
Check(Series(505, time => Reading(time, 50_000 - (uint)time, null)).Discharge() is null,
    "A limited-confidence result still requires both extended windows");
Check(Series(525, time => Reading(time, 50_000 - (uint)time, time < 300 ? null : 0)).Discharge() is null,
    "An extended window with nonnegative Rate contradicts limited confidence");
Check(Series(270, time => Reading(time, 50_000 - (uint)time), time => time % 15 == 0).Discharge() is null,
    "Sparse samples fail the 80 percent coverage requirement");
Check(Series(270, time => Reading(time, 50_000 - (uint)time + (time > 150 ? 350u : 0u))).Discharge() is null,
    "A recharge at the window boundary prevents a net loss classification");
var variable = Series(290, time => Reading(time, 50_000 - (uint)time, time % 35 == 0 ? 3000 : time % 30 == 0 ? 0 : -6000));
Check(variable.Discharge() is { Strong: true, RateWatts: > 0 and < 5 },
    "Recharge and zero periods are included in signed integration");

strong.Add(Reading(275, 49_542, generation: "A/2/serial"));
Check(strong.Discharge() is null, "A tag refresh invalidates trend continuity without asserting replacement");
var second = Series(270, time => Reading(time, 15_000, 0, generation: "B/1/other"));
Check(second.Discharge() is null, "An independent second battery does not inherit the first pack's evidence");
strong = Series(270, time => Reading(time, 50_000 - (uint)(time * 5 / 3)));
strong.Add(Reading(345, 49_422));
Check(strong.Discharge() is null, "Sleep and long gaps break continuity");
strong = Series(270, time => Reading(time, 50_000 - (uint)(time * 5 / 3)));
strong.Add(Reading(275, 49_542, source: BatterySupply.Unknown));
Check(strong.Discharge() is null, "Unknown source invalidates the observation");
strong = Series(270, time => Reading(time, 50_000 - (uint)(time * 5 / 3)));
strong.Add(Reading(260, 49_542));
Check(strong.Discharge() is null, "Nonmonotonic input invalidates the observation");

var runtime = Series(160, time => Reading(time, 30_000 - (uint)(time * 5 / 3), -6000, BatterySupply.Battery));
Check(runtime.Runtime() is { } prediction && prediction.Hours is > 4.9 and < 5 &&
      prediction.Samples >= 19, "Runtime uses remaining energy under comparable current load");
runtime.Add(Reading(165, 29_725, -6000, BatterySupply.Battery, workload: "performance/3"));
Check(runtime.Runtime() is null, "Withdraw a prediction when the workload or power plan changes");
runtime = Series(160, time => Reading(time, 30_000 - (uint)(time * 5 / 3), -6000, BatterySupply.Battery));
runtime.Add(Reading(165, 29_725));
Check(runtime.Runtime() is null, "Withdraw a prediction on AC");

var idle = Series(270, time => Reading(time, 32_000 - (uint)(time < 150 ? time : 150 + (time - 150) * 2),
    -6000, BatterySupply.Battery));
Check(idle.LowLoadDrain() is { } idleDrain && Math.Abs(idleDrain.EarlierWatts - 3.6) < .02 &&
    Math.Abs(idleDrain.RecentWatts - 7.2) < .02, "Comparable low-load intervals use actual capacity loss");
idle.Add(Reading(275, 31_600, -6000, BatterySupply.Battery, workload: "performance/0"));
Check(idle.LowLoadDrain() is null, "A new plan invalidates the interval comparison");

var charging = Series(160, time => Reading(time, 30_000 + (uint)(time * 5 / 3), 6000));
Check(charging.ChargingHours(50_000, 80) is > 1.6 and < 1.7, "Estimate charge target from observed gain");
Check(charging.ChargingHours(50_000, 50) == 0, "Target already reached");
Check(charging.ChargingHours(50_000, 101) is null, "Reject invalid charge target");
charging.Add(Reading(165, 30_275, 0));
Check(charging.ChargingHours(50_000, 80) is null, "A stopped charge withdraws the estimate");
Console.WriteLine($"Passed {checks} battery analysis checks.");
