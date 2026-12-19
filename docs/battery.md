# Battery and power diagnostics

Open **Battery** in OpenGCC to inspect the Windows power source, per-pack readings and recent capacity history. The page uses ordinary Windows read access and works independently of OpenGCCHardware. A firmware limit appears only when the service has supplied a confirmed value.

## Readings

SetupAPI enumerates present system battery interfaces. The app opens each interface for read access and queries the tag, capacity, reporting granularity, cycles, physical identifier and current status. Data queried across a tag change is discarded. The next read queries the current tag. Pack identity for history comes from BatteryUniqueID, which Windows provides for distinguishing physical batteries. A pack without an available identifier has live readings and no persistent history. Enable **Keep local capacity history** to record readings. **Delete capacity history** stops recording and removes the local file. The local history stores a digest of the identifier along with recent full-capacity measurements and dates. The UI shows the last five. It keeps up to 64 per battery and up to 32 batteries under the current user's LocalAppData/OpenGCC. [Microsoft Battery Class documentation](https://learn.microsoft.com/windows/win32/power/battery-information)

Charge is remaining capacity divided by full capacity. Health is full capacity divided by design capacity. The app displays reported values even when estimated health exceeds 100%. Calibration can raise that estimate, and estimated wear has a floor of zero. Unknown capacities and rates are omitted before any arithmetic. Relative readings remain in relative units and support ratios only. [Microsoft BATTERY_INFORMATION](https://learn.microsoft.com/windows/win32/power/battery-information-str) · [Microsoft BATTERY_STATUS](https://learn.microsoft.com/windows/win32/power/battery-status-str)

Windows AC status and its power-supply classification must agree before the app classifies the source. The battery's online indicator and signed flow are shown separately. Windows may classify the supply as inadequate when a plugged-in machine is discharging. Source type, negotiated power and dock identity are unknown until a qualified provider is available. The page makes no cooling or Turbo selection. [Microsoft GetSystemPowerStatus](https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-getsystempowerstatus) · [Microsoft PowerSupplyStatus](https://learn.microsoft.com/uwp/api/windows.system.power.powersupplystatus?view=winrt-26100)

## Observe trends

Enable the trend switch to sample while the Battery page is visible. Opening the page, refreshing, or receiving Windows charge and supply events also triggers a snapshot. The observer stops when the page is hidden. Samples are discarded when the pack set or tag changes, the source is unknown, timestamps jump or a sleep or sampling gap interrupts the interval. Use Refresh to recover a missing snapshot.

- A strong external-power discharge observation needs two separate 120-second windows after a 30-second transition exclusion. Each needs 80% sample coverage, a loss above the driver's reporting granularity, and a negative majority among valid rate samples. Each strong window also needs at least 80% rate availability. Sparse rate can yield a limited-confidence observation after two longer 240-second windows. Coverage and capacity checks still apply. The UI reports duration, loss, average watts from capacity change and average watts from signed rate when rate coverage supports integration. Recharge and zero-rate samples retain their signs during integration. The result describes observed battery flow under the displayed load and plan.
- A single-pack runtime estimate uses remaining energy, median measured discharge and the 10th to 90th percentiles over a comparable 120-second window. Windows power plan and CPU utilization band identify comparable intervals. High rate dispersion, inconsistent capacity change, a load shift or AC removes the estimate. The target time is interpreted as the next local occurrence.
- For a charging battery, a projected start time uses actual capacity gain over a comparable 120-second window. The forecast assumes continued charge at similar conditions with the computer awake. Charge-limit overrides, automatic scheduling, and wake timers are outside this page.
- The two-window low-load comparison uses capacity change under the same plan with CPU utilization below 15%. Screen, disk and GPU activity may also contribute to battery drain. Use the Windows sleep and battery diagnostics to inspect periods that the live observer excludes.

## Windows reports

Use **Available sleep states** for the active Windows sleep model. **Battery report** and **Modern Standby report** create local HTML reports in LocalAppData/OpenGCC/PowerReports. **Last wake** and **Sleep blockers** show Windows command output on the page. Availability depends on Windows, sleep model and privileges. No wake settings are modified. [Microsoft powercfg reference](https://learn.microsoft.com/windows-hardware/design/device-experiences/powercfg-command-line-options)

## Verification

Run the deterministic checks with .NET 10.

    dotnet run --project tests/BatteryAnalysis/BatteryAnalysis.csproj --artifacts-path target/battery-analysis-tests

The executable uses synthetic readings and the production analysis source. It covers sentinels, relative units, ambiguous power, charge-limit idle, weak source scenarios, signed integration, missing or noisy readings, tag changes, independent second batteries, gaps, runtime withdrawal, low-load comparison and charge projection. Battery Class permissions, reporting granularity, notification delivery and measured behavior on the three notebook variants require separate on-device verification.
