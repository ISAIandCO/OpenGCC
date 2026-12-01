use super::{
    INSTANCE_MUTEX, WM_ACPI_KEY, WM_WORK, devices::DeviceAction, display, firmware, hotkeys, power,
    settings,
};
use crate::model::{Curve, Hotkey, PowerProfile, curve_len, move_curve_point, safe_curve};
use firmware::{Command, Mode, Reply};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{self, BufRead, Write};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Power::*;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::w;

const REQUEST: u32 = WM_APP + 5;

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

fn curve_json(curve: Curve) -> Value {
    json!(curve_len(&curve).map(|len| {
        curve[..len]
            .iter()
            .map(|point| [point.temperature, point.duty])
            .collect::<Vec<_>>()
    }))
}

struct Bridge {
    window: HWND,
    input: Receiver<Value>,
    commands: Sender<Command>,
    replies: Receiver<Reply>,
    pending: VecDeque<Option<u64>>,
    display: display::Display,
    event_stop: Option<futures::channel::oneshot::Sender<()>>,
    events: Vec<HPOWERNOTIFY>,
    keys: [Option<Instant>; 8],
    device_keys: hotkeys::DeviceKeys,
    target: bool,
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

    fn system_state(&self) -> Value {
        let (source, battery) = power::supply().unwrap_or((255, None));
        let profile = settings::read_num("Profile").unwrap_or(0).min(3) as usize;
        let values = PowerProfile::PRESETS
            .get(profile)
            .copied()
            .or_else(|| {
                PowerProfile::from_values(settings::read_bytes::<4>("CustomPower")?.map(u32::from))
            })
            .unwrap_or(PowerProfile::PRESETS[0]);
        json!({"source": source, "battery": battery, "plan": power::active_name().ok(),
            "profile": profile, "profile_values": values.values(),
            "access": self.access,
            "temperature": self.display_temperature,
            "conflict": self.target.then(|| firmware::conflict().ok().flatten()).flatten()})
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
        let applicable = self
            .baseline
            .zip(self.draft)
            .is_some_and(|(before, after)| before != after && safe_curve(&before, &after));
        json!({"points": self.draft.map(curve_json), "applicable": applicable,
            "editable": self.baseline.is_some()})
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
        match op {
            "state" => {
                success(
                    id,
                    json!({"machine": self.machine, "system": self.system_state()}),
                );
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
                let preset = PowerProfile::PRESETS
                    .iter()
                    .position(|item| *item == profile)
                    .unwrap_or(3);
                if preset == 3 {
                    settings::write_bytes("CustomPower", &values.map(|n| n as u8))?;
                }
                settings::write_num("Profile", preset as u32)?;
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
            "probe" => Command::Probe,
            "helperConnect" => {
                let (pid, nonce) = serde_json::from_value(value.clone())?;
                self.recovered = false;
                Command::AttachHelper(pid, nonce)
            }
            "hardwareAccess" => Command::HardwareAccess(boolean()?),
            "sample" => Command::Sample,
            "devices" => Command::System(DeviceAction::Read),
            "brightness" => Command::System(DeviceAction::Brightness(percent()?)),
            "volume" => Command::System(DeviceAction::Volume(percent()?)),
            "mute" => Command::System(DeviceAction::Mute(boolean()?)),
            "wifi" => Command::System(DeviceAction::Wifi(boolean()?)),
            "bluetooth" => Command::System(DeviceAction::Bluetooth(boolean()?)),
            "lighting" => Command::Lighting(None),
            "lightSet" => {
                let (level, palette): (u8, Option<usize>) = serde_json::from_value(value.clone())?;
                Command::Lighting(Some((level, palette)))
            }
            "disks" => Command::Disks,
            "curve" => Command::Curve,
            "curveSet" => {
                let (before, after) = self.baseline.zip(self.draft).ok_or_else(invalid)?;
                if before == after || !safe_curve(&before, &after) {
                    return Err(
                        io::Error::other("The draft does not satisfy the cooling limits").into(),
                    );
                }
                Command::Fan(Mode::Curve, Some(after))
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
                self.quitting = true;
                if self.smoke {
                    success(id, Value::Null);
                    unsafe { PostQuitMessage(0) };
                    return Ok(());
                }
                Command::Quit
            }
            _ => return Err(invalid().into()),
        };
        self.command(Some(id), command);
        Ok(())
    }

    fn key(&mut self, key: Hotkey) {
        if !self.target || self.smoke || self.quitting {
            return;
        }
        let now = Instant::now();
        if self.keys[key as usize]
            .is_some_and(|last| now.duration_since(last) < Duration::from_millis(300))
        {
            return;
        }
        self.keys[key as usize] = Some(now);
        match key {
            Hotkey::Wifi | Hotkey::BrightnessDown | Hotkey::BrightnessUp
                if firmware::conflict().is_ok_and(|process| process.is_none()) =>
            {
                let action = if key == Hotkey::Wifi {
                    DeviceAction::ToggleWifi
                } else {
                    DeviceAction::BrightnessStep(key == Hotkey::BrightnessUp)
                };
                self.command(None, Command::System(action));
            }
            Hotkey::Fan | Hotkey::Display
                if self.writable
                    && self.access
                    && firmware::conflict().is_ok_and(|process| process.is_none()) =>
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
            _ => send(json!({"event": "hotkey", "data": format!("{key:?}")})),
        }
    }

    fn receive(&mut self) {
        while let Ok(reply) = self.replies.try_recv() {
            let id = self.pending.pop_front().flatten();
            let (event, data) = match reply {
                Reply::Machine { label, target, connected, writable, access, reason } => {
                    self.target = target;
                    self.connected = connected;
                    self.writable = writable;
                    self.access = access;
                    if self.draft.is_none() && target {
                        self.draft = firmware::oem_cached_curve();
                    }
                    if let Some(stop) = self.event_stop.take() {
                        let _ = stop.send(());
                    }
                    if target && !self.smoke {
                        if let Err(err) = hotkeys::register(self.window) {
                            error(None, err);
                        }
                        self.event_stop = connected.then(|| hotkeys::subscribe(self.window));
                    }
                    if connected && !self.recovered {
                        self.recovered = true;
                        self.safe();
                        if !self.smoke && writable && access {
                            self.command(None, Command::RestorePreferences);
                            self.command(None, Command::RestoreLighting);
                        }
                    }
                    self.machine = json!({"label": label, "target": target, "connected": connected,
                        "writable": writable, "reason": reason});
                    ("machine", self.machine.clone())
                }
                Reply::Telemetry(t) => ("telemetry", json!({
                    "cpu": t.cpu, "gpu": t.gpu, "rpm1": t.rpm1, "rpm2": t.rpm2, "duty1": t.duty1,
                    "duty2": t.duty2, "mode": t.mode.map(|mode| format!("{mode:?}")),
                    "boost": t.boost, "charge": t.charge, "memory": t.memory, "cpu_load": t.cpu_load
                })),
                Reply::System(d) => ("devices", json!({"brightness": d.brightness, "volume": d.volume,
                    "muted": d.muted, "wifi": d.wifi, "bluetooth": d.bluetooth})),
                Reply::Lighting(l) => ("lighting", json!(l.map(|l| json!({"brightness": l.brightness,
                    "rgb": l.rgb, "palette": l.palette})))),
                Reply::Disks(disks) => ("disks", json!(disks.into_iter().map(|d| {
                    let telemetry = d.telemetry.unwrap_or_default();
                    json!({
                        "name": d.friendly_name, "bytes": d.size, "health": d.health_status, "type": d.media_type,
                        "bus": d.bus_type, "firmware": d.firmware_version, "temperature": telemetry.temperature,
                        "wear": telemetry.wear, "power_on_hours": telemetry.power_on_hours,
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
                Reply::Done => ("changed", Value::Null),
                Reply::Error(message) => {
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
                if wparam != 0 && !bridge.quitting {
                    if bridge.smoke {
                        unsafe { PostQuitMessage(0) };
                    } else {
                        bridge.quitting = true;
                        bridge.command(None, Command::Quit);
                    }
                }
                return 0;
            }
            WM_WORK => {
                bridge.receive();
                return 0;
            }
            WM_INPUT => {
                if bridge.target
                    && !bridge.smoke
                    && !bridge.quitting
                    && let Some(input) = hotkeys::raw(lparam)
                    && let Some(key) = bridge.device_keys.input(window, input)
                {
                    bridge.key(key);
                }
            }
            WM_TIMER => {
                if let Some(key) = bridge.device_keys.timeout(window, wparam) {
                    bridge.key(key);
                }
            }
            WM_ACPI_KEY => {
                match wparam {
                    204 => bridge.key(Hotkey::Fan),
                    202 => send(json!({"event": "touchpad", "data": lparam != 0})),
                    246 => bridge.key(Hotkey::KeyboardLight),
                    _ => {}
                }
                return 0;
            }
            WM_POWERBROADCAST if !bridge.smoke => {
                if wparam as u32 == PBT_POWERSETTINGCHANGE
                    && let Some(value) = unsafe { hotkeys::changed_brightness(lparam) }
                {
                    if let Some(key) = bridge.device_keys.brightness(window, value) {
                        send(json!({"event": "hotkey", "data": format!("{key:?}")}));
                    }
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
    if let [argument, sid, nonce] = args.as_slice()
        && argument == "--hardware-helper"
    {
        std::process::exit(super::hardware_helper::serve(sid, nonce).map_or(1, |()| 0));
    }
    if let [arg, pid] = args.as_slice()
        && arg == "--watch-cooling"
    {
        if let Ok(pid) = pid.parse() {
            firmware::watch_cooling(pid);
        }
        return;
    }
    if !args.iter().any(|arg| arg == "--bridge") {
        return;
    }
    let smoke = args.iter().any(|arg| arg == "--smoke-test");
    unsafe {
        // The smoke protocol accepts read-only commands and never takes cooling ownership.
        let mutex_name = if smoke {
            w!("Local\\OpenGCC.ReadOnlySmoke")
        } else {
            INSTANCE_MUTEX
        };
        let mutex = CreateMutexW(null(), 0, mutex_name);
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
        let (commands, replies) = firmware::launch(window);
        let mut bridge = Bridge {
            window,
            input,
            commands,
            replies,
            pending: VecDeque::from([None]),
            display: display::Display::default(),
            event_stop: None,
            events: Vec::new(),
            keys: [None; 8],
            device_keys: hotkeys::DeviceKeys::default(),
            target: false,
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
        if let Some(stop) = bridge.event_stop.take() {
            let _ = stop.send(());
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
