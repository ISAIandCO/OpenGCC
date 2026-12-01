use serde::Deserialize;
use std::io;
use std::process::{Child, Command as ProcessCommand, Stdio};
use std::ptr::null;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, FILETIME,
    GetLastError, HWND, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetSystemTimes, INFINITE, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;
use wmi::{IWbemClassWrapper, Variant, WMIConnection};

use super::devices::{self, DeviceAction, Devices, Disk};
use super::{INSTANCE_MUTEX, WM_WORK, lighting, power, settings};
use crate::model::{
    Curve, FanPoint, MAX_DUTY, POINTS, can_activate_curve, curve_len, safe_curve, supported_model,
};

const GET: &str = "GB_WMIACPI_Get";
const SET: &str = "GB_WMIACPI_Set";

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize)]
#[serde(rename = "Win32_ComputerSystem", rename_all = "PascalCase")]
struct Machine {
    manufacturer: String,
    model: String,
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
}

impl Identity {
    fn target(&self) -> bool {
        supported_model(
            &self.machine.manufacturer,
            &self.machine.model,
            &self.bios,
            &self.cpu,
        )
    }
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

pub fn conflict() -> io::Result<Option<String>> {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    fn next_for_hotkey(self, on_ac: bool, validated_curve: bool) -> Self {
        if !on_ac {
            return if self == Self::Normal {
                Self::Eco
            } else {
                Self::Normal
            };
        }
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
        on_ac: bool,
        read_curve: impl FnOnce() -> Result<Curve>,
    ) -> Result<(Mode, Option<Curve>)> {
        match self {
            Self::Select(mode) => {
                if mode == Mode::Curve && on_ac && !can_activate_curve(&read_curve()?) {
                    return Err(io::Error::other(
                        "Stored curve does not meet the safe cooling limits",
                    )
                    .into());
                }
                Ok((mode, None))
            }
            Self::EditCurve(curve) => Ok((Mode::Curve, Some(curve))),
            Self::Cycle => {
                let valid_curve = on_ac
                    && matches!(current, Mode::Maximum | Mode::Fixed)
                    && read_curve().is_ok_and(|curve| can_activate_curve(&curve));
                Ok((current.next_for_hotkey(on_ac, valid_curve), None))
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
    fn connect() -> Result<Self> {
        let wmi = WMIConnection::with_namespace_path("ROOT\\WMI")?;
        let get = Binding::new(&wmi, GET)?;
        let set = Binding::new(&wmi, SET);
        let write_error = set.as_ref().err().map(ToString::to_string);
        Ok(Self {
            wmi,
            get,
            set: set.ok(),
            write_error,
        })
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

    fn change_boost(&self, enabled: bool) -> Result<()> {
        const GET_BOOST: &str = "GetDynamicBoostStatus";
        const SET_BOOST: &str = "SetDynamicBoostStatus";
        self.authorize()?;
        self.writer()?.needs(&[SET_BOOST])?;
        let old = self.read(GET_BOOST)?;
        let expected = u16::from(enabled);
        if old > 1 {
            return Err(io::Error::other("Unexpected Dynamic Boost status").into());
        }
        if old == expected {
            return Ok(());
        }
        self.write(SET_BOOST, u8::from(enabled))?;
        // The EC can publish the new Boost status after the WMI call returns.
        let mut observed = self.read(GET_BOOST);
        for _ in 0..7 {
            if observed.as_ref().is_ok_and(|value| *value == expected) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(75));
            observed = self.read(GET_BOOST);
        }
        if observed? != expected {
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
        self.writer()?.needs(&[
            "SetFixedFanStatus",
            "SetStepFanStatus",
            "SetAutoFanStatus",
            "SetNvThermalTarget",
        ])?;
        let on_ac = matches!(power::supply(), Some((1, _)));
        let old = self.fan_state()?.mode();
        let (mode, curve) = request.resolve(old, on_ac, || self.read_curve())?;
        if mode == Mode::Maximum {
            self.writer()?
                .needs(&["SetFixedFanSpeed", "SetGPUFanDuty"])?;
        }
        let requires_ac = matches!(mode, Mode::Maximum | Mode::Curve);
        if requires_ac && !on_ac {
            return Err(io::Error::other("This cooling mode requires AC power").into());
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
                    return Err(io::Error::other("Curve must preserve firmware slots, increase cooling, and reach full speed by 85 °C").into());
                }
                Some(existing)
            }
            None => None,
        };
        settings::write_num("FanRestorePending", 1)?;
        let result = (|| {
            if requires_ac && !matches!(power::supply(), Some((1, _))) {
                return Err(io::Error::other(
                    "AC power was removed before switching cooling modes",
                )
                .into());
            }
            if let (Some(proposed), Some(existing)) = (curve, previous_table) {
                self.set_flags(Mode::Normal)?;
                self.write_curve(existing, proposed)?;
                if !matches!(power::supply(), Some((1, _))) {
                    return Err(io::Error::other(
                        "AC power was removed while updating the fan curve",
                    )
                    .into());
                }
            }
            self.check_for_conflicts()?;
            self.set_flags(mode)?;
            if requires_ac && !matches!(power::supply(), Some((1, _))) {
                return Err(
                    io::Error::other("AC power was removed while switching cooling modes").into(),
                );
            }
            if mode == Mode::Normal {
                settings::write_num("FanRestorePending", 0)?;
            }
            Ok::<_, Box<dyn std::error::Error>>(())
        })();
        if let Err(failure) = result {
            let recovery = (|| {
                self.restore_normal()?;
                if let Some(previous) = previous_table {
                    self.write_curve(self.read_curve()?, previous)?;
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

    fn read_curve(&self) -> Result<Curve> {
        let mut table = Curve::default();
        for (index, point) in table.iter_mut().enumerate() {
            let output = self
                .get
                .call(
                    &self.wmi,
                    "GetFanIndexValue",
                    &[("Index", Variant::UI1(index as u8))],
                )?
                .ok_or_else(|| io::Error::other("Missing ACPI fan curve"))?;
            point.temperature = number(output.get_property("Temperture")?)?.try_into()?;
            point.duty = number(output.get_property("Value")?)?.try_into()?;
        }
        Ok(table)
    }

    fn write_curve(&self, before: Curve, after: Curve) -> Result<()> {
        for (index, (old, new)) in before.iter().zip(after).enumerate() {
            if *old != new {
                self.check_for_conflicts()?;
                self.writer()?.call(
                    &self.wmi,
                    "SetFanIndexValue",
                    &[
                        ("Index", Variant::UI1(index as u8)),
                        ("Temperture", Variant::UI1(new.temperature)),
                        ("Value", Variant::UI1(new.duty)),
                    ],
                )?;
                // The OEM writer lets the EC settle after each slot update.
                thread::sleep(Duration::from_millis(900));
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
        let old_policy = self.read("GetChargePolicy")?;
        let old_limit = self.read("GetChargeStop")?;
        if old_policy > 4 || !(1..=100).contains(&old_limit) {
            return Err(io::Error::other("Unrecognized battery charge configuration").into());
        }
        let policy = if percent == 100 { 0 } else { 4 };
        let result = (|| {
            self.write("SetChargeStop", percent)?;
            self.write("SetChargePolicy", policy)?;
            if self.read("GetChargePolicy")? != u16::from(policy)
                || (policy != 0 && self.read("GetChargeStop")? != u16::from(percent))
            {
                return Err(io::Error::other("Firmware did not confirm the charge limit").into());
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = self.write("SetChargeStop", old_limit as u8);
            let _ = self.write("SetChargePolicy", old_policy as u8);
        }
        result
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
            boost: self
                .read("GetDynamicBoostStatus")
                .ok()
                .and_then(|v| match v {
                    0 => Some(false),
                    1 => Some(true),
                    _ => None,
                }),
            charge: match self.read("GetChargePolicy").ok() {
                Some(0) => Some(100),
                Some(4) => self
                    .read("GetChargeStop")
                    .ok()
                    .filter(|v| (1..=100).contains(v)),
                _ => None,
            },
            ..Telemetry::default()
        }
    }
}

#[derive(Default)]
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

pub enum Command {
    Probe,
    Sample,
    System(DeviceAction),
    Lighting(Option<(u8, Option<usize>)>),
    Disks,
    Curve,
    Fan(Mode, Option<Curve>),
    FanKey,
    Boost(bool),
    Charge(u8),
    DisplayOff,
    Safe,
    Quit,
}

pub enum Reply {
    Machine {
        label: String,
        target: bool,
        connected: bool,
        writable: bool,
        reason: Option<String>,
    },
    Telemetry(Telemetry),
    System(Devices),
    Lighting(Option<lighting::Lighting>),
    Disks(Vec<Disk>),
    Curve(Curve),
    CurveApplied(Curve),
    FanKey(Mode),
    Done,
    Error(String),
    Quit,
}

fn ensure_watcher(watcher: &mut Option<Child>) -> io::Result<()> {
    if let Some(child) = watcher.as_mut()
        && child.try_wait()?.is_none()
    {
        return Ok(());
    }
    let child = ProcessCommand::new(std::env::current_exe()?)
        .args(["--watch-cooling", &std::process::id().to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    *watcher = Some(child);
    Ok(())
}

pub fn watch_cooling(pid: u32) {
    if pid == 0 || pid == std::process::id() {
        return;
    }
    let parent = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        )
    };
    if parent.is_null() {
        // The parent can exit before the child starts. In that case the recovery marker
        // and the instance mutex still decide whether the child may restore cooling.
        if unsafe { GetLastError() } != ERROR_INVALID_PARAMETER {
            return;
        }
    } else {
        let mut path = vec![0u16; 32768];
        let mut length = path.len() as u32;
        let result =
            unsafe { QueryFullProcessImageNameW(parent, 0, path.as_mut_ptr(), &mut length) };
        let matched = result != 0
            && std::env::current_exe().ok().is_some_and(|own| {
                use std::os::windows::ffi::OsStrExt;
                own.as_os_str()
                    .encode_wide()
                    .eq(path[..length as usize].iter().copied())
            });
        let exited = matched && unsafe { WaitForSingleObject(parent, INFINITE) } == WAIT_OBJECT_0;
        unsafe { CloseHandle(parent) };
        if !exited {
            return;
        }
    }
    if settings::read_num("FanRestorePending") != Some(1) {
        return;
    }
    let mutex = unsafe { CreateMutexW(null(), 0, INSTANCE_MUTEX) };
    let error = unsafe { GetLastError() };
    if mutex.is_null() {
        return;
    }
    if error != ERROR_ALREADY_EXISTS
        && let Ok(machine) = machine()
        && machine.target()
        && let Ok(firmware) = Firmware::connect()
    {
        let _ = firmware.restore_owned();
    }
    unsafe { CloseHandle(mutex) };
}

fn machine() -> Result<Identity> {
    let wmi = WMIConnection::new()?;
    let records: Vec<Machine> = wmi.query()?;
    let [machine] = records
        .try_into()
        .map_err(|_| io::Error::other("Missing system model"))?;
    let bios: Vec<Bios> = wmi.raw_query("SELECT SMBIOSBIOSVersion FROM Win32_BIOS")?;
    let cpu: Vec<Processor> = wmi.raw_query("SELECT Name FROM Win32_Processor")?;
    Ok(Identity {
        machine,
        bios: bios
            .into_iter()
            .next()
            .map(|b| b.version)
            .unwrap_or_default(),
        cpu: cpu.into_iter().next().map(|p| p.name).unwrap_or_default(),
    })
}

pub fn launch(window: HWND) -> (Sender<Command>, Receiver<Reply>) {
    let window = window as usize;
    let (to_worker, commands) = mpsc::channel();
    let (to_ui, replies) = mpsc::channel();
    thread::spawn(move || {
        let mut firmware: Option<Firmware> = None;
        let mut watcher: Option<Child> = None;
        let mut target = false;
        let mut last_cpu_sample = None;
        for command in commands {
            let quit = matches!(command, Command::Quit);
            let mut result = handle(command, &mut firmware, &mut watcher, &mut target);
            if let Ok(Reply::Telemetry(telemetry)) = &mut result {
                telemetry.cpu_load = cpu_times().and_then(|now| {
                    last_cpu_sample
                        .replace(now)
                        .and_then(|before| cpu_usage(before, now))
                });
                telemetry.memory = memory();
            }
            if settings::read_num("FanRestorePending") != Some(1)
                && let Some(mut child) = watcher.take()
            {
                let _ = child.kill();
                let _ = child.wait();
            }
            let reply = result.unwrap_or_else(|e| Reply::Error(e.to_string()));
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
    watcher: &mut Option<Child>,
    target: &mut bool,
) -> Result<Reply> {
    if matches!(command, Command::Probe) {
        let identity = machine()?;
        *target = identity.target();
        let mut reason = None;
        *firmware = if *target {
            match Firmware::connect() {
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
            target: *target,
            connected: firmware.is_some(),
            writable: firmware.as_ref().is_some_and(|f| f.set.is_some()),
            reason,
        });
    }
    if matches!(command, Command::Quit) {
        if let Some(f) = firmware {
            f.restore_owned()?;
        }
        return Ok(Reply::Quit);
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
        Command::System(action) => return Ok(Reply::System(devices::controls(action)?)),
        Command::Disks => return Ok(Reply::Disks(devices::disks()?)),
        Command::Lighting(change) => {
            if !*target {
                return Ok(Reply::Lighting(None));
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
            return Ok(Reply::Lighting(lighting::controls(change)?));
        }
        _ => {}
    }
    let f = firmware
        .as_ref()
        .ok_or_else(|| io::Error::other("AORUS ACPI WMI is unavailable"))?;
    match command {
        Command::Curve => return Ok(Reply::Curve(f.read_curve()?)),
        Command::Fan(mode, curve) => {
            if mode != Mode::Normal {
                f.authorize()?;
                ensure_watcher(watcher)?;
            }
            f.change_fan(curve.map_or(FanRequest::Select(mode), FanRequest::EditCurve))?;
            if let Some(curve) = curve {
                let bytes: Vec<_> = curve
                    .into_iter()
                    .flat_map(|p| [p.temperature, p.duty])
                    .collect();
                settings::write_bytes("UserCurve", &bytes)?;
                return Ok(Reply::CurveApplied(curve));
            }
        }
        Command::FanKey => {
            f.authorize()?;
            ensure_watcher(watcher)?;
            return Ok(Reply::FanKey(f.change_fan(FanRequest::Cycle)?));
        }
        Command::Boost(enabled) => f.change_boost(enabled)?,
        Command::Charge(percent) => f.charge_limit(percent)?,
        Command::DisplayOff => {
            f.authorize()?;
            f.write("SetBrightnessOff", 1)?;
        }
        Command::Safe => f.restore_owned()?,
        Command::Quit
        | Command::Probe
        | Command::Sample
        | Command::System(_)
        | Command::Disks
        | Command::Lighting(_) => unreachable!(),
    }
    Ok(Reply::Done)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let next = |mode: Mode| mode.next_for_hotkey(true, true);
        assert_eq!(next(Mode::Normal), Mode::Maximum);
        assert_eq!(next(Mode::Maximum), Mode::Curve);
        assert_eq!(next(Mode::Fixed), Mode::Curve);
        assert_eq!(next(Mode::Curve), Mode::Gaming);
        assert_eq!(next(Mode::Gaming), Mode::Eco);
        assert_eq!(next(Mode::Eco), Mode::Normal);
        assert_eq!(next(Mode::Other), Mode::Normal);
        assert_eq!(Mode::Maximum.next_for_hotkey(true, false), Mode::Gaming);
        assert_eq!(Mode::Normal.next_for_hotkey(false, true), Mode::Eco);
        assert_eq!(Mode::Eco.next_for_hotkey(false, true), Mode::Normal);
        assert_eq!(Mode::Fixed.next_for_hotkey(false, true), Mode::Normal);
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
            FanRequest::Cycle
                .resolve(Mode::Maximum, true, read)
                .unwrap(),
            (Mode::Curve, None)
        );
        assert_eq!(reads, 1);
        assert_eq!(
            FanRequest::Cycle
                .resolve(Mode::Maximum, false, || panic!("EC table read on battery"))
                .unwrap(),
            (Mode::Normal, None)
        );
    }
}
