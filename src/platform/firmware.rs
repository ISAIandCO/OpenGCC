use serde::Deserialize;
use std::io;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::System::{
    Variant::VARIANT,
    Wmi::{CIM_UINT8, CIM_UINT16, IWbemQualifierSet},
};
use windows::core::HSTRING;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_NO_MORE_FILES, FILETIME, HWND, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::GetSystemTimes;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;
use wmi::{IWbemClassWrapper, Variant, WMIConnection};

use super::devices::{self, Disk};
use super::recovery::{self, State};
use super::{WM_WORK, lighting, power, settings};
use crate::model::{
    Curve, FanPoint, FirmwareProfile, MAX_DUTY, POINTS, curve_len, valid_curve_edit,
};

const COOLING_METHODS: &[&str] = &[
    "SetFixedFanStatus",
    "SetStepFanStatus",
    "SetAutoFanStatus",
    "SetNvThermalTarget",
];

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize)]
#[serde(rename = "Win32_ComputerSystem", rename_all = "PascalCase")]
struct Machine {
    manufacturer: String,
    model: String,
    #[serde(default, rename = "SystemSKUNumber")]
    sku: Option<String>,
}

#[derive(Deserialize)]
struct VideoController {
    #[serde(rename = "PNPDeviceID")]
    device_id: Option<String>,
}
#[derive(Deserialize)]
struct Bios {
    #[serde(rename = "SMBIOSBIOSVersion")]
    version: String,
    #[serde(rename = "EmbeddedControllerMajorVersion")]
    major: Option<u16>,
    #[serde(rename = "EmbeddedControllerMinorVersion")]
    minor: Option<u16>,
}

#[derive(Deserialize)]
struct Board {
    #[serde(rename = "Product")]
    product: String,
    #[serde(rename = "Manufacturer")]
    manufacturer: String,
}

#[derive(Deserialize)]
struct Processor {
    #[serde(rename = "Name")]
    name: String,
}

struct Identity {
    machine: Machine,
    bios: String,
    qualified_board: bool,
    cpu: String,
    nvidia: bool,
}

impl Identity {
    fn profile(&self) -> Option<FirmwareProfile> {
        if !self.qualified_board {
            return None;
        }
        FirmwareProfile::detect(
            &self.machine.manufacturer,
            &self.machine.model,
            self.machine.sku.as_deref().unwrap_or_default(),
            &self.bios,
            &self.cpu,
        )
    }
}

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub struct FirmwareCapabilities {
    pub cooling: bool,
    pub maximum: bool,
    pub rpm1: bool,
    pub rpm2: bool,
    pub curve_read: bool,
    pub curve: bool,
    #[serde(default)]
    pub curve_write: bool,
    pub charge: bool,
    pub boost: bool,
    pub panel_off: bool,
}

struct Binding {
    class: IWbemClassWrapper,
    path: String,
}

fn qualifier(set: IWbemQualifierSet, name: &str) -> Result<Variant> {
    let mut value = VARIANT::default();
    unsafe {
        set.Get(&HSTRING::from(name), 0, &mut value, std::ptr::null_mut())?;
    }
    Ok(Variant::from_variant(&value)?)
}

fn check_fields(signature: Option<&IWbemClassWrapper>, expected: &[(&str, i32)]) -> Result<()> {
    let fields = signature
        .map(IWbemClassWrapper::list_properties)
        .transpose()?
        .unwrap_or_default();
    if fields.len() != expected.len() {
        return Err(io::Error::other("Unexpected ACPI field count").into());
    }
    for (name, width) in expected {
        let mut ty = 0;
        let mut value = VARIANT::default();
        let sig = signature.ok_or_else(|| io::Error::other("Missing ACPI signature"))?;
        unsafe {
            sig.inner
                .Get(&HSTRING::from(*name), 0, &mut value, Some(&mut ty), None)?;
        }
        if ty != *width {
            return Err(io::Error::other(format!("Unexpected ACPI type for {name}")).into());
        }
    }
    Ok(())
}

impl Binding {
    fn validate(&self, name: &str) -> Result<()> {
        let (input, output) = self.class.get_method_in_out(name)?;
        let q = unsafe {
            self.class
                .inner
                .GetMethodQualifierSet(&HSTRING::from(name))?
        };
        let method = number(qualifier(q, "WmiMethodId")?)?;
        let (id, wide) = match name {
            "GetCPUFanDuty" => (70, false),
            "GetGPUFanDuty" | "SetGPUFanDuty" => (71, false),
            "GetNvThermalTarget" | "SetNvThermalTarget" => (87, false),
            "GetChargePolicy" | "SetChargePolicy" => (100, true),
            "GetChargeStop" | "SetChargeStop" => (101, true),
            "GetStepFanStatus" | "SetStepFanStatus" => (103, true),
            "GetFanIndexValue" | "SetFanIndexValue" => (104, false),
            "GetFixedFanStatus" | "SetFixedFanStatus" => (106, true),
            "GetFixedFanSpeed" | "SetFixedFanSpeed" => (107, true),
            "GetAutoFanStatus" | "SetAutoFanStatus" => (113, false),
            "SetBrightnessOff" => (196, false),
            "getCpuTemp" => (225, true),
            "getGpuTemp1" => (226, true),
            "getRpm1" => (228, true),
            "getRpm2" => (229, true),
            "GetDynamicBoostStatus" | "SetDynamicBoostStatus" => (231, false),
            _ => return Err(io::Error::other("Unknown ACPI operation").into()),
        };
        if id != method {
            return Err(io::Error::other(format!("Unexpected method ID for {name}")).into());
        }
        let byte = CIM_UINT8.0;
        if name == "SetFanIndexValue" {
            check_fields(
                input.as_ref(),
                &[("Index", byte), ("Temperture", byte), ("Value", byte)],
            )?;
            check_fields(output.as_ref(), &[])
        } else if name.starts_with("Set") {
            check_fields(input.as_ref(), &[("Data", byte)])?;
            if matches!(id, 87 | 231) {
                check_fields(output.as_ref(), &[])
            } else {
                check_fields(output.as_ref(), &[("DataOut", byte)])
            }
        } else if id == 104 {
            check_fields(input.as_ref(), &[("Index", byte)])?;
            check_fields(output.as_ref(), &[("Temperture", byte), ("Value", byte)])
        } else {
            check_fields(input.as_ref(), &[])?;
            check_fields(
                output.as_ref(),
                &[("Data", if wide { CIM_UINT16.0 } else { byte })],
            )
        }
    }

    fn new(wmi: &WMIConnection, class: &str) -> Result<Self> {
        let schema = wmi.get_object(class)?;
        let expected = match class {
            "OpenGCC_SE4_Get" => "{ABBC0F6F-8EA1-11D1-00A0-C90629100000}",
            "OpenGCC_SE4_Set" => "{ABBC0F75-8EA1-11D1-00A0-C90629100000}",
            _ => return Err(io::Error::other("Unrecognized WMI class").into()),
        };
        if !matches!(qualifier(unsafe{schema.inner.GetQualifierSet()?},"Guid")?,Variant::String(v) if v.eq_ignore_ascii_case(expected))
        {
            return Err(io::Error::other("Unexpected ACPI class GUID").into());
        }
        let objects = wmi
            .exec_query(format!("SELECT * FROM {class} WHERE Active = TRUE"))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let [object] = objects.as_slice() else {
            return Err(
                io::Error::other(format!("{class}: expected one active ACPI instance")).into(),
            );
        };
        Ok(Self {
            class: schema,
            path: object.path()?,
        })
    }

    fn call(
        &self,
        wmi: &WMIConnection,
        name: &str,
        args: &[(&str, Variant)],
    ) -> Result<Option<IWbemClassWrapper>> {
        self.validate(name)?;
        let parameters = self.class.get_method(name)?;
        if parameters.is_none() && !args.is_empty() {
            return Err(io::Error::other(format!("{name}: missing ACPI input signature")).into());
        }
        let input = parameters
            .map(|method| {
                let input = method.spawn_instance()?;
                for (key, value) in args {
                    input.put_property(key, value.clone())?;
                }
                Ok::<_, wmi::WMIError>(input)
            })
            .transpose()?;
        Ok(wmi.exec_method(&self.path, name, input.as_ref())?)
    }

    fn needs(&self, methods: &[&str]) -> Result<()> {
        for name in methods {
            self.validate(name)?;
        }
        Ok(())
    }
}

fn number(value: Variant) -> Result<u16> {
    match value {
        Variant::UI1(v) => Ok(v.into()),
        Variant::UI2(v) => Ok(v),
        Variant::UI4(v) => Ok(v.try_into()?),
        Variant::I4(v) => Ok(v.try_into()?),
        _ => Err(io::Error::other("Unexpected ACPI output type").into()),
    }
}

fn read_property(output: Option<IWbemClassWrapper>, name: &str) -> Result<u16> {
    number(
        output
            .ok_or_else(|| io::Error::other("ACPI method returned no value"))?
            .get_property(name)?,
    )
}

fn decode_boost(disabled_flag: u16) -> Result<bool> {
    // The FB0F setter takes an enable flag, while the getter returns NPCF.DBAC.
    match disabled_flag {
        0 => Ok(true),
        1 => Ok(false),
        _ => Err(io::Error::other("Unexpected Dynamic Boost status").into()),
    }
}

fn compiler_path(pid: u32) -> bool {
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return false;
    }
    let mut path = [0u16; 1024];
    let mut n = path.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut n) };
    unsafe { CloseHandle(process) };
    if ok == 0 {
        return false;
    }
    let path = String::from_utf16_lossy(&path[..n as usize]).to_ascii_lowercase();
    [
        r"\mingw64\bin\gcc.exe",
        r"\mingw32\bin\gcc.exe",
        r"\ucrt64\bin\gcc.exe",
        r"\msys64\usr\bin\gcc.exe",
    ]
    .iter()
    .any(|suffix| path.ends_with(suffix))
}

pub fn conflict() -> io::Result<Option<String>> {
    if !settings::hardware_session() && super::hardware_helper::legacy_controller_active()? {
        return Ok(Some("OpenGCC.Backend.exe".into()));
    }
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of_val(&entry) as u32;
    let mut valid = unsafe { Process32FirstW(snapshot, &mut entry) };
    let result = loop {
        if valid == 0 {
            let error = io::Error::last_os_error();
            break if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        let len = entry
            .szExeFile
            .iter()
            .position(|&n| n == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_ascii_lowercase();
        if name == "gcc.exe" && compiler_path(entry.th32ProcessID) {
            valid = unsafe { Process32NextW(snapshot, &mut entry) };
            continue;
        }
        if matches!(
            name.as_str(),
            "controlcenter.exe"
                | "controlcenter4.exe"
                | "gcc.exe"
                | "gservice.exe"
                | "gigabytecontrolcenter.exe"
                | "osdwindow.exe"
                | "gbtservice.exe"
                | "ai power gear.exe"
                | "aipowergearservice.exe"
                | "fancontrol.exe"
                | "aeroctl.exe"
                | "aerocontrol.exe"
                | "nbfc.exe"
                | "nbfcservice.exe"
                | "notebookfancontrol.exe"
        ) {
            break Ok(Some(name));
        }
        valid = unsafe { Process32NextW(snapshot, &mut entry) };
    };
    unsafe { CloseHandle(snapshot) };
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Mode {
    Normal,
    Gaming,
    Eco,
    Maximum,
    Curve,
    Fixed,
    Other,
}

impl Mode {
    const SAVED_MODES: [Self; 5] = [
        Self::Normal,
        Self::Gaming,
        Self::Eco,
        Self::Maximum,
        Self::Curve,
    ];

    fn saved() -> Option<Self> {
        Self::SAVED_MODES
            .get(settings::read_num("FanMode")? as usize)
            .copied()
    }

    fn save(self) -> io::Result<()> {
        let value = Self::SAVED_MODES
            .iter()
            .position(|&mode| mode == self)
            .ok_or_else(|| io::Error::other("Unsupported cooling mode"))?;
        settings::write_num("FanMode", value as u32)
    }

    fn next_for_hotkey(self) -> Self {
        match self {
            Self::Normal => Self::Maximum,
            Self::Maximum | Self::Fixed | Self::Curve => Self::Gaming,
            Self::Gaming => Self::Eco,
            Self::Eco | Self::Other => Self::Normal,
        }
    }
}

const CURVE_BLOCKED: &str = "Missing or invalid saved curve. Read the firmware table. / Нет допустимой сохранённой кривой. Считайте таблицу из прошивки.";

fn resumable_curve(table: &Curve) -> bool {
    crate::model::can_activate_curve(table)
}

// A failed write is ambiguous. Only undo values that this transaction could have set.
fn check_rollback(live: &Curve, before: &Curve, draft: &Curve) -> Result<()> {
    if !valid_curve_edit(before, draft)
        || live
            .iter()
            .enumerate()
            .any(|(i, p)| *p != before[i] && *p != draft[i])
    {
        return Err(io::Error::other(
            "External EC table change. Recovery blocked / Таблица изменена извне, откат остановлен",
        )
        .into());
    }
    Ok(())
}

fn write_changed_slots(
    before: &Curve,
    after: &Curve,
    mut read: impl FnMut(usize) -> Result<FanPoint>,
    mut write: impl FnMut(usize, FanPoint) -> Result<()>,
) -> Result<()> {
    for (i, (&old, &new)) in before.iter().zip(after).enumerate() {
        if old == new {
            continue;
        }
        if read(i)? != old {
            return Err(io::Error::other(format!("EC slot {} changed before write", i + 1)).into());
        }
        write(i, new)?;
        // FB0F delays indexed reads. Poll for confirmation without repeating the Set.
        let deadline = Instant::now() + Duration::from_millis(900);
        loop {
            let observed = read(i)?;
            if observed == new {
                break;
            }
            if observed != old || Instant::now() >= deadline {
                return Err(io::Error::other(format!("EC slot {} not confirmed", i + 1)).into());
            }
            thread::sleep(Duration::from_millis(35));
        }
    }
    for (i, &expected) in after.iter().enumerate() {
        if read(i)? != expected {
            return Err(io::Error::other(format!("EC table mismatch at slot {}", i + 1)).into());
        }
    }
    Ok(())
}

fn check_saved_curve(expected: &Curve, read: impl FnOnce() -> Result<Curve>) -> Result<()> {
    if !resumable_curve(expected) {
        return Err(io::Error::other(CURVE_BLOCKED).into());
    }
    let actual = read()?;
    if &actual != expected {
        let changed = actual
            .iter()
            .zip(expected)
            .enumerate()
            .filter_map(|(i, (a, b))| (a != b).then_some(i + 1))
            .collect::<Vec<_>>();
        return Err(io::Error::other(format!("Curve not restored. Changed EC slots / Кривая не восстановлена. Изменились слоты EC: {changed:?}")).into());
    }
    Ok(())
}

fn curve_heat(t: &Telemetry) -> bool {
    t.cpu.is_some_and(|v| v >= 90) || t.gpu.is_some_and(|v| v >= 85)
}

// On FB0F RPM2 can read zero even with the GPU fan driven. Keep this
// exception local to fan control. Never infer RPM or grant a power increase.
fn unconfirmed_second_fan(t: &Telemetry) -> bool {
    matches!(
        (t.rpm1, t.rpm2, t.duty2),
        (Some(1..=10000), Some(0), Some(1..=100))
    )
}

fn maximum_feedback(t: &Telemetry) -> bool {
    t.duty1 == Some(100)
        && t.duty2 == Some(100)
        && (both_running(t.rpm1, t.rpm2) == Some(true) || unconfirmed_second_fan(t))
}

fn sensor_fault(t: &Telemetry) -> Option<&'static str> {
    match (t.cpu, t.gpu, t.rpm1, t.rpm2) {
        (None | Some(0), _, _, _) => Some("CPU sensor unavailable / Нет температуры CPU"),
        (_, None | Some(0), _, _) => Some("GPU sensor unavailable / Нет температуры GPU"),
        (_, _, None | Some(10001..), _) => Some("RPM 1 unavailable / Нет данных тахометра 1"),
        (_, _, _, None | Some(10001..)) => Some("RPM 2 unavailable / Нет данных тахометра 2"),
        (Some(65..), _, Some(0), _) => Some("Fan 1 stopped / Вентилятор 1 не вращается"),
        (_, Some(65..), _, Some(0)) if !unconfirmed_second_fan(t) => {
            Some("Fan 2 rotation unconfirmed / Вращение вентилятора 2 не подтверждено")
        }
        _ => None,
    }
}

// Activating an untested draft while hot is still disallowed. Running a
// previously confirmed curve uses the separate thermal guard below.
fn curve_feedback(t: &Telemetry) -> bool {
    !curve_heat(t) && sensor_fault(t).is_none()
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum CurveAction {
    Hold,
    Force,
    Release,
}

fn curve_action(t: &Telemetry, forced: bool) -> std::result::Result<CurveAction, &'static str> {
    let expected = if forced { Mode::Maximum } else { Mode::Curve };
    match t.mode {
        Some(mode) if mode == expected => (),
        None => return Err("Mode unavailable / Режим не прочитан"),
        _ => return Err("Mode changed / Режим изменился"),
    }
    let full = t.duty1 == Some(100) && t.duty2 == Some(100);
    if !forced && curve_heat(t) && !full {
        // A missing value alone is not evidence that PWM is below maximum.
        if !matches!(t.duty1, Some(0..=99)) && !matches!(t.duty2, Some(0..=99)) {
            return Err("Missing PWM feedback / Нет данных ШИМ");
        }
        // A fan may be starting from a zero-duty point. Verify both after the write.
        return Ok(CurveAction::Force);
    }
    if let Some(reason) = sensor_fault(t) {
        return Err(reason);
    }
    if forced {
        if !maximum_feedback(t) {
            return Err(
                "Insufficient fan feedback at full duty / Недостаточно данных при максимальном ШИМ",
            );
        }
        // Five-degree hysteresis on both independent channels.
        if matches!((t.cpu, t.gpu), (Some(1..=85), Some(1..=80))) {
            return Ok(CurveAction::Release);
        }
    }
    Ok(CurveAction::Hold)
}

// A fresh sample is required because a full indexed read on FB0F takes seconds.
fn confirm_release(
    table: &Curve,
    read_table: impl FnOnce() -> Result<Curve>,
    poll: impl FnOnce() -> io::Result<CurveAction>,
) -> Result<bool> {
    check_saved_curve(table, read_table)?;
    Ok(poll()? == CurveAction::Release)
}

fn monitor_curve(
    forced: bool,
    mut read: impl FnMut(Duration) -> Telemetry,
) -> std::result::Result<CurveAction, String> {
    const DELAYS: [u64; 3] = [0, 150, 350];
    for (index, delay_ms) in DELAYS.into_iter().enumerate() {
        let t = read(Duration::from_millis(delay_ms));
        let reason = match curve_action(&t, forced) {
            Ok(action) => return Ok(action),
            Err(reason) => reason,
        };
        if index + 1 == DELAYS.len() {
            let value = |v: Option<u16>| v.map_or_else(|| "—".into(), |n| n.to_string());
            let mode = t.mode.map_or_else(|| "—".into(), |m| format!("{m:?}"));
            return Err(format!(
                "{reason}. CPU {} °C, GPU {} °C, RPM 1/2 {}/{}, PWM {}/{}%, {mode} (×{}).",
                value(t.cpu),
                value(t.gpu),
                value(t.rpm1),
                value(t.rpm2),
                value(t.duty1),
                value(t.duty2),
                index + 1
            ));
        }
    }
    unreachable!()
}

enum FanRequest {
    Select(Mode),
    Resume(Curve),
    EditCurve { baseline: Curve, draft: Curve },
    Cycle(Option<Curve>),
}

impl FanRequest {
    fn resolve(
        self,
        current: Mode,
        maximum: bool,
        read_curve: impl FnOnce() -> Result<Curve>,
    ) -> Result<Mode> {
        match self {
            Self::Select(Mode::Curve | Mode::Fixed | Mode::Other) => {
                Err(io::Error::other(CURVE_BLOCKED).into())
            }
            Self::Select(Mode::Maximum) if !maximum => {
                Err(io::Error::other("Missing Maximum method or independent fan feedback").into())
            }
            Self::Select(mode) => Ok(mode),
            Self::Resume(expected) => {
                check_saved_curve(&expected, read_curve)?;
                Ok(Mode::Curve)
            }
            Self::Cycle(Some(expected)) if matches!(current, Mode::Maximum | Mode::Fixed) => {
                if check_saved_curve(&expected, read_curve).is_ok() {
                    Ok(Mode::Curve)
                } else {
                    Ok(current.next_for_hotkey())
                }
            }
            Self::Cycle(_) if current == Mode::Normal && !maximum => Ok(Mode::Gaming),
            Self::Cycle(_) => Ok(current.next_for_hotkey()),
            Self::EditCurve { baseline, draft } => {
                if !valid_curve_edit(&baseline, &draft) || !resumable_curve(&draft) {
                    return Err(io::Error::other("Invalid draft format").into());
                }
                // Compare all 30 bytes, including terminal slots not drawn in the editor.
                let live = read_curve()?;
                let changed = baseline
                    .iter()
                    .zip(live)
                    .enumerate()
                    .filter_map(|(i, (a, b))| (*a != b).then_some(i + 1))
                    .collect::<Vec<_>>();
                if !changed.is_empty() {
                    return Err(io::Error::other(format!(
                        "Stale curve. Refresh changed slots {changed:?}"
                    ))
                    .into());
                }
                Ok(Mode::Curve)
            }
        }
    }
}

fn update_charge(
    percent: u8,
    read: impl Fn() -> Result<(u8, u8)>,
    write: impl Fn(&str, u8) -> Result<()>,
    authorize: impl Fn() -> Result<()>,
) -> Result<()> {
    let (old_policy, old_limit) = read()?;
    if charge_pair(old_policy.into(), old_limit.into()).is_none() {
        return Err(io::Error::other("Unrecognized battery charge configuration").into());
    }
    let policy = if percent == 100 { 0 } else { 4 };
    if (old_policy, old_limit) == (policy, percent) {
        return Ok(());
    }
    let result = (|| {
        write("SetChargePolicy", policy)?;
        write("SetChargeStop", percent)?;
        if read()? != (policy, percent) {
            return Err(io::Error::other("Firmware did not confirm the charge limit").into());
        }
        Ok(())
    })();
    if let Err(failure) = result {
        let observed = read().map_err(|_| {
            io::Error::other("Charge outcome unknown. Read both charge fields before retrying.")
        })?;
        if !matches!(observed,(p,l) if (p==old_policy || p==policy) && (l==old_limit || l==percent))
        {
            return Err(io::Error::other(
                "Charge settings changed externally. Verify the policy and limit.",
            )
            .into());
        }
        authorize()?;
        if observed.0 != old_policy {
            write("SetChargePolicy", old_policy)?;
        }
        if observed.1 != old_limit {
            write("SetChargeStop", old_limit)?;
        }
        if read().ok() != Some((old_policy, old_limit)) {
            return Err(io::Error::other(format!(
                "{failure}; could not restore the previous charge settings"
            ))
            .into());
        }
        return Err(failure);
    }
    Ok(())
}

fn charge_pair(policy: u16, limit: u16) -> Option<u16> {
    matches!((policy, limit), (0, 100) | (4, 60 | 80)).then_some(limit)
}

fn both_running(rpm1: Option<u16>, rpm2: Option<u16>) -> Option<bool> {
    let (a, b) = (rpm1?, rpm2?);
    Some(a > 0 && b > 0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FanState {
    auto: u16,
    step: u16,
    fixed: u16,
    thermal: u16,
    duty: u16,
}

impl FanState {
    fn mode(self) -> Mode {
        match (self.auto, self.step, self.fixed, self.thermal, self.duty) {
            (0, 0, 0, 0, _) => Mode::Normal,
            (1, 0, 0, 0, _) => Mode::Gaming,
            (0, 0, 0, 1, _) => Mode::Eco,
            (0, 1, 1, 0, duty) if duty == u16::from(MAX_DUTY) => Mode::Maximum,
            (0, 1, 1, 0, duty) if duty < u16::from(MAX_DUTY) => Mode::Fixed,
            (0, 1, 0, 0, _) => Mode::Curve,
            _ => Mode::Other,
        }
    }
}

// Keep Step enabled. Unlike selecting Turbo, this must not touch the EC table,
// Auto/Step flags, thermal policy, or the user's saved choice.
fn set_curve_override(
    enable: bool,
    write: impl Fn(&str, u8) -> Result<()>,
    read_speed: impl Fn() -> Result<u16>,
    mode: impl Fn() -> Result<Mode>,
) -> Result<()> {
    let (from, to) = if enable {
        (Mode::Curve, Mode::Maximum)
    } else {
        (Mode::Maximum, Mode::Curve)
    };
    if mode()? != from {
        return Err(io::Error::other("Cooling ownership changed before PWM override").into());
    }
    if enable {
        write("SetFixedFanSpeed", MAX_DUTY)?;
        write("SetGPUFanDuty", MAX_DUTY)?;
        if read_speed()? != u16::from(MAX_DUTY) || mode()? != Mode::Curve {
            return Err(io::Error::other("Full PWM target not confirmed").into());
        }
    }
    write("SetFixedFanStatus", u8::from(enable))?;
    if mode()? != to {
        return Err(io::Error::other("PWM override flag not confirmed").into());
    }
    Ok(())
}

fn duty_percent(raw: u16) -> Option<u16> {
    let max = u16::from(MAX_DUTY);
    // 228/229 rounds to 100%, but only a real 229 may suppress a thermal override.
    match raw.cmp(&max) {
        std::cmp::Ordering::Greater => None,
        std::cmp::Ordering::Equal => Some(100),
        std::cmp::Ordering::Less => Some(((raw * 100 + max / 2) / max).min(99)),
    }
}

struct Firmware {
    wmi: WMIConnection,
    get: Binding,
    set: Option<Binding>,
    write_error: Option<String>,
}

impl Firmware {
    fn connect(profile: FirmwareProfile) -> Result<Self> {
        let wmi = WMIConnection::with_namespace_path("ROOT\\WMI")?;
        let (get_class, set_class, _) = profile.wmi_classes();
        let get = Binding::new(&wmi, get_class)?;
        let set = Binding::new(&wmi, set_class);
        let write_error = set.as_ref().err().map(ToString::to_string);
        Ok(Self {
            wmi,
            get,
            set: set.ok(),
            write_error,
        })
    }

    fn capabilities(&self) -> FirmwareCapabilities {
        let has = |name| self.get.validate(name).is_ok();
        let writes = |names: &[&str]| {
            self.writer()
                .is_ok_and(|writer| writer.needs(names).is_ok())
        };
        let cooling =
            writes(COOLING_METHODS) && self.fan_state().is_ok_and(|f| f.mode() != Mode::Other);
        FirmwareCapabilities {
            cooling,
            rpm1: has("getRpm1"),
            rpm2: has("getRpm2"),
            maximum: cooling && self.maximum_supported(),
            curve_read: has("GetFanIndexValue"),
            curve_write: writes(&["SetFanIndexValue"]),
            curve: cooling
                && [
                    "GetFanIndexValue",
                    "getRpm1",
                    "getRpm2",
                    "getCpuTemp",
                    "getGpuTemp1",
                ]
                .iter()
                .all(|name| has(name)),
            charge: writes(&["SetChargePolicy", "SetChargeStop"])
                && self.charge_limit_value().is_some(),
            boost: writes(&["SetDynamicBoostStatus"]) && self.boost_enabled().is_ok(),
            panel_off: writes(&["SetBrightnessOff"]),
        }
    }

    fn maximum_supported(&self) -> bool {
        self.get
            .needs(&[
                "GetFixedFanSpeed",
                "getRpm1",
                "getRpm2",
                "GetCPUFanDuty",
                "GetGPUFanDuty",
            ])
            .is_ok()
            && self
                .writer()
                .is_ok_and(|w| w.needs(&["SetFixedFanSpeed", "SetGPUFanDuty"]).is_ok())
    }

    fn read(&self, method: &str) -> Result<u16> {
        read_property(self.get.call(&self.wmi, method, &[])?, "Data")
    }

    fn write(&self, method: &str, value: u8) -> Result<()> {
        self.check_for_conflicts()?;
        self.writer()?
            .call(&self.wmi, method, &[("Data", Variant::UI1(value))])?;
        Ok(())
    }

    fn writer(&self) -> Result<&Binding> {
        self.set
            .as_ref()
            .ok_or_else(|| io::Error::other("Missing writable AORUS WMI instance").into())
    }

    fn authorize(&self) -> Result<()> {
        if !settings::hardware_session() || machine()?.profile() != Some(FirmwareProfile::Se4Fb0f) {
            return Err(io::Error::other(
                "Hardware identity changed. Reconnect before using firmware controls.",
            )
            .into());
        }
        if settings::read_num("HardwareControl") != Some(1) {
            return Err(io::Error::other("AORUS hardware control is disabled").into());
        }
        if matches!(
            recovery::current()?,
            State::Changing { .. } | State::Editing { .. } | State::Restoring
        ) {
            return Err(io::Error::other(
                "Cooling reconciliation required. Verify Normal and reconnect.",
            )
            .into());
        }
        self.check_for_conflicts()
    }

    fn check_for_conflicts(&self) -> Result<()> {
        if let Some(name) = conflict()? {
            return Err(io::Error::other(format!(
                "Another hardware controller is running ({name})"
            ))
            .into());
        }
        Ok(())
    }

    fn boost_enabled(&self) -> Result<bool> {
        decode_boost(self.read("GetDynamicBoostStatus")?)
    }

    fn change_boost(&self, enabled: bool) -> Result<()> {
        const SET_BOOST: &str = "SetDynamicBoostStatus";
        self.authorize()?;
        self.writer()?.needs(&[SET_BOOST])?;
        if self.boost_enabled()? == enabled {
            return Ok(());
        }
        self.write(SET_BOOST, u8::from(enabled))?;
        let mut observed = self.boost_enabled();
        for _ in 0..7 {
            if observed.as_ref().is_ok_and(|value| *value == enabled) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(75));
            observed = self.boost_enabled();
        }
        if observed? != enabled {
            return Err(
                io::Error::other("Firmware did not confirm the Dynamic Boost setting").into(),
            );
        }
        Ok(())
    }

    fn fan_state(&self) -> Result<FanState> {
        let mut state = FanState {
            auto: self.read("GetAutoFanStatus")?,
            step: self.read("GetStepFanStatus")?,
            fixed: self.read("GetFixedFanStatus")?,
            thermal: self.read("GetNvThermalTarget")?,
            duty: 0,
        };
        if state.auto > 1 || state.step > 1 || state.fixed > 1 || state.thermal > 1 {
            return Err(io::Error::other("Unexpected fan flags").into());
        }
        if (state.auto, state.step, state.fixed, state.thermal) == (0, 1, 1, 0) {
            state.duty = self.read("GetFixedFanSpeed")?;
        }
        Ok(state)
    }

    fn set_flags(&self, mode: Mode) -> Result<()> {
        if matches!(mode, Mode::Fixed | Mode::Other) {
            return Err(io::Error::other(CURVE_BLOCKED).into());
        }
        if mode == Mode::Curve {
            self.leave_step_mode()?;
            self.write("SetAutoFanStatus", 0)?;
            self.write("SetNvThermalTarget", 0)?;
            if self.fan_state()?.mode() != Mode::Normal {
                return Err(io::Error::other("Normal cooling not confirmed before Curve").into());
            }
            self.write("SetStepFanStatus", 1)?;
        } else if mode == Mode::Maximum {
            self.write("SetAutoFanStatus", 0)?;
            self.write("SetNvThermalTarget", 0)?;
            self.write("SetFixedFanSpeed", MAX_DUTY)?;
            self.write("SetGPUFanDuty", MAX_DUTY)?;
            // Never enable step mode while fixed control is off: that would activate Curve.
            if self.read("GetFixedFanSpeed")? != u16::from(MAX_DUTY) {
                return Err(
                    io::Error::other("Maximum duty not confirmed before activation").into(),
                );
            }
            self.write("SetFixedFanStatus", 1)?;
            if self.read("GetFixedFanStatus")? != 1 {
                return Err(
                    io::Error::other("Fixed control not confirmed before step mode").into(),
                );
            }
            self.write("SetStepFanStatus", 1)?;
        } else {
            self.leave_step_mode()?;
            self.write("SetAutoFanStatus", u8::from(mode == Mode::Gaming))?;
            self.write("SetNvThermalTarget", u8::from(mode == Mode::Eco))?;
        }
        if self.fan_state()?.mode() != mode {
            return Err(io::Error::other("Firmware did not confirm the selected fan mode").into());
        }
        Ok(())
    }

    fn leave_step_mode(&self) -> Result<()> {
        self.write("SetStepFanStatus", 0)?;
        if self.read("GetStepFanStatus")? != 0 {
            return Err(io::Error::other("Step mode still active. Keeping fixed control.").into());
        }
        self.write("SetFixedFanStatus", 0)
    }

    fn restore_owned(&self) -> Result<()> {
        let state = recovery::current()?;
        if state == State::Clear && settings::read_num("FanRestorePending") != Some(1) {
            return Ok(());
        }
        if machine()?.profile() != Some(FirmwareProfile::Se4Fb0f) {
            return Err(io::Error::other("Recovery blocked after device change").into());
        }
        let observed = self.fan_state()?.mode();
        if observed != Mode::Normal {
            if let State::Owned(mode) = state
                && observed != mode
            {
                return Err(io::Error::other(
                    "Cooling changed externally. Confirm Normal before recovery.",
                )
                .into());
            }
            // Keep the baseline durable until every slot has been restored.
            if !matches!(state, State::Editing { .. }) {
                recovery::record(State::Restoring)?;
            }
            self.restore_normal()?;
        }
        if let State::Editing { baseline, draft } = state {
            self.check_for_conflicts()?;
            let live = self.read_curve()?;
            check_rollback(&live, &baseline, &draft)?;
            if live != baseline {
                self.write_curve(&live, &baseline)?;
            }
        }
        Ok(recovery::clear()?)
    }

    fn restore_normal(&self) -> Result<()> {
        self.check_for_conflicts()?;
        self.fan_state()?;
        self.writer()?.needs(COOLING_METHODS)?;
        self.leave_step_mode()?;
        self.write("SetAutoFanStatus", 0)?;
        self.write("SetNvThermalTarget", 0)?;
        if self.fan_state()?.mode() != Mode::Normal {
            return Err(
                io::Error::other("Could not verify the firmware's normal cooling mode").into(),
            );
        }
        Ok(())
    }

    fn require_curve_power(&self) -> Result<()> {
        self.check_for_conflicts()?;
        if !matches!(power::supply(), Some((1, _))) {
            return Err(
                io::Error::other("AC power required. / Подключите питание от сети.").into(),
            );
        }
        Ok(())
    }

    fn write_curve(&self, before: &Curve, after: &Curve) -> Result<()> {
        let writer = self.writer()?;
        writer.needs(&["SetFanIndexValue"])?;
        self.require_curve_power()?;
        let deadline = Instant::now() + Duration::from_secs(16);
        write_changed_slots(
            before,
            after,
            |i| self.read_curve_point(i),
            |i, p| {
                self.require_curve_power()?;
                if Instant::now() >= deadline || self.fan_state()?.mode() != Mode::Normal {
                    return Err(
                        io::Error::other("EC write interrupted. Check Normal cooling.").into(),
                    );
                }
                writer.call(
                    &self.wmi,
                    "SetFanIndexValue",
                    &[
                        ("Index", Variant::UI1(i as u8)),
                        ("Temperture", Variant::UI1(p.temperature)),
                        ("Value", Variant::UI1(p.duty)),
                    ],
                )?;
                Ok(())
            },
        )
    }

    fn verify_maximum(&self) -> Result<()> {
        let mut consecutive = 0;
        for _ in 0..10 {
            thread::sleep(Duration::from_millis(450));
            let sample = self.guard_sample(true);
            if sample.mode != Some(Mode::Maximum) || sample.cpu.is_none() || sample.gpu.is_none() {
                return Err(io::Error::other("Maximum lost mode or temperature feedback").into());
            }
            if maximum_feedback(&sample) {
                consecutive += 1;
                if consecutive >= 2 {
                    break;
                }
            } else {
                consecutive = 0;
            }
        }
        if consecutive < 2 {
            return Err(
                io::Error::other("Maximum flag set, but fan feedback was insufficient").into(),
            );
        }
        Ok(())
    }

    fn guard_curve(&self, selection: &mut SelectedCooling) -> Result<()> {
        let poll = |forced| {
            monitor_curve(forced, |delay| {
                if !delay.is_zero() {
                    thread::sleep(delay);
                }
                self.guard_sample(forced)
            })
            .map_err(io::Error::other)
        };
        let enable = match poll(selection.forced)? {
            CurveAction::Hold => return Ok(()),
            CurveAction::Force => true,
            CurveAction::Release => false,
        };
        self.authorize()?;
        if !self.maximum_supported() {
            return Err(io::Error::other("Missing PWM control or feedback").into());
        }
        let (from, to) = if enable {
            (Mode::Curve, Mode::Maximum)
        } else {
            // Keep 100% active through the entire indexed read. A new rise cancels release.
            let table = selection
                .curve
                .as_ref()
                .ok_or_else(|| io::Error::other(CURVE_BLOCKED))?;
            if !confirm_release(table, || self.read_curve(), || poll(true))? {
                return Ok(());
            }
            (Mode::Maximum, Mode::Curve)
        };
        if recovery::current()? != State::Owned(from) || self.fan_state()?.mode() != from {
            return Err(
                io::Error::other("Cooling ownership changed during thermal control").into(),
            );
        }
        recovery::begin(from, to)?;
        set_curve_override(
            enable,
            |name, value| self.write(name, value),
            || self.read("GetFixedFanSpeed"),
            || Ok(self.fan_state()?.mode()),
        )?;
        if enable {
            self.verify_maximum()?;
        }
        recovery::record(State::Owned(to))?;
        selection.forced = enable;
        Ok(())
    }

    fn change_fan(&self, request: FanRequest) -> Result<Mode> {
        self.authorize()?;
        self.writer()?.needs(COOLING_METHODS)?;
        let old = self.fan_state()?.mode();
        let edit = match &request {
            FanRequest::EditCurve { baseline, draft } if baseline != draft => {
                self.require_curve_power()?;
                self.writer()?.needs(&["SetFanIndexValue"])?;
                Some((*baseline, *draft))
            }
            _ => None,
        };
        let mode = request.resolve(old, self.maximum_supported(), || self.read_curve())?;
        if mode == Mode::Curve {
            // Indexed reads can take seconds. Recheck ownership and the live mode before writing.
            self.authorize()?;
            let sample = self.telemetry();
            if sample.mode != Some(old) || !curve_feedback(&sample) {
                return Err(io::Error::other("Curve: check temperatures, both tachometers and mode / Проверьте температуры, оба тахометра и режим").into());
            }
        }
        if mode == Mode::Maximum {
            let before = self.telemetry();
            if before.cpu.is_none()
                || before.gpu.is_none()
                || before.rpm1.is_none()
                || before.rpm2.is_none()
            {
                return Err(
                    io::Error::other("Maximum requires both sensors and tachometers").into(),
                );
            }
        }
        if old == Mode::Other && mode != Mode::Normal {
            return Err(io::Error::other("Unrecognized fan mode. Select Normal first.").into());
        }
        if old == mode && !matches!(mode, Mode::Maximum | Mode::Curve) {
            return Ok(mode);
        }
        recovery::begin(old, mode)?;
        let result = (|| -> Result<()> {
            if let Some((baseline, draft)) = edit {
                self.require_curve_power()?;
                if old != Mode::Normal {
                    self.restore_normal()?;
                }
                recovery::record(State::Editing { baseline, draft })?;
                self.write_curve(&baseline, &draft)?;
                self.require_curve_power()?;
                let feedback = self.telemetry();
                if feedback.mode != Some(Mode::Normal) || !curve_feedback(&feedback) {
                    return Err(io::Error::other("Cooling feedback lost during update").into());
                }
            }
            if edit.is_some() || old != mode || mode != Mode::Curve {
                self.set_flags(mode)?;
            }
            if mode == Mode::Curve {
                let sample = self.telemetry();
                if sample.mode != Some(mode) || !curve_feedback(&sample) {
                    return Err(io::Error::other(
                        "Curve feedback failed / Не подтверждено охлаждение по кривой",
                    )
                    .into());
                }
            }
            if mode == Mode::Maximum {
                self.verify_maximum()?;
            }
            if mode == Mode::Normal {
                recovery::clear()?;
            } else {
                recovery::record(State::Owned(mode))?;
            }
            Ok(())
        })();
        if let Err(failure) = result {
            self.restore_owned().map_err(|restore| {
                io::Error::other(format!("{failure}. Cooling recovery failed: {restore}. / Восстановление не завершено. Проверьте питание и подключитесь заново."))
            })?;
            if edit.is_some() {
                return Err(io::Error::other(format!("{failure}. Normal restored. / Восстановлен обычный режим. Считайте кривую повторно.")).into());
            }
            return Err(failure);
        }
        Ok(mode)
    }

    fn read_curve_point(&self, index: usize) -> Result<FanPoint> {
        let output = self
            .get
            .call(
                &self.wmi,
                "GetFanIndexValue",
                &[("Index", Variant::UI1(index as u8))],
            )?
            .ok_or_else(|| io::Error::other("Missing ACPI fan curve"))?;
        Ok(FanPoint {
            temperature: number(output.get_property("Temperture")?)?.try_into()?,
            duty: number(output.get_property("Value")?)?.try_into()?,
        })
    }

    fn read_curve(&self) -> Result<Curve> {
        let mut table = Curve::default();
        for (index, point) in table.iter_mut().enumerate() {
            *point = self.read_curve_point(index)?;
        }
        Ok(table)
    }

    fn charge_limit(&self, percent: u8) -> Result<()> {
        self.authorize()?;
        if !matches!(percent, 60 | 80 | 100) {
            return Err(io::Error::other("Expected 60%, 80% or 100%").into());
        }
        self.writer()?
            .needs(&["SetChargePolicy", "SetChargeStop"])?;
        let read = || -> Result<(u8, u8)> {
            Ok((
                self.read("GetChargePolicy")?.try_into()?,
                self.read("GetChargeStop")?.try_into()?,
            ))
        };
        update_charge(
            percent,
            read,
            |method, value| self.write(method, value),
            || self.authorize(),
        )
    }

    fn charge_limit_value(&self) -> Option<u16> {
        charge_pair(
            self.read("GetChargePolicy").ok()?,
            self.read("GetChargeStop").ok()?,
        )
    }

    fn duty(&self, method: &str) -> Option<u16> {
        duty_percent(self.read(method).ok()?)
    }

    fn cooling_sample(&self) -> Telemetry {
        let temp = |method| self.read(method).ok().filter(|v| (1..=115).contains(v));
        let rpm = |method| {
            self.read(method)
                .ok()
                .map(u16::swap_bytes)
                .filter(|v| *v <= 10_000)
        };
        let rpm1 = rpm("getRpm1");
        let rpm2 = rpm("getRpm2");
        let mode = self.fan_state().ok().map(FanState::mode);
        Telemetry {
            sampled_at_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|d| d.as_millis() as u64),
            cpu: temp("getCpuTemp"),
            gpu: temp("getGpuTemp1"),
            rpm1,
            rpm2,
            mode,
            ..Telemetry::default()
        }
    }

    fn guard_sample(&self, include_duty: bool) -> Telemetry {
        let mut t = self.cooling_sample();
        if include_duty || curve_heat(&t) || (t.rpm2 == Some(0) && matches!(t.gpu, Some(65..))) {
            t.duty1 = self.duty("GetCPUFanDuty");
            t.duty2 = self.duty("GetGPUFanDuty");
        }
        t
    }

    fn telemetry(&self) -> Telemetry {
        let cooling = self.guard_sample(true);
        Telemetry {
            spinup: if cooling.mode == Some(Mode::Maximum)
                && cooling.duty1 == Some(100)
                && cooling.duty2 == Some(100)
            {
                both_running(cooling.rpm1, cooling.rpm2)
            } else {
                None
            },
            boost: self.boost_enabled().ok(),
            charge: self.charge_limit_value(),
            ..cooling
        }
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Telemetry {
    #[serde(default)]
    pub thermal_override: bool,
    pub spinup: Option<bool>,
    pub sampled_at_ms: Option<u64>,
    pub cpu: Option<u16>,
    pub gpu: Option<u16>,
    pub rpm1: Option<u16>,
    pub rpm2: Option<u16>,
    pub duty1: Option<u16>,
    pub duty2: Option<u16>,
    pub mode: Option<Mode>,
    pub boost: Option<bool>,
    pub charge: Option<u16>,
    pub cpu_load: Option<u16>,
    pub memory: Option<u16>,
}

pub fn saved_curve() -> Option<Curve> {
    decode_curve(settings::read_bytes("UserCurve")?)
}

fn save_curve(curve: &Curve) -> io::Result<()> {
    let bytes: Vec<_> = curve
        .iter()
        .flat_map(|point| [point.temperature, point.duty])
        .collect();
    settings::write_bytes("UserCurve", &bytes)
}

pub fn oem_cached_curve() -> Option<Curve> {
    decode_curve(settings::oem_cached_curve()?)
}

fn decode_curve(raw: [u8; POINTS * 2]) -> Option<Curve> {
    let curve = std::array::from_fn(|i| FanPoint {
        temperature: raw[i * 2],
        duty: raw[i * 2 + 1],
    });
    curve_len(&curve).map(|_| curve)
}

fn cpu_times() -> Option<[u64; 3]> {
    let mut idle: FILETIME = unsafe { std::mem::zeroed() };
    let mut kernel = idle;
    let mut user = idle;
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return None;
    }
    Some(
        [idle, kernel, user]
            .map(|stamp| (u64::from(stamp.dwHighDateTime) << 32) | u64::from(stamp.dwLowDateTime)),
    )
}

fn cpu_usage(before: [u64; 3], now: [u64; 3]) -> Option<u16> {
    let idle = now[0].checked_sub(before[0])?;
    // Windows includes idle time in the kernel counter.
    let total = now[1]
        .checked_sub(before[1])?
        .checked_add(now[2].checked_sub(before[2])?)?;
    let busy = total.checked_sub(idle)?;
    (total != 0).then(|| ((u128::from(busy) * 100) / u128::from(total)) as u16)
}

fn memory() -> Option<u16> {
    let mut memory: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    memory.dwLength = size_of_val(&memory) as u32;
    (unsafe { GlobalMemoryStatusEx(&mut memory) } != 0).then_some(memory.dwMemoryLoad as u16)
}

#[derive(serde::Serialize, serde::Deserialize)]
pub enum Command {
    Heartbeat,
    Probe,
    Sample,
    #[serde(skip)]
    Lighting(Option<(u8, Option<usize>)>),
    #[serde(skip)]
    RestoreLighting,
    #[serde(skip)]
    Disks,
    Curve,
    Fan(Mode, Option<(Curve, Curve)>),
    FanKey,
    Boost(bool),
    Charge(u8),
    DisplayOff,
    SyncCooling,
    HardwareAccess(bool),
    RestorePreferences,
    ApplyPreferences(Preferences),
    Safe,
    Quit,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub enum Reply {
    Heartbeat,
    Machine {
        label: String,
        profile: Option<FirmwareProfile>,
        capabilities: FirmwareCapabilities,
        nvidia: bool,
        connected: bool,
        writable: bool,
        access: bool,
        reason: Option<String>,
    },
    Telemetry(Telemetry),
    #[serde(skip)]
    Lighting(Option<lighting::Lighting>),
    #[serde(skip)]
    Disks(Vec<Disk>),
    Curve(Curve),
    CurveApplied(Curve),
    FanKey(Mode),
    Access(bool),
    Done,
    Error(String),
    Quit,
}

fn machine() -> Result<Identity> {
    let wmi = WMIConnection::new()?;
    let records: Vec<Machine> = wmi.query()?;
    let [machine] = records
        .try_into()
        .map_err(|_| io::Error::other("Missing system model"))?;
    let bios: Vec<Bios> = wmi
        .raw_query("SELECT SMBIOSBIOSVersion, EmbeddedControllerMajorVersion, EmbeddedControllerMinorVersion FROM Win32_BIOS")
        .unwrap_or_default();
    let boards: Vec<Board> = wmi
        .raw_query("SELECT Manufacturer, Product FROM Win32_BaseBoard")
        .unwrap_or_default();
    let qualified_board = matches!(boards.as_slice(), [b] if b.manufacturer.trim().eq_ignore_ascii_case("GIGABYTE") && b.product.trim().eq_ignore_ascii_case("AORUS 5 SE"))
        && matches!(bios.as_slice(), [b] if (b.major,b.minor)==(Some(3),Some(11)));
    let cpu: Vec<Processor> = wmi
        .raw_query("SELECT Name FROM Win32_Processor")
        .unwrap_or_default();
    let video: Vec<VideoController> = wmi
        .raw_query("SELECT PNPDeviceID FROM Win32_VideoController")
        .unwrap_or_default();
    let nvidia = video
        .iter()
        .filter_map(|controller| controller.device_id.as_deref())
        .any(|id| id.to_ascii_uppercase().starts_with(r"PCI\VEN_10DE&"));
    Ok(Identity {
        qualified_board: qualified_board && cpu.len() == 1,
        machine,
        bios: bios
            .into_iter()
            .next()
            .map(|b| b.version)
            .unwrap_or_default(),
        cpu: cpu.into_iter().next().map(|p| p.name).unwrap_or_default(),
        nvidia,
    })
}

#[derive(Default)]
struct SelectedCooling {
    mode: Option<Mode>,
    curve: Option<Curve>,
    // Only the physical Fixed flag changes. Never persist this bit as a user selection.
    forced: bool,
}

impl SelectedCooling {
    fn preferences(&mut self, preferred: &Preferences) {
        self.forced = false;
        self.curve = preferred.curve.filter(resumable_curve);
        self.mode = preferred
            .cooling
            .filter(|m| matches!(m, Mode::Normal | Mode::Gaming | Mode::Eco | Mode::Curve));
    }

    fn request(&self, mode: Mode) -> Result<FanRequest> {
        if mode == Mode::Curve {
            return self
                .curve
                .map(FanRequest::Resume)
                .ok_or_else(|| io::Error::other(CURVE_BLOCKED).into());
        }
        Ok(FanRequest::Select(mode))
    }
    fn record(&mut self, mode: Mode) -> Mode {
        self.forced = false;
        self.mode = Some(mode);
        mode
    }

    fn logical_mode(&self, physical: Mode) -> Mode {
        if self.forced && physical == Mode::Maximum {
            Mode::Curve
        } else {
            physical
        }
    }
    fn display(&self, mut t: Telemetry) -> Telemetry {
        if self.forced && t.mode == Some(Mode::Maximum) {
            t.thermal_override = true;
            t.mode = Some(Mode::Curve);
        }
        t
    }
    fn cycle(&self) -> FanRequest {
        if self.forced {
            FanRequest::Select(Mode::Curve.next_for_hotkey())
        } else {
            FanRequest::Cycle(self.curve)
        }
    }
    fn if_changed(&self, actual: Mode) -> Option<Mode> {
        self.mode
            .filter(|&selected| self.logical_mode(actual) != selected)
    }
}

fn sync_cooling(f: &Firmware, saved: &SelectedCooling) -> Result<()> {
    if saved.mode.is_some()
        && let Some(mode) = saved.if_changed(f.fan_state()?.mode())
    {
        if mode != Mode::Normal {
            f.authorize()?;
        }
        f.change_fan(saved.request(mode)?)?;
    }
    Ok(())
}

impl Command {
    fn can_use_helper(&self) -> bool {
        !matches!(
            self,
            Self::Lighting(_) | Self::RestoreLighting | Self::Disks
        )
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Preferences {
    cooling: Option<Mode>,
    #[serde(default)]
    curve: Option<Curve>,
    boost: Option<bool>,
    charge_limit: Option<u8>,
}

impl Preferences {
    fn load() -> Self {
        Self {
            cooling: Mode::saved(),
            curve: saved_curve(),
            boost: settings::read_num("DynamicBoost")
                .filter(|&value| value <= 1)
                .map(|value| value == 1),
            charge_limit: settings::read_num("ChargeLimit")
                .filter(|value| matches!(value, 60 | 80 | 100))
                .map(|value| value as u8),
        }
    }
}

fn remember_remote(command: &Command, reply: &Reply) -> io::Result<()> {
    match (command, reply) {
        (Command::Fan(mode, _), Reply::CurveApplied(curve)) => {
            save_curve(curve)?;
            mode.save()
        }
        (Command::Fan(mode, _), Reply::Done) | (Command::FanKey, Reply::FanKey(mode)) => {
            mode.save()
        }
        (Command::Boost(enabled), Reply::Done) => {
            settings::write_num("DynamicBoost", u32::from(*enabled))
        }
        (Command::Charge(percent), Reply::Done) => {
            settings::write_num("ChargeLimit", u32::from(*percent))
        }
        (Command::HardwareAccess(_), Reply::Access(enabled)) => {
            settings::write_num("HardwareControl", u32::from(*enabled))
        }
        _ => Ok(()),
    }
}

#[derive(Default)]
pub struct Worker {
    firmware: Option<Firmware>,
    profile: Option<FirmwareProfile>,
    selected_cooling: SelectedCooling,
}

impl Worker {
    pub fn run(&mut self, command: Command) -> Reply {
        let result = handle(
            command,
            &mut self.firmware,
            &mut self.profile,
            &mut self.selected_cooling,
        );
        result.unwrap_or_else(|error| Reply::Error(error.to_string()))
    }
}

pub fn launch(window: HWND, smoke: bool) -> (Sender<Command>, Receiver<Reply>) {
    let window = window as usize;
    let (to_worker, commands) = mpsc::channel();
    let (to_ui, replies) = mpsc::channel();
    thread::spawn(move || {
        let mut local = Worker::default();
        let mut service: Option<super::hardware_helper::Client> = None;
        let mut last_cpu_sample = None;
        for command in commands {
            let quit = matches!(command, Command::Quit);
            let mut reply = if smoke {
                match command {
                    Command::Probe => passive_probe("Isolated smoke test".into()),
                    Command::Sample => Reply::Telemetry(Telemetry::default()),
                    Command::Disks => Reply::Disks(Vec::new()),
                    Command::Quit => Reply::Quit,
                    _ => Reply::Error("Hardware disabled in smoke mode".into()),
                }
            } else if !command.can_use_helper() {
                local.run(command)
            } else if matches!(command, Command::Probe) {
                let connected = if service.is_none() {
                    super::hardware_helper::Client::connect(window)
                        .map(|client| service = Some(client))
                } else {
                    Ok(())
                };
                match connected.and_then(|()| {
                    let client = service.as_mut().unwrap();
                    let mut reply = client.call(&Command::Probe)?;
                    if let Reply::Machine {
                        writable: true,
                        access,
                        reason,
                        ..
                    } = &mut reply
                    {
                        let requested = settings::read_num("HardwareControl") != Some(0);
                        match client.call(&Command::HardwareAccess(requested))? {
                            Reply::Access(enabled) => {
                                *access = enabled;
                                if settings::read_num("HardwareControl").is_none() {
                                    settings::write_num("HardwareControl", u32::from(enabled))?;
                                }
                            }
                            Reply::Error(error) => {
                                *access = false;
                                *reason = Some(error);
                            }
                            _ => return Err(io::Error::other("Unexpected hardware access reply")),
                        }
                    }
                    Ok(reply)
                }) {
                    Ok(reply) => {
                        // A passive machine has no UI lease. Close before the lease expires.
                        if !matches!(
                            reply,
                            Reply::Machine {
                                connected: true,
                                ..
                            }
                        ) {
                            if let Some(client) = service.as_mut() {
                                let _ = client.call(&Command::Quit);
                            }
                            service = None;
                        }
                        reply
                    }
                    Err(error) => {
                        service = None;
                        passive_probe(format!(
                            "OpenGCC hardware service: {error}. Install the matching v3 service."
                        ))
                    }
                }
            } else if let Some(client) = &mut service {
                let preferences = matches!(command, Command::RestorePreferences)
                    .then(|| Command::ApplyPreferences(Preferences::load()));
                match client.call(preferences.as_ref().unwrap_or(&command)) {
                    Ok(reply) => remember_remote(&command, &reply)
                        .map_or_else(|error| Reply::Error(error.to_string()), |()| reply),
                    Err(error) => {
                        service = None;
                        if quit {
                            Reply::Quit
                        } else {
                            unsafe { PostMessageW(window as HWND, super::WM_SERVICE_LOST, 0, 0) };
                            Reply::Error(format!("OpenGCC hardware service: {error}"))
                        }
                    }
                }
            } else {
                match command {
                    Command::Sample | Command::Curve => local.run(command),
                    Command::Quit => Reply::Quit,
                    Command::Safe | Command::RestorePreferences | Command::SyncCooling => {
                        Reply::Done
                    }
                    _ => Reply::Error("OpenGCC hardware service is unavailable".into()),
                }
            };
            if let Reply::Machine { profile, .. } = &reply {
                local.profile = *profile;
            }
            if let Reply::Telemetry(telemetry) = &mut reply {
                telemetry.cpu_load = cpu_times().and_then(|now| {
                    last_cpu_sample
                        .replace(now)
                        .and_then(|before| cpu_usage(before, now))
                });
                telemetry.memory = memory();
            }
            if to_ui.send(reply).is_err() {
                break;
            }
            unsafe { PostMessageW(window as HWND, WM_WORK, 0, 0) };
            if quit {
                break;
            }
        }
    });
    let _ = to_worker.send(Command::Probe);
    (to_worker, replies)
}

fn passive_probe(reason: String) -> Reply {
    let identity = machine().ok();
    Reply::Machine {
        label: identity
            .as_ref()
            .map(|id| format!("{} · BIOS {}", id.machine.model.trim(), id.bios))
            .unwrap_or_else(|| "Windows".into()),
        profile: identity.as_ref().and_then(Identity::profile),
        capabilities: FirmwareCapabilities::default(),
        nvidia: identity.is_some_and(|id| id.nvidia),
        connected: false,
        writable: false,
        access: false,
        reason: Some(reason),
    }
}

fn handle(
    command: Command,
    firmware: &mut Option<Firmware>,
    profile: &mut Option<FirmwareProfile>,
    selected_cooling: &mut SelectedCooling,
) -> Result<Reply> {
    if matches!(command, Command::Probe) {
        if !settings::hardware_session() {
            return Ok(passive_probe("Passive inventory".into()));
        }
        let identity = machine()?;
        *profile = identity.profile();
        let mut reason = None;
        let owner = if profile.is_some() { conflict()? } else { None };
        *firmware = if let Some(owner) = owner {
            reason = Some(format!("Hardware ownership conflict: {owner}"));
            None
        } else if let Some(selected) = *profile {
            match Firmware::connect(selected) {
                Ok(found) => {
                    reason = found.write_error.clone();
                    Some(found)
                }
                Err(error) => {
                    reason = Some(error.to_string());
                    None
                }
            }
        } else {
            None
        };
        if firmware.is_some()
            && let Err(error) = recovery::current()
        {
            reason = Some(format!(
                "Cooling journal unreadable. Verify Normal and repair the service. {error}"
            ));
            *selected_cooling = SelectedCooling::default();
        }
        let writable = firmware.as_ref().is_some_and(|f| f.set.is_some()) && reason.is_none();
        return Ok(Reply::Machine {
            label: format!("{} · BIOS {}", identity.machine.model.trim(), identity.bios),
            profile: *profile,
            capabilities: firmware
                .as_ref()
                .map(Firmware::capabilities)
                .unwrap_or_default(),
            nvidia: identity.nvidia,
            connected: firmware.is_some(),
            writable,
            access: settings::read_num("HardwareControl") == Some(1),
            reason,
        });
    }
    if matches!(command, Command::Quit) {
        if let Some(f) = firmware {
            f.restore_owned()?;
        }
        return Ok(Reply::Quit);
    }
    if let Command::HardwareAccess(enabled) = command {
        if enabled {
            let f = firmware
                .as_ref()
                .ok_or_else(|| io::Error::other("Writable AORUS ACPI WMI is unavailable"))?;
            f.writer()?;
            f.check_for_conflicts()?;
            recovery::current()?;
        } else {
            *selected_cooling = SelectedCooling::default();
            if let Some(f) = firmware {
                f.restore_owned()?;
            }
        }
        settings::write_num("HardwareControl", u32::from(enabled))?;
        return Ok(Reply::Access(enabled));
    }
    if matches!(
        command,
        Command::SyncCooling | Command::RestorePreferences | Command::ApplyPreferences(_)
    ) {
        if let Some(f) = firmware
            && f.set.is_some()
            && settings::read_num("HardwareControl") == Some(1)
        {
            let preferred = match command {
                Command::RestorePreferences => Some(Preferences::load()),
                Command::ApplyPreferences(preferred) => Some(preferred),
                _ => None,
            };
            if selected_cooling.forced {
                // A power-source notification or repeated preference sync must not drop the override.
                return Ok(Reply::Done);
            }
            if let Some(preferred) = preferred {
                selected_cooling.preferences(&preferred);
                let restore = if selected_cooling.mode == Some(Mode::Curve) {
                    selected_cooling
                        .request(Mode::Curve)
                        .and_then(|req| f.change_fan(req))
                        .map(|_| ())
                } else {
                    sync_cooling(f, selected_cooling)
                };
                if let Err(error) = restore {
                    selected_cooling.mode = None;
                    return Err(error);
                }
                if preferred.boost == Some(false) && f.boost_enabled().ok() == Some(true) {
                    f.change_boost(false)?;
                }
                let charge = preferred
                    .charge_limit
                    .filter(|&value| {
                        matches!(value, 60 | 80 | 100)
                            && f.charge_limit_value() != Some(u16::from(value))
                    })
                    .map(|value| f.charge_limit(value));
                if let Some(result) = charge {
                    result?;
                }
            } else {
                sync_cooling(f, selected_cooling)?;
            }
        }
        return Ok(Reply::Done);
    }
    match command {
        Command::Sample => {
            if let Some(f) = firmware.as_ref() {
                f.check_for_conflicts()?;
            }
            let sample = firmware
                .as_ref()
                .map(Firmware::telemetry)
                .unwrap_or_default();
            return Ok(Reply::Telemetry(selected_cooling.display(sample)));
        }
        Command::Disks => return Ok(Reply::Disks(devices::disks()?)),
        Command::Lighting(change) => {
            if change.is_some() && profile.is_none() {
                return Err(io::Error::other("No verified OpenGCC keyboard write profile").into());
            }
            if let Some(name) = conflict()? {
                return Err(io::Error::other(format!(
                    "Another hardware controller is running ({name})"
                ))
                .into());
            }
            if change.is_some() && settings::read_num("HardwareControl") != Some(1) {
                return Err(io::Error::other("AORUS hardware control is disabled").into());
            }
            let current = lighting::controls(change)?;
            if let (Some((_, palette)), Some(current)) = (change, current) {
                settings::write_bytes(
                    "KeyboardLighting",
                    &[
                        current.brightness,
                        palette
                            .and(current.palette)
                            .map_or(u8::MAX, |index| index as u8),
                    ],
                )?;
            }
            return Ok(Reply::Lighting(current));
        }
        Command::RestoreLighting => {
            if profile.is_some()
                && settings::read_num("HardwareControl") == Some(1)
                && conflict()?.is_none()
                && let Some([level, palette]) = settings::read_bytes("KeyboardLighting")
                && level <= 100
                && let Some(current) = lighting::controls(None)?
            {
                let palette = (palette < 5 && current.rgb).then_some(usize::from(palette));
                if current.brightness != level
                    || palette.is_some_and(|index| current.palette != Some(index))
                {
                    return Ok(Reply::Lighting(lighting::controls(Some((level, palette)))?));
                }
            }
            return Ok(Reply::Done);
        }
        _ => {}
    }
    let f = firmware
        .as_ref()
        .ok_or_else(|| io::Error::other("AORUS ACPI WMI is unavailable"))?;
    match command {
        Command::Heartbeat => {
            if conflict()?.is_some() {
                settings::write_num("HardwareControl", 0)?;
                *selected_cooling = SelectedCooling::default();
                return Err(io::Error::other(
                    "An external controller was detected. Reconnect after resolving the conflict.",
                )
                .into());
            }
            if selected_cooling.mode == Some(Mode::Curve)
                && let Err(reason) = f.guard_curve(selected_cooling)
            {
                selected_cooling.mode = None;
                selected_cooling.forced = false;
                f.restore_owned().map_err(|error| io::Error::other(format!(
                    "{reason} Cooling recovery failed / Возврат охлаждения не подтверждён. {error}"
                )))?;
                return Err(io::Error::other(format!(
                    "{reason} Normal restored / Восстановлен стандартный режим"
                ))
                .into());
            }
            return Ok(Reply::Heartbeat);
        }
        Command::Curve => {
            f.check_for_conflicts()?;
            return Ok(Reply::Curve(f.read_curve()?));
        }
        Command::Fan(mode, curve) => {
            if !Mode::SAVED_MODES.contains(&mode) || (mode != Mode::Curve && curve.is_some()) {
                return Err(io::Error::other("Unsupported cooling mode").into());
            }
            if mode != Mode::Normal {
                f.authorize()?;
            }
            if selected_cooling.forced && mode == Mode::Curve {
                if curve.is_some() {
                    return Err(io::Error::other("Wait for cooling before editing / Дождитесь охлаждения перед записью точек").into());
                }
                if f.fan_state()?.mode() != Mode::Maximum {
                    return Err(io::Error::other("PWM override no longer active").into());
                }
                return Ok(Reply::Done);
            }
            let request = match curve {
                Some((baseline, draft)) => FanRequest::EditCurve { baseline, draft },
                None => selected_cooling.request(mode)?,
            };
            let applied = match f.change_fan(request) {
                Ok(mode) => mode,
                Err(err) => {
                    // A stale draft has not changed the running mode. Keep monitoring it.
                    if f.fan_state()
                        .ok()
                        .map(|state| selected_cooling.logical_mode(state.mode()))
                        != selected_cooling.mode
                    {
                        selected_cooling.forced = false;
                        selected_cooling.mode = None;
                    }
                    return Err(err);
                }
            };
            selected_cooling.record(applied).save()?;
            if let Some((_, draft)) = curve {
                selected_cooling.curve = Some(draft);
                return Ok(Reply::CurveApplied(draft));
            }
        }
        Command::FanKey => {
            f.authorize()?;
            let request = f.change_fan(selected_cooling.cycle());
            if request.is_err() {
                *selected_cooling = SelectedCooling::default();
            }
            let mode = selected_cooling.record(request?);
            mode.save()?;
            return Ok(Reply::FanKey(mode));
        }
        Command::Boost(enabled) => {
            f.change_boost(enabled)?;
            settings::write_num("DynamicBoost", u32::from(enabled))?;
        }
        Command::Charge(percent) => {
            f.charge_limit(percent)?;
            settings::write_num("ChargeLimit", u32::from(percent))?;
        }
        Command::DisplayOff => {
            f.authorize()?;
            f.write("SetBrightnessOff", 1)?;
        }
        Command::Safe => {
            f.restore_owned()?;
            *selected_cooling = SelectedCooling::default();
        }
        Command::Quit
        | Command::SyncCooling
        | Command::HardwareAccess(_)
        | Command::RestorePreferences
        | Command::ApplyPreferences(_)
        | Command::Probe
        | Command::Sample
        | Command::Disks
        | Command::RestoreLighting
        | Command::Lighting(_) => unreachable!(),
    }
    Ok(Reply::Done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "reads installed class metadata only, without invoking a method"]
    fn installed_schema_matches_reviewed_signatures() {
        let wmi = WMIConnection::with_namespace_path(r"ROOT\WMI").unwrap();
        for (class, methods) in [
            (
                "OpenGCC_SE4_Get",
                &[
                    "getCpuTemp",
                    "getGpuTemp1",
                    "getRpm1",
                    "getRpm2",
                    "GetCPUFanDuty",
                    "GetGPUFanDuty",
                    "GetNvThermalTarget",
                    "GetChargePolicy",
                    "GetChargeStop",
                    "GetStepFanStatus",
                    "GetFanIndexValue",
                    "GetFixedFanStatus",
                    "GetFixedFanSpeed",
                    "GetAutoFanStatus",
                    "GetDynamicBoostStatus",
                ][..],
            ),
            (
                "OpenGCC_SE4_Set",
                &[
                    "SetFanIndexValue",
                    "SetGPUFanDuty",
                    "SetNvThermalTarget",
                    "SetChargePolicy",
                    "SetChargeStop",
                    "SetStepFanStatus",
                    "SetFixedFanStatus",
                    "SetFixedFanSpeed",
                    "SetAutoFanStatus",
                    "SetBrightnessOff",
                    "SetDynamicBoostStatus",
                ][..],
            ),
        ] {
            let binding = Binding {
                class: wmi.get_object(class).unwrap(),
                path: String::new(),
            };
            for method in methods {
                binding
                    .validate(method)
                    .unwrap_or_else(|e| panic!("{method}: {e}"));
            }
            assert!(binding.validate("UnrecognizedOperation").is_err());
        }
    }

    #[test]
    fn boost_status_is_the_npcf_disable_flag() {
        assert!(decode_boost(0).unwrap());
        assert!(!decode_boost(1).unwrap());
        assert!(decode_boost(255).is_err());
    }

    #[test]
    fn cpu_usage_uses_only_valid_sample_deltas() {
        assert_eq!(cpu_usage([100, 100, 100], [150, 175, 125]), Some(50));
        assert_eq!(cpu_usage([100, 100, 100], [150, 150, 100]), Some(0));
        assert_eq!(cpu_usage([100, 100, 100], [100, 150, 100]), Some(100));
        assert_eq!(cpu_usage([100; 3], [100; 3]), None);
        assert_eq!(cpu_usage([100; 3], [99, 150, 100]), None);
        assert_eq!(cpu_usage([100; 3], [200, 150, 100]), None);
    }

    #[test]
    fn fan_hotkey_traverses_the_available_oem_modes() {
        let next = |mode: Mode| mode.next_for_hotkey();
        assert_eq!(next(Mode::Normal), Mode::Maximum);
        assert_eq!(next(Mode::Maximum), Mode::Gaming);
        assert_eq!(next(Mode::Fixed), Mode::Gaming);
        assert_eq!(next(Mode::Curve), Mode::Gaming);
        assert_eq!(next(Mode::Gaming), Mode::Eco);
        assert_eq!(next(Mode::Eco), Mode::Normal);
        assert_eq!(next(Mode::Other), Mode::Normal);
    }

    #[test]
    fn reapply_the_single_selection_only_after_a_firmware_reset() {
        let mut saved = SelectedCooling::default();
        assert_eq!(saved.if_changed(Mode::Normal), None);
        saved.record(Mode::Curve);
        assert_eq!(saved.if_changed(Mode::Curve), None);
        assert_eq!(saved.if_changed(Mode::Normal), Some(Mode::Curve));
        saved.record(Mode::Eco);
        assert_eq!(saved.if_changed(Mode::Curve), Some(Mode::Eco));
    }

    #[test]
    fn unqualified_curve_is_skipped_without_active_queries() {
        let no_read = || panic!("unnecessary curve read");
        assert_eq!(
            FanRequest::Cycle(None)
                .resolve(Mode::Maximum, true, no_read)
                .unwrap(),
            Mode::Gaming
        );
        assert_eq!(
            FanRequest::Cycle(None)
                .resolve(Mode::Normal, false, no_read)
                .unwrap(),
            Mode::Gaming
        );
        assert!(
            FanRequest::Select(Mode::Maximum)
                .resolve(Mode::Normal, false, no_read)
                .is_err()
        );
        assert!(
            FanRequest::Select(Mode::Curve)
                .resolve(Mode::Normal, true, no_read)
                .is_err()
        );
    }

    #[test]
    #[ignore = "reads the current user selection only, without invoking firmware"]
    fn installed_user_curve_can_be_resumed() {
        let saved = Preferences::load();
        assert!(
            saved.cooling == Some(Mode::Curve),
            "Curve is not the selected mode"
        );
        let mut selected = SelectedCooling::default();
        selected.preferences(&saved);
        assert!(
            selected.request(Mode::Curve).is_ok(),
            "Stored table did not pass the resumption checks"
        );
        println!(
            "Saved Curve mode and 15-slot settings accepted. Live EC comparison still required."
        );
    }

    fn fixture_curve() -> Curve {
        std::array::from_fn(|i| {
            let (temperature, duty) =
                [(30, 0), (45, 32), (60, 78), (68, 118), (73, 160), (75, 227)]
                    .get(i)
                    .copied()
                    .unwrap_or((75, 226));
            FanPoint { temperature, duty }
        })
    }

    #[test]
    fn startup_resumes_saved_curve_after_serialization_without_rewriting_slots() {
        let table = fixture_curve();
        let prefs = Preferences {
            cooling: Some(Mode::Curve),
            curve: Some(table),
            boost: None,
            charge_limit: None,
        };
        let wire = serde_json::to_vec(&Command::ApplyPreferences(prefs)).unwrap();
        let Command::ApplyPreferences(saved) = serde_json::from_slice(&wire).unwrap() else {
            panic!()
        };
        let mut selection = SelectedCooling::default();
        selection.preferences(&saved);
        let mode = selection.if_changed(Mode::Normal).unwrap();
        let mut reads = 0;
        let confirmed = selection
            .request(mode)
            .unwrap()
            .resolve(Mode::Normal, true, || {
                reads += 1;
                Ok(table)
            })
            .unwrap();
        assert_eq!(confirmed, Mode::Curve);
        assert_eq!(reads, 1);
        assert_eq!(selection.if_changed(confirmed), None);
        assert_eq!(selection.if_changed(Mode::Eco), Some(Mode::Curve));
        assert_eq!(
            FanRequest::Cycle(selection.curve)
                .resolve(Mode::Maximum, true, || Ok(table))
                .unwrap(),
            Mode::Curve
        );
    }

    #[test]
    fn startup_rejects_replaced_slots_missing_settings_and_missing_reads() {
        let table = fixture_curve();
        for index in 0..POINTS {
            let mut other = table;
            other[index].duty ^= 1;
            assert!(
                FanRequest::Resume(table)
                    .resolve(Mode::Normal, true, || Ok(other))
                    .is_err()
            );
            assert_eq!(
                FanRequest::Cycle(Some(table))
                    .resolve(Mode::Maximum, true, || Ok(other))
                    .unwrap(),
                Mode::Gaming
            );
        }
        let missing: Preferences = serde_json::from_str(r#"{"cooling":"Curve"}"#).unwrap();
        let mut selection = SelectedCooling::default();
        selection.preferences(&missing);
        assert!(selection.request(Mode::Curve).is_err());
        assert!(
            FanRequest::Resume(table)
                .resolve(Mode::Normal, true, || Err(
                    io::Error::other("read failed").into()
                ))
                .is_err()
        );
    }

    #[test]
    fn startup_accepts_full_axes_but_rejects_zero_end_corruption_and_automatic_maximum() {
        let mut weak = fixture_curve();
        for p in &mut weak {
            p.duty = 0;
        }
        assert!(
            FanRequest::Resume(weak)
                .resolve(Mode::Normal, true, || panic!("must not read"))
                .is_err()
        );
        let mut late = fixture_curve();
        for p in &mut late[5..] {
            p.temperature = 100;
        }
        assert!(resumable_curve(&late));
        let mut corrupt = fixture_curve();
        corrupt[14].duty = 0;
        assert!(!resumable_curve(&corrupt));
        let mut selection = SelectedCooling::default();
        selection.preferences(&Preferences {
            cooling: Some(Mode::Maximum),
            curve: Some(fixture_curve()),
            boost: None,
            charge_limit: None,
        });
        assert_eq!(selection.mode, None);
    }

    #[test]
    fn curve_monitor_checks_both_channels_and_missing_temperatures() {
        let mut t = Telemetry {
            cpu: Some(60),
            gpu: Some(50),
            rpm1: Some(0),
            rpm2: Some(0),
            ..Default::default()
        };
        assert!(curve_feedback(&t));
        t.gpu = Some(70);
        assert!(!curve_feedback(&t));
        t.rpm2 = Some(2200);
        assert!(curve_feedback(&t));
        t.rpm1 = None;
        assert!(!curve_feedback(&t));
        t.rpm1 = Some(2300);
        t.cpu = None;
        assert!(!curve_feedback(&t));
        t.cpu = Some(90);
        assert!(!curve_feedback(&t));
    }

    fn healthy_curve() -> Telemetry {
        Telemetry {
            mode: Some(Mode::Curve),
            cpu: Some(50),
            gpu: Some(45),
            rpm1: Some(2100),
            rpm2: Some(2300),
            ..Default::default()
        }
    }

    #[test]
    fn zero_rpm2_with_drive_keeps_curve_but_never_confirms_spinup() {
        let mut t = Telemetry {
            cpu: Some(81),
            gpu: Some(74),
            rpm1: Some(5734),
            rpm2: Some(0),
            duty1: Some(60),
            duty2: Some(60),
            ..healthy_curve()
        };
        assert!(curve_feedback(&t));
        assert_eq!(curve_action(&t, false), Ok(CurveAction::Hold));
        assert_eq!(both_running(t.rpm1, t.rpm2), Some(false));
        for duty in [None, Some(0), Some(101)] {
            t.duty2 = duty;
            assert!(!curve_feedback(&t));
            assert!(curve_action(&t, false).is_err());
        }
        t.duty2 = Some(60);
        for rpm in [None, Some(0), Some(10001)] {
            t.rpm1 = rpm;
            assert!(!curve_feedback(&t));
            assert!(curve_action(&t, false).is_err());
        }
        t.rpm1 = Some(5734);
        t.rpm2 = None;
        assert!(!curve_feedback(&t));
        t.rpm2 = Some(0);
        t.gpu = Some(85);
        assert!(!curve_feedback(&t));
        assert_eq!(curve_action(&t, false), Ok(CurveAction::Force));
        t.duty1 = Some(100);
        t.duty2 = Some(100);
        assert_eq!(curve_action(&t, false), Ok(CurveAction::Hold));
        t.mode = Some(Mode::Maximum);
        assert!(maximum_feedback(&t));
        assert_eq!(curve_action(&t, true), Ok(CurveAction::Hold));
        assert_eq!(both_running(t.rpm1, t.rpm2), Some(false));
    }

    #[test]
    fn healthy_curve_and_cool_fan_stop_need_one_poll() {
        let mut calls = 0;
        monitor_curve(false, |delay| {
            assert!(delay.is_zero());
            calls += 1;
            Telemetry {
                rpm1: Some(0),
                rpm2: Some(0),
                ..healthy_curve()
            }
        })
        .unwrap();
        assert_eq!(calls, 1);
    }

    #[test]
    fn curve_monitor_tolerates_transient_gaps_and_spinup() {
        for glitch in [
            Telemetry {
                cpu: None,
                ..healthy_curve()
            },
            Telemetry {
                gpu: None,
                ..healthy_curve()
            },
            Telemetry {
                rpm1: None,
                ..healthy_curve()
            },
            Telemetry {
                rpm2: None,
                ..healthy_curve()
            },
            Telemetry {
                mode: None,
                ..healthy_curve()
            },
            Telemetry {
                mode: Some(Mode::Normal),
                ..healthy_curve()
            },
            Telemetry {
                cpu: Some(66),
                rpm1: Some(0),
                ..healthy_curve()
            },
        ] {
            let mut queue = [glitch, healthy_curve()].into_iter();
            monitor_curve(false, |_| queue.next().unwrap()).unwrap();
            assert!(queue.next().is_none());
        }
        let mut queue = [Telemetry::default(), Telemetry::default(), healthy_curve()].into_iter();
        monitor_curve(false, |_| queue.next().unwrap()).unwrap();
    }

    #[test]
    fn curve_monitor_reports_persistent_failure_without_combining_samples() {
        let mut delays = vec![];
        let error = monitor_curve(false, |delay| {
            delays.push(delay.as_millis());
            if delays.len() == 2 {
                Telemetry {
                    cpu: None,
                    ..healthy_curve()
                }
            } else {
                Telemetry {
                    gpu: Some(72),
                    rpm2: Some(0),
                    ..healthy_curve()
                }
            }
        })
        .unwrap_err();
        assert_eq!(delays, [0, 150, 350]);
        assert!(error.contains("Fan 2") && error.contains("GPU 72 °C") && error.contains("2100/0"));
        let missing = monitor_curve(false, |_| Telemetry {
            rpm1: None,
            ..healthy_curve()
        })
        .unwrap_err();
        assert!(missing.contains("RPM 1 unavailable"));
        let mode = monitor_curve(false, |_| Telemetry {
            mode: Some(Mode::Normal),
            ..healthy_curve()
        })
        .unwrap_err();
        assert!(mode.contains("Mode changed") && mode.contains("Normal"));
    }

    #[test]
    fn curve_monitor_forces_immediately_even_during_spinup() {
        for t in [
            Telemetry {
                cpu: Some(90),
                rpm1: Some(0),
                duty1: Some(0),
                duty2: Some(100),
                ..healthy_curve()
            },
            Telemetry {
                gpu: Some(85),
                duty1: Some(100),
                duty2: Some(99),
                ..healthy_curve()
            },
            Telemetry {
                gpu: Some(85),
                cpu: None,
                duty2: Some(50),
                ..healthy_curve()
            },
        ] {
            let mut queue = [t].into_iter();
            assert_eq!(
                monitor_curve(false, |delay| {
                    assert!(delay.is_zero());
                    queue.next().unwrap()
                }),
                Ok(CurveAction::Force)
            );
        }
    }

    fn guarded_sample(cpu: u16, gpu: u16) -> Telemetry {
        Telemetry {
            cpu: Some(cpu),
            gpu: Some(gpu),
            duty1: Some(100),
            duty2: Some(100),
            mode: Some(Mode::Maximum),
            ..healthy_curve()
        }
    }

    #[test]
    fn full_curve_at_either_limit_requires_no_writes() {
        for (cpu, gpu) in [(90, 50), (45, 85), (99, 89)] {
            let t = Telemetry {
                mode: Some(Mode::Curve),
                ..guarded_sample(cpu, gpu)
            };
            assert_eq!(curve_action(&t, false), Ok(CurveAction::Hold));
        }
        assert_eq!(duty_percent(228), Some(99));
        assert_eq!(duty_percent(229), Some(100));
        assert_eq!(duty_percent(230), None);
        for raw in 0..229 {
            assert!(duty_percent(raw).unwrap() < 100);
        }
        let mut t = Telemetry {
            mode: Some(Mode::Curve),
            ..guarded_sample(89, 84)
        };
        t.duty1 = duty_percent(228);
        assert_eq!(curve_action(&t, false), Ok(CurveAction::Hold));
        t.cpu = Some(90);
        assert_eq!(curve_action(&t, false), Ok(CurveAction::Force));
        t.duty1 = None;
        assert!(curve_action(&t, false).is_err());
    }

    #[test]
    fn override_stays_latched_until_both_channels_cool() {
        for (cpu, gpu) in [(90, 85), (89, 84), (86, 40), (50, 81), (85, 81), (86, 80)] {
            assert_eq!(
                curve_action(&guarded_sample(cpu, gpu), true),
                Ok(CurveAction::Hold)
            );
        }
        for (cpu, gpu) in [(85, 80), (70, 75), (60, 42)] {
            assert_eq!(
                curve_action(&guarded_sample(cpu, gpu), true),
                Ok(CurveAction::Release)
            );
        }
        let mut t = guarded_sample(60, 50);
        t.gpu = None;
        assert!(curve_action(&t, true).is_err());
        t.gpu = Some(45);
        t.rpm2 = Some(0);
        assert_eq!(curve_action(&t, true), Ok(CurveAction::Release));
        t.rpm1 = Some(0);
        assert!(curve_action(&t, true).is_err());
        t.rpm1 = Some(2100);
        t.rpm2 = Some(3100);
        t.duty1 = Some(99);
        assert!(curve_action(&t, true).is_err());
    }

    #[test]
    fn release_rechecks_temperature_and_every_slot_before_clearing_fixed() {
        let saved = fixture_curve();
        assert!(confirm_release(&saved, || Ok(saved), || Ok(CurveAction::Release)).unwrap());
        assert!(!confirm_release(&saved, || Ok(saved), || Ok(CurveAction::Hold)).unwrap());
        for i in 0..POINTS {
            let mut changed = saved;
            changed[i].duty ^= 1;
            assert!(
                confirm_release(&saved, || Ok(changed), || panic!("must not release")).is_err()
            );
        }
    }

    #[test]
    fn thermal_cycle_keeps_step_and_avoids_repeated_writes() {
        use std::cell::{Cell, RefCell};
        let fixed = Cell::new(0);
        let speed = Cell::new(0);
        let log = RefCell::new(Vec::new());
        let mode = || {
            Ok(FanState {
                auto: 0,
                step: 1,
                fixed: fixed.get(),
                thermal: 0,
                duty: if fixed.get() == 1 { speed.get() } else { 0 },
            }
            .mode())
        };
        let mut forced = false;
        for (cpu, pwm, expected) in [
            (70, 60, false),
            (90, 72, true),
            (93, 100, true),
            (86, 100, true),
            (85, 100, false),
            (90, 100, false),
        ] {
            let t = Telemetry {
                mode: Some(mode().unwrap()),
                duty1: Some(pwm),
                duty2: Some(pwm),
                ..guarded_sample(cpu, 45)
            };
            let action = curve_action(&t, forced).unwrap();
            if action != CurveAction::Hold {
                let enable = action == CurveAction::Force;
                set_curve_override(
                    enable,
                    |name, value| {
                        log.borrow_mut().push((name.to_owned(), value));
                        match name {
                            "SetFixedFanSpeed" => speed.set(value.into()),
                            "SetGPUFanDuty" => assert_eq!(value, 229),
                            "SetFixedFanStatus" => fixed.set(value.into()),
                            _ => panic!("unexpected write"),
                        }
                        Ok(())
                    },
                    || Ok(speed.get()),
                    mode,
                )
                .unwrap();
                forced = enable;
            }
            assert_eq!(forced, expected);
        }
        assert_eq!(mode().unwrap(), Mode::Curve);
        assert_eq!(
            *log.borrow(),
            [
                ("SetFixedFanSpeed".into(), 229),
                ("SetGPUFanDuty".into(), 229),
                ("SetFixedFanStatus".into(), 1),
                ("SetFixedFanStatus".into(), 0)
            ]
        );
    }

    #[test]
    fn override_never_enables_unconfirmed_speed_or_releases_another_mode() {
        assert!(
            set_curve_override(
                true,
                |name, _| {
                    assert_ne!(name, "SetFixedFanStatus");
                    Ok(())
                },
                || Ok(228),
                || Ok(Mode::Curve)
            )
            .is_err()
        );
        assert!(
            set_curve_override(
                false,
                |_, _| panic!("external mode"),
                || unreachable!(),
                || Ok(Mode::Gaming)
            )
            .is_err()
        );
        assert!(
            set_curve_override(
                false,
                |name, value| {
                    assert_eq!((name, value), ("SetFixedFanStatus", 0));
                    Ok(())
                },
                || unreachable!(),
                || Ok(Mode::Maximum)
            )
            .is_err()
        );
    }

    #[test]
    fn thermal_override_is_not_a_saved_mode_or_an_extra_hotkey_step() {
        let mut selected = SelectedCooling {
            mode: Some(Mode::Curve),
            curve: Some(fixture_curve()),
            forced: true,
        };
        let display = selected.display(guarded_sample(93, 56));
        assert_eq!(display.mode, Some(Mode::Curve));
        assert!(display.thermal_override);
        assert_eq!(selected.if_changed(Mode::Maximum), None);
        assert_eq!(selected.mode, Some(Mode::Curve));
        assert_eq!(
            selected
                .cycle()
                .resolve(Mode::Maximum, true, || unreachable!())
                .unwrap(),
            Mode::Gaming
        );
        selected.record(Mode::Maximum);
        assert!(!selected.forced);
        let display = selected.display(guarded_sample(90, 60));
        assert_eq!(display.mode, Some(Mode::Maximum));
        assert!(!display.thermal_override);
        assert_eq!(selected.curve, Some(fixture_curve()));
    }

    #[test]
    fn stale_hidden_slot_and_zero_terminal_pwm_are_rejected() {
        let mut baseline = [FanPoint {
            temperature: 75,
            duty: 226,
        }; POINTS];
        for (i, p) in baseline.iter_mut().take(6).enumerate() {
            *p = FanPoint {
                temperature: 10 * (i as u8 + 1),
                duty: i as u8,
            };
        }
        baseline[6].duty = 227;
        let mut live = baseline;
        live[14].duty = 225;
        let err = FanRequest::EditCurve {
            baseline,
            draft: baseline,
        }
        .resolve(Mode::Normal, true, || Ok(live))
        .unwrap_err();
        assert!(err.to_string().contains("[15]"));
        let mut draft = baseline;
        for p in &mut draft {
            p.duty = 0;
        }
        assert!(!valid_curve_edit(&baseline, &draft));
        assert!(
            FanRequest::EditCurve { baseline, draft }
                .resolve(Mode::Normal, true, || Ok(baseline))
                .is_err()
        );
    }

    #[test]
    fn curve_edits_use_both_full_axes_and_resume_after_application() {
        let baseline = fixture_curve();
        let mut draft = baseline;
        assert!(crate::model::move_curve_point(
            &baseline, &mut draft, 0, 0, 0
        ));
        assert!(crate::model::move_curve_point(
            &baseline, &mut draft, 5, 100, MAX_DUTY
        ));
        assert_eq!(draft[0], FanPoint::default());
        assert!(
            draft[5..]
                .iter()
                .all(|p| p.temperature == 100 && p.duty == MAX_DUTY)
        );
        assert_eq!(
            FanRequest::EditCurve { baseline, draft }
                .resolve(Mode::Normal, true, || Ok(baseline))
                .unwrap(),
            Mode::Curve
        );
        assert_eq!(
            FanRequest::Resume(draft)
                .resolve(Mode::Normal, true, || Ok(draft))
                .unwrap(),
            Mode::Curve
        );
        // No firmware calls. Exercise every integral UI temperature and percentage.
        for value in 0..=100u8 {
            let raw = (f64::from(value) * f64::from(MAX_DUTY) / 100.).round() as u8;
            let mut table = baseline;
            for (i, p) in table.iter_mut().enumerate() {
                *p = if i < 5 {
                    FanPoint {
                        temperature: i as u8,
                        duty: raw,
                    }
                } else {
                    FanPoint {
                        temperature: 100,
                        duty: MAX_DUTY,
                    }
                };
            }
            assert!(valid_curve_edit(&baseline, &table));
            assert!(resumable_curve(&table));
            if value <= 95 {
                for (i, p) in table.iter_mut().take(5).enumerate() {
                    p.temperature = value + i as u8;
                }
            } else {
                for p in &mut table[5..] {
                    p.temperature = value;
                }
            }
            assert!(valid_curve_edit(&baseline, &table));
        }
    }

    #[test]
    fn indexed_write_checks_only_changed_slots_then_whole_table() {
        use std::cell::Cell;
        let baseline = fixture_curve();
        for count in [0, 1, 9, 15] {
            let mut draft = baseline;
            for slot in draft.iter_mut().rev().take(count) {
                slot.duty += 1;
            }
            let slots = baseline.map(Cell::new);
            let mut reads = 0;
            let mut writes = 0;
            write_changed_slots(
                &baseline,
                &draft,
                |i| {
                    reads += 1;
                    Ok(slots[i].get())
                },
                |i, p| {
                    assert_ne!(slots[i].get(), p);
                    writes += 1;
                    slots[i].set(p);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(writes, count);
            assert_eq!(reads, POINTS + 2 * count);
            assert_eq!(slots.map(Cell::into_inner), draft);
        }
    }

    #[test]
    fn interrupted_writes_rollback_only_owned_changes() {
        use std::cell::Cell;
        let baseline = fixture_curve();
        let mut draft = baseline;
        for p in &mut draft {
            p.duty += 1;
        }
        for cut in 0..POINTS {
            let slots = baseline.map(Cell::new);
            let read = |i: usize| Ok(slots[i].get());
            let mut calls = 0;
            let update = write_changed_slots(&baseline, &draft, read, |i, p| {
                calls += 1;
                slots[i].set(p);
                if i == cut {
                    return Err(io::Error::other("Lost acknowledgement").into());
                }
                Ok(())
            });
            assert!(update.is_err());
            assert_eq!(calls, cut + 1);
            let live = std::array::from_fn(|i| slots[i].get());
            check_rollback(&live, &baseline, &draft).unwrap();
            let denied = write_changed_slots(&live, &baseline, read, |_, _| {
                Err(io::Error::other("AC disconnected").into())
            });
            assert!(denied.is_err());
            assert_eq!(std::array::from_fn(|i| slots[i].get()), live);
            write_changed_slots(&live, &baseline, read, |i, p| {
                slots[i].set(p);
                Ok(())
            })
            .unwrap();
            assert_eq!(slots.map(Cell::into_inner), baseline);
        }
        let mut foreign = baseline;
        foreign[14].duty -= 1;
        assert!(check_rollback(&foreign, &baseline, &draft).is_err());
        assert!(
            write_changed_slots(
                &baseline,
                &draft,
                |_| Ok(foreign[14]),
                |_, _| panic!("stale slot")
            )
            .is_err()
        );
    }

    #[test]
    fn final_readback_detects_unrelated_edits() {
        let baseline = fixture_curve();
        let mut draft = baseline;
        draft[1].duty += 1;
        let mut reads = 0;
        let mut writes = 0;
        let result = write_changed_slots(
            &baseline,
            &draft,
            |i| {
                reads += 1;
                if reads == 1 {
                    return Ok(baseline[i]);
                }
                if i == 14 {
                    return Ok(FanPoint::default());
                }
                Ok(draft[i])
            },
            |_, _| {
                writes += 1;
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(writes, 1);
    }

    #[test]
    fn charge_recovery_checks_partial_and_external_changes() {
        use std::cell::Cell;
        for external in [false, true] {
            let pair = Cell::new((0, 100));
            let calls = Cell::new(0);
            let result = update_charge(
                80,
                || Ok(pair.get()),
                |method, value| {
                    calls.set(calls.get() + 1);
                    match method {
                        "SetChargePolicy" => pair.set((value, pair.get().1)),
                        "SetChargeStop" => {
                            if external {
                                pair.set((4, 60));
                            }
                            return Err(io::Error::other("Injected second-field failure").into());
                        }
                        _ => unreachable!(),
                    }
                    Ok(())
                },
                || Ok(()),
            );
            assert!(result.is_err());
            assert_eq!(pair.get(), if external { (4, 60) } else { (0, 100) });
            assert_eq!(calls.get(), if external { 2 } else { 3 });
        }
    }

    #[test]
    fn charge_noop_and_unknown_baseline_never_write() {
        for pair in [(4, 80), (7, 80), (0, 60)] {
            let result = update_charge(
                80,
                || Ok(pair),
                |_, _| panic!("unexpected write"),
                || Ok(()),
            );
            assert_eq!(result.is_ok(), pair == (4, 80));
        }
    }

    #[test]
    fn both_fans_and_charge_fields_are_independent() {
        assert_eq!(both_running(Some(2000), Some(0)), Some(false));
        assert_eq!(both_running(Some(2000), None), None);
        assert_eq!(both_running(Some(2000), Some(2100)), Some(true));
        for (p, l) in [(0, 80), (4, 100), (3, 60), (4, 0), (0, 65535)] {
            assert_eq!(charge_pair(p, l), None);
        }
        for (p, l) in [(0, 100), (4, 80), (4, 60)] {
            assert_eq!(charge_pair(p, l), Some(l));
        }
    }
}
