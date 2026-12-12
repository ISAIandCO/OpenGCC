use serde::Deserialize;
use std::io;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_NO_MORE_FILES, FILETIME, HWND, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::GetSystemTimes;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;
use wmi::{IWbemClassWrapper, Variant, WMIConnection};

use super::devices::{self, Disk};
use super::{WM_WORK, lighting, power, settings};
use crate::model::{
    Curve, FanPoint, FirmwareProfile, MAX_DUTY, POINTS, can_activate_curve, curve_len, safe_curve,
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
}

#[derive(Deserialize)]
struct Processor {
    #[serde(rename = "Name")]
    name: String,
}

struct Identity {
    machine: Machine,
    bios: String,
    cpu: String,
    nvidia: bool,
}

impl Identity {
    fn profile(&self) -> Option<FirmwareProfile> {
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
    pub curve: bool,
    pub charge: bool,
    pub boost: bool,
    pub panel_off: bool,
}

struct Binding {
    class: IWbemClassWrapper,
    path: String,
}

impl Binding {
    fn new(wmi: &WMIConnection, class: &str) -> Result<Self> {
        let objects = wmi
            .exec_query(format!("SELECT * FROM {class} WHERE Active = TRUE"))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let [object] = objects.as_slice() else {
            return Err(
                io::Error::other(format!("{class}: expected one active ACPI instance")).into(),
            );
        };
        Ok(Self {
            class: wmi.get_object(class)?,
            path: object.path()?,
        })
    }

    fn call(
        &self,
        wmi: &WMIConnection,
        name: &str,
        args: &[(&str, Variant)],
    ) -> Result<Option<IWbemClassWrapper>> {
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
            if self.class.get_method(name)?.is_none() {
                return Err(
                    io::Error::other(format!("{name}: missing ACPI input signature")).into(),
                );
            }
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

    fn next_for_hotkey(self, validated_curve: bool) -> Self {
        match self {
            Self::Normal => Self::Maximum,
            Self::Maximum | Self::Fixed if validated_curve => Self::Curve,
            Self::Maximum | Self::Fixed | Self::Curve => Self::Gaming,
            Self::Gaming => Self::Eco,
            Self::Eco | Self::Other => Self::Normal,
        }
    }
}

enum FanRequest {
    Select(Mode),
    EditCurve(Curve),
    Cycle,
}

impl FanRequest {
    fn resolve(
        self,
        current: Mode,
        read_curve: impl FnOnce() -> Result<Curve>,
    ) -> Result<(Mode, Option<Curve>)> {
        match self {
            Self::Select(mode) => {
                if mode == Mode::Curve && !can_activate_curve(&read_curve()?) {
                    return Err(io::Error::other(
                        "Stored curve does not meet the safe cooling limits",
                    )
                    .into());
                }
                Ok((mode, None))
            }
            Self::EditCurve(curve) => Ok((Mode::Curve, Some(curve))),
            Self::Cycle => {
                let valid_curve = matches!(current, Mode::Maximum | Mode::Fixed)
                    && read_curve().is_ok_and(|curve| can_activate_curve(&curve));
                Ok((current.next_for_hotkey(valid_curve), None))
            }
        }
    }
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
        let Ok(writer) = self.writer() else {
            return FirmwareCapabilities::default();
        };
        let cooling = writer.needs(COOLING_METHODS).is_ok() && self.fan_state().is_ok();
        FirmwareCapabilities {
            cooling,
            curve: cooling
                && writer.needs(&["SetFanIndexValue"]).is_ok()
                && self.get.needs(&["GetFanIndexValue"]).is_ok(),
            charge: writer.needs(&["SetChargePolicy", "SetChargeStop"]).is_ok()
                && self.charge_limit_value().is_some(),
            boost: writer.needs(&["SetDynamicBoostStatus"]).is_ok() && self.boost_enabled().is_ok(),
            panel_off: writer.needs(&["SetBrightnessOff"]).is_ok(),
        }
    }

    fn read(&self, method: &str) -> Result<u16> {
        read_property(self.get.call(&self.wmi, method, &[])?, "Data")
    }

    fn write(&self, method: &str, value: u8) -> Result<()> {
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
        if settings::read_num("HardwareControl") != Some(1) {
            return Err(io::Error::other("AORUS hardware control is disabled").into());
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
        if mode == Mode::Maximum {
            self.write("SetAutoFanStatus", 0)?;
            self.write("SetNvThermalTarget", 0)?;
            self.write("SetFixedFanSpeed", MAX_DUTY)?;
            self.write("SetGPUFanDuty", MAX_DUTY)?;
            self.write("SetStepFanStatus", 1)?;
            self.write("SetFixedFanStatus", 1)?;
        } else {
            self.write("SetFixedFanStatus", 0)?;
            self.write("SetStepFanStatus", u8::from(mode == Mode::Curve))?;
            self.write("SetAutoFanStatus", u8::from(mode == Mode::Gaming))?;
            self.write("SetNvThermalTarget", u8::from(mode == Mode::Eco))?;
        }
        if self.fan_state()?.mode() != mode {
            return Err(io::Error::other("Firmware did not confirm the selected fan mode").into());
        }
        Ok(())
    }

    fn restore_owned(&self) -> Result<()> {
        if settings::read_num("FanRestorePending") != Some(1) {
            return Ok(());
        }
        self.restore_normal()?;
        Ok(settings::write_num("FanRestorePending", 0)?)
    }

    fn restore_normal(&self) -> Result<()> {
        self.check_for_conflicts()?;
        self.fan_state()?;
        // Try each normal-mode flag even if an earlier call failed.
        for method in [
            "SetFixedFanStatus",
            "SetStepFanStatus",
            "SetAutoFanStatus",
            "SetNvThermalTarget",
        ] {
            let _ = self.write(method, 0);
        }
        if self.fan_state()?.mode() != Mode::Normal {
            return Err(
                io::Error::other("Could not verify the firmware's normal cooling mode").into(),
            );
        }
        Ok(())
    }

    fn change_fan(&self, request: FanRequest) -> Result<Mode> {
        self.authorize()?;
        self.writer()?.needs(COOLING_METHODS)?;
        let old = self.fan_state()?.mode();
        let (mode, curve) = request.resolve(old, || self.read_curve())?;
        if mode == Mode::Maximum {
            self.writer()?
                .needs(&["SetFixedFanSpeed", "SetGPUFanDuty"])?;
        }
        if curve.is_some() && !matches!(power::supply(), Some((1, _))) {
            return Err(io::Error::other("Updating the fan curve requires AC power").into());
        }
        if old == Mode::Other && mode != Mode::Normal {
            return Err(
                io::Error::other("Unrecognized fan mode; select Normal in GCC first").into(),
            );
        }
        let previous_table = match curve {
            Some(proposed) => {
                self.writer()?.needs(&["SetFanIndexValue"])?;
                let existing = self.read_curve()?;
                if !safe_curve(&existing, &proposed) {
                    return Err(io::Error::other("Curve must preserve firmware slots, respect the cooling limits, and reach full speed by 85 °C").into());
                }
                Some(existing)
            }
            None => None,
        };
        settings::write_num("FanRestorePending", 1)?;
        let result = (|| {
            if let (Some(proposed), Some(existing)) = (curve, previous_table) {
                if !matches!(power::supply(), Some((1, _))) {
                    return Err(io::Error::other(
                        "AC power was removed before updating the fan curve",
                    )
                    .into());
                }
                self.set_flags(Mode::Normal)?;
                self.write_curve(existing, proposed, true)?;
                if !matches!(power::supply(), Some((1, _))) {
                    return Err(io::Error::other(
                        "AC power was removed while updating the fan curve",
                    )
                    .into());
                }
            }
            self.check_for_conflicts()?;
            self.set_flags(mode)?;
            if mode == Mode::Normal {
                settings::write_num("FanRestorePending", 0)?;
            }
            Ok::<_, Box<dyn std::error::Error>>(())
        })();
        if let Err(failure) = result {
            let recovery = (|| {
                self.restore_normal()?;
                if let Some(previous) = previous_table {
                    self.write_curve(self.read_curve()?, previous, false)?;
                }
                settings::write_num("FanRestorePending", 0)?;
                Ok::<_, Box<dyn std::error::Error>>(())
            })();
            recovery.map_err(|restore| {
                io::Error::other(format!("{failure}; restore failed: {restore}"))
            })?;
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

    fn write_curve(&self, before: Curve, after: Curve, require_ac: bool) -> Result<()> {
        for (index, (old, new)) in before.iter().zip(after).enumerate() {
            if *old == new {
                continue;
            }
            self.check_for_conflicts()?;
            if require_ac && !matches!(power::supply(), Some((1, _))) {
                return Err(
                    io::Error::other("AC power was removed while updating the fan curve").into(),
                );
            }
            self.writer()?.call(
                &self.wmi,
                "SetFanIndexValue",
                &[
                    ("Index", Variant::UI1(index as u8)),
                    ("Temperture", Variant::UI1(new.temperature)),
                    ("Value", Variant::UI1(new.duty)),
                ],
            )?;
            // FB0F reads the selected EC slot after its own 100 ms settling interval.
            // Wait for that slot to read back before writing the next one.
            let deadline = Instant::now() + Duration::from_millis(900);
            loop {
                if self.read_curve_point(index)? == new {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::other(format!(
                        "Firmware did not confirm fan slot {index}"
                    ))
                    .into());
                }
            }
        }
        if self.read_curve()? != after {
            return Err(io::Error::other("Firmware did not confirm the fan table").into());
        }
        Ok(())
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
        let (old_policy, old_limit) = read()?;
        if old_policy > 4 || !(1..=100).contains(&old_limit) {
            return Err(io::Error::other("Unrecognized battery charge configuration").into());
        }
        let policy = if percent == 100 { 0 } else { 4 };
        if (old_policy, old_limit) == (policy, percent) {
            return Ok(());
        }
        let result = (|| {
            self.write("SetChargePolicy", policy)?;
            self.write("SetChargeStop", percent)?;
            if read()? != (policy, percent) {
                return Err(io::Error::other("Firmware did not confirm the charge limit").into());
            }
            Ok(())
        })();
        if let Err(failure) = result {
            let _ = self.write("SetChargePolicy", old_policy);
            let _ = self.write("SetChargeStop", old_limit);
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

    fn charge_limit_value(&self) -> Option<u16> {
        match self.read("GetChargePolicy").ok()? {
            0 => Some(100),
            4 => self
                .read("GetChargeStop")
                .ok()
                .filter(|v| (1..=100).contains(v)),
            _ => None,
        }
    }

    fn duty(&self, method: &str) -> Option<u16> {
        let raw = self
            .read(method)
            .ok()
            .filter(|v| *v <= u16::from(MAX_DUTY))?;
        Some((raw * 100 + u16::from(MAX_DUTY) / 2) / u16::from(MAX_DUTY))
    }

    fn telemetry(&self) -> Telemetry {
        let temp = |method| self.read(method).ok().filter(|v| (1..=115).contains(v));
        let rpm = |method| {
            self.read(method)
                .ok()
                .map(u16::swap_bytes)
                .filter(|v| *v <= 10_000)
        };
        Telemetry {
            cpu: temp("getCpuTemp"),
            gpu: temp("getGpuTemp1"),
            rpm1: rpm("getRpm1"),
            rpm2: rpm("getRpm2"),
            duty1: self.duty("GetCPUFanDuty"),
            duty2: self.duty("GetGPUFanDuty"),
            mode: self.fan_state().ok().map(FanState::mode),
            boost: self.boost_enabled().ok(),
            charge: self.charge_limit_value(),
            ..Telemetry::default()
        }
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Telemetry {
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
    Probe,
    Sample,
    #[serde(skip)]
    Lighting(Option<(u8, Option<usize>)>),
    #[serde(skip)]
    RestoreLighting,
    #[serde(skip)]
    Disks,
    Curve,
    Fan(Mode, Option<Curve>),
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
        .raw_query("SELECT SMBIOSBIOSVersion FROM Win32_BIOS")
        .unwrap_or_default();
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
struct SelectedCooling(Option<Mode>);

impl SelectedCooling {
    fn record(&mut self, mode: Mode) -> Mode {
        self.0 = Some(mode);
        mode
    }

    fn if_changed(&self, actual: Mode) -> Option<Mode> {
        self.0.filter(|&selected| actual != selected)
    }
}

fn sync_cooling(f: &Firmware, saved: &SelectedCooling) -> Result<()> {
    if saved.0.is_some()
        && let Some(mode) = saved.if_changed(f.fan_state()?.mode())
    {
        if mode != Mode::Normal {
            f.authorize()?;
        }
        f.change_fan(FanRequest::Select(mode))?;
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
    boost: Option<bool>,
    charge_limit: Option<u8>,
}

impl Preferences {
    fn load() -> Self {
        Self {
            cooling: Mode::saved(),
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
            mode.save()?;
            save_curve(curve)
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
            let mut reply = if smoke || !command.can_use_helper() {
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
                    Ok(reply) => reply,
                    Err(error) => {
                        service = None;
                        let mut reply = local.run(Command::Probe);
                        if let Reply::Machine {
                            writable,
                            access,
                            reason,
                            ..
                        } = &mut reply
                        {
                            *writable = false;
                            *access = false;
                            *reason = Some(format!("OpenGCC hardware service: {error}"));
                        }
                        reply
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

fn handle(
    command: Command,
    firmware: &mut Option<Firmware>,
    profile: &mut Option<FirmwareProfile>,
    selected_cooling: &mut SelectedCooling,
) -> Result<Reply> {
    if matches!(command, Command::Probe) {
        let identity = machine()?;
        *profile = identity.profile();
        let mut reason = None;
        *firmware = if let Some(selected) = *profile {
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
        return Ok(Reply::Machine {
            label: format!("{} · BIOS {}", identity.machine.model.trim(), identity.bios),
            profile: *profile,
            capabilities: firmware
                .as_ref()
                .map(Firmware::capabilities)
                .unwrap_or_default(),
            nvidia: identity.nvidia,
            connected: firmware.is_some(),
            writable: firmware.as_ref().is_some_and(|f| f.set.is_some()),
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
            if let Some(preferred) = preferred {
                selected_cooling.0 = preferred
                    .cooling
                    .filter(|mode| Mode::SAVED_MODES.contains(mode));
                let cooling = sync_cooling(f, selected_cooling);
                let boost = preferred.boost.map(|value| f.change_boost(value));
                let charge = preferred
                    .charge_limit
                    .filter(|&value| {
                        matches!(value, 60 | 80 | 100)
                            && f.charge_limit_value() != Some(u16::from(value))
                    })
                    .map(|value| f.charge_limit(value));
                cooling?;
                if let Some(result) = boost {
                    result?;
                }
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
            return Ok(Reply::Telemetry(
                firmware
                    .as_ref()
                    .map(Firmware::telemetry)
                    .unwrap_or_default(),
            ));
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
        Command::Curve => return Ok(Reply::Curve(f.read_curve()?)),
        Command::Fan(mode, curve) => {
            if !Mode::SAVED_MODES.contains(&mode) || (mode != Mode::Curve && curve.is_some()) {
                return Err(io::Error::other("Unsupported cooling mode").into());
            }
            if mode != Mode::Normal {
                f.authorize()?;
            }
            selected_cooling
                .record(
                    f.change_fan(curve.map_or(FanRequest::Select(mode), FanRequest::EditCurve))?,
                )
                .save()?;
            if let Some(curve) = curve {
                save_curve(&curve)?;
                return Ok(Reply::CurveApplied(curve));
            }
        }
        Command::FanKey => {
            f.authorize()?;
            let mode = selected_cooling.record(f.change_fan(FanRequest::Cycle)?);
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
        Command::Safe => f.restore_owned()?,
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
        let next = |mode: Mode| mode.next_for_hotkey(true);
        assert_eq!(next(Mode::Normal), Mode::Maximum);
        assert_eq!(next(Mode::Maximum), Mode::Curve);
        assert_eq!(next(Mode::Fixed), Mode::Curve);
        assert_eq!(next(Mode::Curve), Mode::Gaming);
        assert_eq!(next(Mode::Gaming), Mode::Eco);
        assert_eq!(next(Mode::Eco), Mode::Normal);
        assert_eq!(next(Mode::Other), Mode::Normal);
        assert_eq!(Mode::Maximum.next_for_hotkey(false), Mode::Gaming);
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
    fn curve_activation_checks_one_live_table() {
        let mut curve = Curve::default();
        curve[0] = FanPoint {
            temperature: 19,
            duty: 0,
        };
        curve[1] = FanPoint {
            temperature: 75,
            duty: 226,
        };
        let mut reads = 0;
        let read = || {
            reads += 1;
            Ok(curve)
        };
        assert_eq!(
            FanRequest::Cycle.resolve(Mode::Maximum, read).unwrap(),
            (Mode::Curve, None)
        );
        assert_eq!(reads, 1);
        assert_eq!(
            FanRequest::Cycle
                .resolve(Mode::Normal, || panic!("unnecessary curve read"))
                .unwrap(),
            (Mode::Maximum, None)
        );
    }
}
