use super::{
    WM_ACPI_KEY, WM_WORK,
    devices::{self, DeviceAction, Devices},
    display, firmware, hotkeys, power, settings,
};
use crate::model::{
    Curve, FirmwareProfile, Hotkey, PowerProfile, curve_len, move_curve_point, valid_curve_edit,
};
use firmware::{Command, Mode, Reply};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{self, BufRead, Write};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Instant;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Power::*;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::w;

const REQUEST: u32 = WM_APP + 5;
const SERVICE_TIMER: usize = 90;
const WM_DEVICES: u32 = WM_APP + 7;
type DeviceRequest = (Option<u64>, DeviceAction);
type DeviceReply = (Option<u64>, DeviceAction, Result<Devices, String>);

fn device_worker(window: HWND, replies: Sender<DeviceReply>) -> Sender<DeviceRequest> {
    let (sender, commands) = mpsc::channel::<DeviceRequest>();
    let window = window as usize;
    std::thread::spawn(move || {
        for (id, action) in commands {
            let result = devices::controls(action).map_err(|error| error.to_string());
            if replies.send((id, action, result)).is_err() {
                break;
            }
            unsafe { PostMessageW(window as HWND, WM_DEVICES, 0, 0) };
        }
    });
    sender
}

fn send(value: Value) {
    let mut output = io::stdout().lock();
    let _ = writeln!(output, "{value}").and_then(|()| output.flush());
}

fn success(id: u64, data: Value) {
    send(json!({"id": id, "data": data}));
}

fn error(id: Option<u64>, message: impl ToString) {
    send(json!({"id": id, "event": "error", "error": message.to_string()}));
}

fn curve_json(curve: &Curve, len: usize) -> Value {
    json!(
        curve[..len]
            .iter()
            .map(|point| [point.temperature, point.duty])
            .collect::<Vec<_>>()
    )
}

struct Bridge {
    window: HWND,
    input: Receiver<Value>,
    commands: Sender<Command>,
    replies: Receiver<Reply>,
    pending: VecDeque<Option<u64>>,
    display: display::Display,
    events: Vec<HPOWERNOTIFY>,
    fan_keys: hotkeys::PairedEvents,
    lighting_keys: hotkeys::PairedEvents,
    wifi_key: hotkeys::WifiKey,
    device_commands: Sender<DeviceRequest>,
    brightness_commands: Sender<DeviceRequest>,
    device_replies: Receiver<DeviceReply>,
    pending_devices: usize,
    observed_brightness: Option<u8>,
    quit_id: Option<u64>,
    profile: Option<FirmwareProfile>,
    capabilities: firmware::FirmwareCapabilities,
    connected: bool,
    writable: bool,
    access: bool,
    recovered: bool,
    quitting: bool,
    smoke: bool,
    source: Option<u8>,
    display_temperature: Option<u32>,
    machine: Value,
    baseline: Option<Curve>,
    draft: Option<Curve>,
}

impl Bridge {
    fn command(&mut self, id: Option<u64>, command: Command) {
        if self.commands.send(command).is_ok() {
            self.pending.push_back(id);
        } else {
            error(id, "Hardware worker has stopped");
        }
    }

    fn device(&mut self, id: Option<u64>, action: DeviceAction) {
        let worker = if action.changes_brightness() {
            &self.brightness_commands
        } else {
            &self.device_commands
        };
        if worker.send((id, action)).is_ok() {
            self.pending_devices += 1;
        } else {
            error(id, "Windows device worker has stopped");
        }
    }

    fn publish_brightness(&mut self, value: u8) {
        if self.observed_brightness.replace(value) != Some(value) {
            send(json!({"event": "brightness", "data": {"brightness": value}}));
        }
    }

    fn receive_devices(&mut self) {
        while let Ok((id, action, result)) = self.device_replies.try_recv() {
            self.pending_devices -= 1;
            match result {
                Ok(data) => {
                    let is_brightness = action.changes_brightness();
                    let payload = if is_brightness {
                        json!({"brightness": data.brightness})
                    } else {
                        json!({"brightness": data.brightness, "volume": data.volume,
                            "muted": data.muted, "wifi": data.wifi, "bluetooth": data.bluetooth})
                    };
                    if let Some(id) = id {
                        success(id, payload);
                    } else if is_brightness {
                        if let Some(value) = data.brightness {
                            self.publish_brightness(value);
                        }
                    } else {
                        send(json!({"event": "devices", "data": payload}));
                    }
                }
                Err(message) => error(id, message),
            }
        }
        if self.quitting && self.pending_devices == 0 {
            let quit_id = self.quit_id.take();
            self.command(quit_id, Command::Quit);
        }
    }

    fn quit(&mut self, id: Option<u64>) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        if self.smoke {
            if let Some(id) = id {
                success(id, Value::Null);
            }
            unsafe { PostQuitMessage(0) };
        } else if self.pending_devices == 0 {
            self.command(id, Command::Quit);
        } else {
            self.quit_id = id;
        }
    }

    fn system_state(&self) -> Value {
        let (source, battery) = power::supply().unwrap_or((255, None));
        let (plan, values, managed, plan_id) = power::state();
        let profile = values.map(|current| {
            PowerProfile::PRESETS
                .iter()
                .position(|&preset| preset == current)
                .unwrap_or(3)
        });
        json!({"source": source, "battery": battery, "plan": plan, "plan_id": plan_id, "managed_plan": managed,
            "profile": profile, "profile_values": values.map(PowerProfile::values),
            "presets":PowerProfile::PRESETS.map(PowerProfile::values),
            "access": self.access,
            "temperature": self.display.observed(self.display_temperature),
            "conflict": self.profile.and_then(|_| firmware::conflict().ok().flatten())})
    }

    fn power_changed(&mut self) {
        let source = power::supply().map(|(source, _)| source);
        if !self.quitting && source != self.source && matches!(source, Some(0 | 1)) {
            self.command(None, Command::SyncCooling);
        }
        self.source = source;
        send(json!({"event": "system", "data": self.system_state()}));
    }

    fn safe(&mut self) {
        if !self.smoke && self.connected {
            self.command(None, Command::Safe);
        }
    }

    fn curve_state(&self) -> Value {
        let baseline_len = self.baseline.as_ref().and_then(curve_len);
        let points = self.draft.as_ref().and_then(|draft| {
            baseline_len
                .or_else(|| curve_len(draft))
                .map(|len| curve_json(draft, len))
        });
        let valid = self
            .baseline
            .zip(self.draft)
            .is_some_and(|(before, after)| valid_curve_edit(&before, &after));
        json!({"points": points, "applicable": self.capabilities.curve && self.capabilities.curve_write && valid && self.baseline != self.draft,
            "editable": baseline_len.is_some(), "valid": valid})
    }

    fn request(&mut self, request: Value) {
        let Some(id) = request["id"].as_u64() else {
            return;
        };
        let result = self.handle(id, &request);
        if let Err(message) = result {
            error(Some(id), message);
        }
    }

    fn handle(&mut self, id: u64, request: &Value) -> Result<(), Box<dyn std::error::Error>> {
        let value = &request["value"];
        let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "Invalid backend request");
        let number = || {
            value
                .as_u64()
                .and_then(|v| u8::try_from(v).ok())
                .ok_or_else(invalid)
        };
        let percent = || number().and_then(|v| (v <= 100).then_some(v).ok_or_else(invalid));
        let boolean = || value.as_bool().ok_or_else(invalid);
        let op = request["op"].as_str().ok_or_else(invalid)?;
        if self.smoke
            && !matches!(
                op,
                "state" | "probe" | "sample" | "devices" | "disks" | "curveState" | "quit"
            )
        {
            return Err(io::Error::other("Smoke-test session is read-only").into());
        }
        if self.quitting {
            return Err(io::Error::other("OpenGCC is shutting down").into());
        }
        if self.smoke && op == "devices" {
            success(id, json!({}));
            return Ok(());
        }
        let action = match op {
            "devices" => Some(DeviceAction::Read),
            "brightness" => Some(DeviceAction::Brightness(percent()?)),
            "volume" => Some(DeviceAction::Volume(percent()?)),
            "mute" => Some(DeviceAction::Mute(boolean()?)),
            "wifi" => Some(DeviceAction::Wifi(boolean()?)),
            "bluetooth" => Some(DeviceAction::Bluetooth(boolean()?)),
            _ => None,
        };
        if let Some(action) = action {
            self.device(Some(id), action);
            return Ok(());
        }
        match op {
            "state" => {
                success(
                    id,
                    json!({"machine": self.machine, "system": self.system_state()}),
                );
                return Ok(());
            }
            "cpuPolicy" => {
                success(id, power::processor_policy());
                return Ok(());
            }
            "activity" if !self.smoke => {
                std::thread::spawn(move || match super::activity::snapshot() {
                    Ok(data) => success(id, data),
                    Err(err) => error(Some(id), err),
                });
                return Ok(());
            }
            "topology" => {
                std::thread::spawn(move || match display::topology() {
                    Ok(data) => success(id, data),
                    Err(err) => error(Some(id), err),
                });
                return Ok(());
            }
            "curveState" => {
                success(id, self.curve_state());
                return Ok(());
            }
            "curveReset" => {
                self.draft = self.baseline;
                success(id, self.curve_state());
                return Ok(());
            }
            "curveEdit" => {
                let (index, temperature, duty): (usize, u8, u8) =
                    serde_json::from_value(value.clone())?;
                let before = self.baseline.as_ref().ok_or_else(invalid)?;
                let draft = self.draft.as_mut().ok_or_else(invalid)?;
                move_curve_point(before, draft, index, temperature, duty);
                success(id, self.curve_state());
                return Ok(());
            }
            "power" => {
                let values: [u32; 4] = serde_json::from_value(value.clone())?;
                let profile = PowerProfile::from_values(values).ok_or_else(invalid)?;
                power::apply(profile)?;
                success(id, self.system_state());
                return Ok(());
            }
            "powerRestore" => {
                power::restore()?;
                success(id, self.system_state());
                return Ok(());
            }
            "temperature" => {
                let temperature = value
                    .as_u64()
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(invalid)?;
                if temperature == 0 {
                    self.display.restore()?;
                } else {
                    self.display.apply(temperature)?;
                }
                self.display_temperature = Some(temperature);
                settings::write_num("Temperature", temperature)?;
                success(id, self.system_state());
                return Ok(());
            }
            _ => {}
        }
        let command = match op {
            "heartbeat" if self.connected => Command::Heartbeat,
            "probe" => Command::Probe,
            "hardwareAccess" => Command::HardwareAccess(boolean()?),
            "sample" => Command::Sample,
            "lighting" => Command::Lighting(None),
            "lightSet" => {
                let (level, palette): (u8, Option<usize>) = serde_json::from_value(value.clone())?;
                Command::Lighting(Some((level, palette)))
            }
            "disks" => Command::Disks,
            "curve" => Command::Curve,
            "curveSet" => {
                let (before, after) = self.baseline.zip(self.draft).ok_or_else(invalid)?;
                if !self.capabilities.curve
                    || !self.capabilities.curve_write
                    || before == after
                    || !valid_curve_edit(&before, &after)
                {
                    return Err(io::Error::other(
                        "The draft does not satisfy the fan table format",
                    )
                    .into());
                }
                Command::Fan(Mode::Curve, Some((before, after)))
            }
            "fan" => Command::Fan(
                match value.as_str() {
                    Some("Normal") => Mode::Normal,
                    Some("Gaming") => Mode::Gaming,
                    Some("Eco") => Mode::Eco,
                    Some("Maximum") => Mode::Maximum,
                    Some("Curve") => Mode::Curve,
                    _ => return Err(invalid().into()),
                },
                None,
            ),
            "boost" => Command::Boost(boolean()?),
            "charge" => Command::Charge(percent()?),
            "quit" => {
                self.quit(Some(id));
                return Ok(());
            }
            _ => return Err(invalid().into()),
        };
        self.command(Some(id), command);
        Ok(())
    }

    fn raw_key(&mut self, input: hotkeys::Input) {
        let Some(profile) = self.profile else { return };
        match input {
            hotkeys::Input::Vendor(
                key @ (Hotkey::BrightnessDown | Hotkey::BrightnessUp),
                usage,
            ) if profile.vendor_brightness(usage) => {
                self.key(key, hotkeys::Source::Hid);
            }
            hotkeys::Input::Vendor(Hotkey::BrightnessDown | Hotkey::BrightnessUp, _) => {}
            hotkeys::Input::Vendor(Hotkey::Wifi, _) => self.wifi_key.input(self.window, true),
            hotkeys::Input::Native(Hotkey::Wifi) => self.wifi_key.input(self.window, false),
            hotkeys::Input::Vendor(key, _) => self.key(key, hotkeys::Source::Hid),
            hotkeys::Input::Native(_) => {}
        }
    }

    fn key(&mut self, key: Hotkey, source: hotkeys::Source) {
        if self.profile.is_none() || self.smoke || self.quitting {
            return;
        }
        let now = Instant::now();
        match key {
            Hotkey::Fan if !self.fan_keys.first(source, now) => return,
            Hotkey::KeyboardLight if !self.lighting_keys.first(source, now) => return,
            _ => {}
        }
        match key {
            Hotkey::Wifi | Hotkey::BrightnessDown | Hotkey::BrightnessUp => {
                if firmware::conflict().is_ok_and(|process| process.is_none()) {
                    let action = match key {
                        Hotkey::Wifi => DeviceAction::ToggleWifi,
                        _ => DeviceAction::BrightnessStep(key == Hotkey::BrightnessUp),
                    };
                    self.device(None, action);
                }
            }
            Hotkey::Fan | Hotkey::Display
                if self.writable
                    && self.access
                    && (if key == Hotkey::Fan {
                        self.capabilities.cooling
                    } else {
                        self.capabilities.panel_off
                    }) =>
            {
                self.command(
                    None,
                    if key == Hotkey::Fan {
                        Command::FanKey
                    } else {
                        Command::DisplayOff
                    },
                );
            }
            Hotkey::Touchpad | Hotkey::Fan | Hotkey::Display => {}
            _ => send(json!({"event": "hotkey", "data": format!("{key:?}")})),
        }
    }

    fn receive(&mut self) {
        while let Ok(reply) = self.replies.try_recv() {
            let id = self.pending.pop_front().flatten();
            let (event, data) = match reply {
                Reply::Machine { label, profile, capabilities, nvidia, connected, writable, access, reason } => {
                    self.profile = profile;
                    self.capabilities = capabilities;
                    if !self.smoke {
                        unsafe {
                            if profile.is_some() && reason.as_deref().is_some_and(|s| s.starts_with("OpenGCC hardware service:")) {
                                SetTimer(self.window, SERVICE_TIMER, 8000, None);
                            } else { KillTimer(self.window, SERVICE_TIMER); }
                        }
                    }
                    self.connected = connected;
                    self.writable = writable;
                    self.access = access;
                    if self.draft.is_none() && profile.is_some() {
                        self.draft = firmware::oem_cached_curve();
                    }
                    if profile.is_some() && !self.smoke && let Err(err) = hotkeys::register(self.window) {
                        error(None, err);
                    }
                    if !connected {
                        self.baseline=None;
                        self.recovered=false;
                    }
                    if connected && !self.recovered {
                        self.recovered = true;
                        self.safe();
                        if !self.smoke && writable && access {
                            self.command(None, Command::RestorePreferences);
                            self.command(None, Command::RestoreLighting);
                        }
                    }
                    self.machine = json!({"label": label, "firmware_profile": profile, "capabilities": capabilities,
                        "maximum": capabilities.maximum, "curveQualified": capabilities.curve,
                        "protocol": 3, "maxDuty":crate::model::MAX_DUTY,
                        "nvidia": nvidia, "connected": connected, "writable": writable, "reason": reason});
                    ("machine", self.machine.clone())
                }
                Reply::Telemetry(t) => ("telemetry", json!({
                    "thermalOverride":t.thermal_override,"sampledAtMs":t.sampled_at_ms,"spinup":t.spinup,"cpu": t.cpu, "gpu": t.gpu, "rpm1": t.rpm1, "rpm2": t.rpm2, "duty1": t.duty1,
                    "duty2": t.duty2, "mode": t.mode.map(|mode| format!("{mode:?}")),
                    "boost": t.boost, "charge": t.charge, "memory": t.memory, "cpu_load": t.cpu_load
                })),
                Reply::Lighting(l) => ("lighting", json!(l.map(|l| json!({"brightness": l.brightness,
                    "rgb": l.rgb, "palette": l.palette})))),
                Reply::Disks(disks) => ("disks", json!(disks.into_iter().map(|d| {
                    let telemetry = d.telemetry.unwrap_or_default();
                    json!({
                        "name": d.friendly_name, "bytes": d.size, "health": d.health_status, "type": d.media_type,
                        "bus": d.bus_type, "firmware": d.firmware_version, "temperature": telemetry.temperature,
                        "wear": telemetry.wear, "warning":telemetry.warning, "spare":telemetry.spare,
                        "media_errors":telemetry.media_errors,"unsafe_shutdowns":telemetry.unsafe_shutdowns,
                        "warning_minutes":telemetry.warning_minutes,"critical_minutes":telemetry.critical_minutes, "power_on_hours": telemetry.power_on_hours,
                        "bytes_written": telemetry.bytes_written, "bytes_read": telemetry.bytes_read
                    })
                }).collect::<Vec<_>>())),
                Reply::Curve(curve) | Reply::CurveApplied(curve) => {
                    if curve_len(&curve).is_none() {
                        error(id, "The firmware returned an unusable fan curve");
                        continue;
                    }
                    self.baseline = Some(curve);
                    self.draft = Some(curve);
                    ("curve", self.curve_state())
                }
                Reply::FanKey(mode) => ("fanHotkey", json!(format!("{mode:?}"))),
                Reply::Access(enabled) => {
                    self.access = enabled;
                    if enabled {
                        self.command(None, Command::RestorePreferences);
                        self.command(None, Command::RestoreLighting);
                    }
                    ("system", self.system_state())
                }
                Reply::Heartbeat => ("heartbeat", Value::Null),
                Reply::Done => ("changed", Value::Null),
                Reply::Error(message) => {
                    if message.contains("external controller") || message.contains("recovery failed") || message.contains("journal") {
                        self.access=false;
                        self.writable=false;
                        self.machine["writable"]=json!(false);
                        self.machine["reason"]=json!(message);
                        send(json!({"event":"machine","data":self.machine}));
                    }
                    error(id, message);
                    if self.quitting && self.pending.is_empty() {
                        unsafe { PostQuitMessage(1) };
                    }
                    continue;
                }
                Reply::Quit => {
                    if let Err(err) = self.display.restore() {
                        error(id, err);
                    } else if let Some(id) = id {
                        success(id, Value::Null);
                    }
                    unsafe { PostQuitMessage(0) };
                    return;
                }
            };
            if let Some(id) = id {
                success(id, data.clone());
            }
            if id.is_none() || event == "machine" {
                send(json!({"event": event, "data": data}));
            }
        }
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *mut Bridge;
    if let Some(bridge) = unsafe { state.as_mut() } {
        match message {
            REQUEST => {
                while let Ok(request) = bridge.input.try_recv() {
                    bridge.request(request);
                }
                if wparam != 0 {
                    bridge.quit(None);
                }
                return 0;
            }
            WM_WORK => {
                bridge.receive();
                return 0;
            }
            WM_DEVICES => {
                bridge.receive_devices();
                return 0;
            }
            WM_INPUT => {
                if bridge.profile.is_some() && !bridge.smoke && !bridge.quitting {
                    hotkeys::raw(lparam, |input| bridge.raw_key(input));
                }
            }
            super::WM_SERVICE_LOST if !bridge.smoke && !bridge.quitting => {
                bridge.recovered = false;
                bridge.connected = false;
                bridge.access = false;
                bridge.writable = false;
                bridge.capabilities = firmware::FirmwareCapabilities::default();
                bridge.baseline = None;
                bridge.machine =
                    json!({"connected":false,"writable":false,"reason":"Service connection lost"});
                send(json!({"event":"machine","data":bridge.machine}));
                bridge.command(None, Command::Probe);
                return 0;
            }
            WM_TIMER if wparam == SERVICE_TIMER => {
                if !bridge.quitting
                    && bridge.pending.is_empty()
                    && super::hardware_helper::available()
                {
                    bridge.recovered = false;
                    bridge.command(None, Command::Probe);
                }
                return 0;
            }
            WM_TIMER if wparam == hotkeys::WIFI_TIMER => {
                for _ in 0..bridge.wifi_key.timeout(window) {
                    bridge.key(Hotkey::Wifi, hotkeys::Source::Hid);
                }
                return 0;
            }
            WM_ACPI_KEY => {
                match wparam {
                    204 => bridge.key(Hotkey::Fan, hotkeys::Source::Acpi),
                    202 => send(json!({"event": "touchpad", "data": lparam != 0})),
                    246 => bridge.key(Hotkey::KeyboardLight, hotkeys::Source::Acpi),
                    _ => {}
                }
                return 0;
            }
            WM_POWERBROADCAST if !bridge.smoke => {
                if wparam as u32 == PBT_POWERSETTINGCHANGE
                    && let Some(value) = unsafe { hotkeys::changed_brightness(lparam) }
                {
                    bridge.publish_brightness(value);
                    return 1;
                }
                match wparam as u32 {
                    PBT_APMSUSPEND => bridge.safe(),
                    PBT_APMRESUMEAUTOMATIC => {
                        bridge.recovered = false;
                        bridge.command(None, Command::Probe);
                        bridge.display.resume();
                    }
                    _ => {}
                }
                bridge.power_changed();
                return 1;
            }
            WM_DISPLAYCHANGE if !bridge.smoke => bridge.display.resume(),
            WM_ENDSESSION if wparam != 0 => bridge.safe(),
            _ => {}
        }
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

pub fn run() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["--version"] {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if args == ["--hardware-service"] {
        std::process::exit(super::hardware_helper::dispatch().map_or(1, |()| 0));
    }
    if !args.iter().any(|arg| arg == "--bridge-v3") {
        return;
    }
    let smoke = args.iter().any(|arg| arg == "--smoke-test");
    unsafe {
        // The smoke protocol accepts read-only commands and never takes cooling ownership.
        let sid = match super::hardware_helper::current_sid() {
            Ok(sid) => sid,
            Err(err) => {
                error(None, err);
                std::process::exit(2);
            }
        };
        let suffix = if smoke {
            "ReadOnlySmoke"
        } else {
            "ControlPanel"
        };
        let mutex_name = super::wide(&format!(r"Local\OpenGCC.{suffix}.{sid}"));
        let mutex = CreateMutexW(null(), 0, mutex_name.as_ptr());
        let already_running = GetLastError() == ERROR_ALREADY_EXISTS;
        if mutex.is_null() || already_running {
            error(None, "Another OpenGCC hardware backend is running");
            if !mutex.is_null() {
                CloseHandle(mutex);
            }
            std::process::exit(2);
        }
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: w!("OpenGCC.HardwareBackend"),
            ..std::mem::zeroed()
        };
        RegisterClassW(&class);
        let window = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.lpszClassName,
            null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if window.is_null() {
            error(None, io::Error::last_os_error());
            CloseHandle(mutex);
            std::process::exit(1);
        }
        let (sender, input) = mpsc::channel();
        let (commands, replies) = firmware::launch(window, smoke);
        let (device_output, device_replies) = mpsc::channel();
        let device_commands = device_worker(window, device_output.clone());
        let brightness_commands = device_worker(window, device_output);
        let mut bridge = Bridge {
            window,
            input,
            commands,
            replies,
            pending: VecDeque::from([None]),
            display: display::Display::default(),
            events: Vec::new(),
            fan_keys: hotkeys::PairedEvents::default(),
            lighting_keys: hotkeys::PairedEvents::default(),
            wifi_key: hotkeys::WifiKey::default(),
            device_commands,
            brightness_commands,
            device_replies,
            pending_devices: 0,
            observed_brightness: None,
            quit_id: None,
            profile: None,
            capabilities: firmware::FirmwareCapabilities::default(),
            connected: false,
            writable: false,
            access: false,
            recovered: false,
            quitting: false,
            smoke,
            source: power::supply().map(|(source, _)| source),
            display_temperature: Some(0),
            machine: Value::Null,
            baseline: None,
            draft: firmware::saved_curve(),
        };
        if !smoke {
            for guid in [
                &power::AC_DC_SOURCE,
                &power::PLAN_CHANGED,
                &super::GUID_BATTERY,
                &hotkeys::BRIGHTNESS_CHANGED,
            ] {
                let handle =
                    RegisterPowerSettingNotification(window, guid, DEVICE_NOTIFY_WINDOW_HANDLE);
                if handle != 0 {
                    bridge.events.push(handle);
                }
            }
            if let Some(temperature) =
                settings::read_num("Temperature").filter(|v| (5500..=7500).contains(v))
                && firmware::conflict().is_ok_and(|owner| owner.is_none())
            {
                bridge.display_temperature = match bridge.display.apply(temperature) {
                    Ok(_) => Some(temperature),
                    Err(err) => {
                        error(None, err);
                        None
                    }
                };
            }
        }
        SetWindowLongPtrW(window, GWLP_USERDATA, &mut bridge as *mut Bridge as isize);
        let window_id = window as usize;
        std::thread::spawn(move || {
            for line in io::stdin().lock().lines().map_while(Result::ok) {
                if let Ok(value) = serde_json::from_str(&line)
                    && sender.send(value).is_ok()
                {
                    PostMessageW(window_id as HWND, REQUEST, 0, 0);
                }
            }
            PostMessageW(window_id as HWND, REQUEST, 1, 0);
        });
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        for notification in bridge.events.drain(..) {
            UnregisterPowerSettingNotification(notification);
        }
        SetWindowLongPtrW(window, GWLP_USERDATA, 0);
        DestroyWindow(window);
        CloseHandle(mutex);
        std::process::exit(msg.wParam as i32);
    }
}
