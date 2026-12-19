# Windows compatibility snapshots and model qualification

Evidence matrix version 1. Take a new snapshot when changing the motherboard, BIOS, EC, display, keyboard, GPU driver, memory or storage.

| Model or revision | Evidence | Windows diagnostics | OEM actions |
|---|---|---|---|
| AORUS 5 SE / SE4, RX5MSE, FB0F, EC SMBIOS 3.11 | Exact reference hardware previously tested in the [compatibility history](compatibility.md). | Standard Windows and firmware inventory, dependent on local providers. | Only operations qualified independently in the current backend and service. |
| AORUS 5 SE / SE4, FB0E, later BIOS, absent SKU or different EC | Candidate model label. EC 0xFF and absent data remain unknown. | Same passive paths. | Operation-level qualification pending for each changed contract and revision. |
| AORUS 5 KE4 | Candidate from the exact model label. Family specifications give an RTX 3060 Laptop reference configuration. | Same passive paths, physical KE4 verification pending. | Unqualified, including WMI temperature and fan reads, fan/curve writes, charge limit, boost, keyboard lighting and firmware installation. |
| AORUS 5 XE4 | Candidate from the exact model label. Family specifications give an RTX 3070 Ti Laptop reference configuration. | Same passive paths, physical XE4 verification pending. | Same qualification remains pending independently of KE4 and SE4. |
| AORUS 15, G5, similar names or missing/conflicting identity | Unknown or outside the tested scope. | Same passive paths. | No SE4 capability inferred. |

Catalog reference for the model family and BIOS package names. [AORUS 5 Intel 12th Gen specifications](https://www.gigabyte.com/us/Laptop/AORUS-5--Intel-12th-Gen/sp) and [AORUS BIOS support](https://www.aorus.com/sg/laptops/AORUS-5--Intel-12th-Gen/support/bios).

## Collect and compare

1. Open **Compatibility → Collect snapshot**. Capture runs on demand under the signed-in user and works independently of the OpenGCC MSI.
2. Review the allowlisted JSON and choose **Save preview** to write it to a local file. Keep baseline and after-change files separately.
3. Choose **Open before** and **Open after** to compare saved files. A fresh capture can also serve as the after snapshot. A dash in the comparison indicates missing information. Changes in battery, memory usage and event counts may reflect workload or passage of time. A change in model, board label, SKU, BIOS, EC or DSDT fingerprint calls for rechecking the applicable hardware profile. A RAM-only inventory change leaves the report’s platform candidate unchanged.
4. For a post-repair check, review memory capacity and configured speed, disk size and bus, battery capacity when available, active panel code, GPU driver and event categories. Verify Fn keys, stock fan response, dock, touchpad and ports separately in a supervised session. A same-model component swap may be indistinguishable because the report omits serials.

The System event window covers seven days with up to 32 entries per category. A `bounded` status indicates at least one category reached the limit. `unavailable` can mean one category failed while others returned results. The comparison can place GPU driver and BIOS changes beside coarse event dates. A display timeout, storage reset, WHEA event or Kernel-Power 41 event alone cannot establish cause.

## Snapshot schema and offline replay

`OpenGCC.Compatibility/1` contains `schema`, `candidate`, `authorization` (`none`) an OEM refusal reason `oemReason` (`passive-report`) and the allowlisted `fields` object. Unavailable fields are `null`. Lists use semicolon-delimited sorted values. OEM effects, command invocations, installed software paths, active processes, network identifiers, user and computer names, serials, UUIDs, raw SMBIOS, raw EDID, table dumps and full messages are excluded. Export depends on manual preview and save. Imports are bounded to 128 KiB and re-apply the same allowlist. Legacy `OpenGCC.Diagnostics/3` reports contribute supported common fields such as model and BIOS. Handle original legacy files as private data.

| Fields | Source and interpretation |
|---|---|
| `manufacturer`, `model`, `sku`, `board`, `bios`, `cpu`, `ecCim` | Windows CIM inventory reduced to supported labels and shaped version fields. Unrecognized or missing identity fields stay `null`. |
| `ecSmbios`, `smbiosDimms` | Raw SMBIOS Type 0 and Type 17, parsed locally. EC values of 255 are unknown. DIMMs use `MiB/rated MT/s/configured MT/s`. A speed of zero is unavailable. Identical repeated tuples represent separate modules. |
| `cimDimms`, memory pressure fields | Windows PhysicalMemory and OS memory counters. `pagesInputPerSecond` is the Windows page-in counter. Slot names, application working sets, XMP and channel layout are outside this report. |
| `gpuPci`, `gpuDriver` | PCI vendor/device/SUBSYS and paired Windows driver version and date when available. Device instance suffixes are discarded. |
| `activePanel`, `currentBrightnessPercent` | Active monitor product code and Windows brightness where exactly one active brightness provider is visible. No raw EDID or graphics LUID. |
| `hid`, `cameraPnp`, `bluetoothPnp`, `audioCaptureEndpoints` | PnP IDs without instance suffixes, coarse PnP states, and a count of present audio capture endpoints. These fields cannot confirm hardware privacy toggles, keyboard wire format, a dock’s network quality or the active microphone. HID REV is a PnP revision and needs independent mapping to keyboard firmware. |
| `supply`, `batteryPercent`, `plan`, capacity fields | Windows system power status, known plan categories and Windows battery capacity when one active absolute-capacity provider is available. The custom plan GUID and names are excluded. |
| `disk` | Storage provider capacity in `MiB/hex bus type`. SMART detail is handled separately by OpenGCC. |
| `service`, `appVersion`, `windowsBuild` | Service presence/state and local version identifiers. SCM state alone does not establish IPC compatibility. |
| `restartPending`, `systemVolumeProtection` | Windows Update/CBS restart markers and CIM system-volume protection state where accessible. These are partial readiness indicators. Check WinRE and ESRT separately with documented Windows tools, and keep recovery keys outside diagnostics. |
| `dsdtSha256`, `acpiSsdtCount` | Fingerprint of the DSDT if returned by the Windows firmware provider and count of SSDT signatures exposed by that provider. An SSDT signature count cannot establish complete table coverage. |
| `events`, `eventCounts` | WHEA, display, storage and unexpected-restart categories by UTC day and event ID, plus category counts. |

From the repository root with a .NET 10-compatible SDK:

~~~powershell
dotnet run --project tests/InventoryReplay -- self-test
dotnet run --project tests/InventoryReplay -- replay .\after.json
dotnet run --project tests/InventoryReplay -- compare .\before.json .\after.json
~~~

Replay and comparison only parse supplied local files. They share the production parser and use no provider, IPC, elevation, network or device operations.

## Next qualification session

1. On a reference SE4 and each available KE4, XE4 or other SE4 revision, collect the Windows snapshot as a standard user. Where possible repeat after updating the one component under test. Record absence and permission errors separately. Keep raw research materials and logs locally.
2. Compare applicable board and catalog IDs, BIOS and EC branches, DSDT and individually obtained SSDTs, ACPI GUIDs, class/instance layout, method signatures and return widths using lawfully obtained matching package and firmware evidence. Establish side effects before any call. FB0E/FB0F packaging claims about EC F00B and a corresponding SMBIOS EC field are separate evidence. Identify precise keyboard transport and descriptor fields separately from package metadata.
3. Record an independent evidence level per operation. **0 Unknown** permits the Windows and passive paths. **1 Candidate** requires a static contract match and synthetic tests. **2 Read verified** requires an independently checked physical reading, beginning with one temperature sensor. **3 Action verified** requires verified preconditions, bounds, write, read-back and physical rollback on that revision. **4 Automation verified** also covers conflict, power change, restart and safe failure, with user opt-in.
4. Compare stock behavior and OpenGCC in separate controller sessions. KE4, XE4 and unverified SE4 revisions start at level 0 for OEM calls. Equal BIOS package names, PCI device family, shared WMI namespace or a plausible temperature cannot establish action compatibility.
