mod curve;
mod devices;
mod display;
mod firmware;
mod hotkeys;
mod lighting;
mod power;
mod settings;
mod ui;

use std::cell::{Cell, RefCell};
use std::io;
use std::ptr::{null, null_mut};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Power::*;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, ReleaseCapture, SetCapture, SetFocus,
};
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::{PCWSTR, w};

use crate::model::{Hotkey, PowerProfile, TEMPERATURES};
use devices::{DeviceAction, Devices, Disk};
use firmware::{Command, Mode, Reply, Telemetry};
use ui::*;

const CLASS: PCWSTR = w!("OpenGCC.ControlPanel");
const INSTANCE_MUTEX: PCWSTR = w!("Local\\OpenGCC.ControlPanel");
const WM_WORK: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
const WM_ACPI_KEY: u32 = WM_APP + 3;
const WM_SHOW_APP: u32 = WM_APP + 4;
const TELEMETRY_TIMER: usize = 1;
const SMOKE_TIMER: usize = 2;
const SHUTDOWN_TIMER: usize = 3;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn check(status: u32) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}
fn set_text(window: HWND, value: &str) {
    unsafe { SetWindowTextW(window, wide(value).as_ptr()) };
}
fn get_text(window: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(window) }.clamp(0, 1024);
    let mut buffer = vec![0u16; len as usize + 1];
    let actual = unsafe { GetWindowTextW(window, buffer.as_mut_ptr(), len + 1) }.max(0);
    String::from_utf16_lossy(&buffer[..actual as usize])
}
fn index(window: HWND) -> Option<usize> {
    let n = unsafe { SendMessageW(window, CB_GETCURSEL, 0, 0) };
    (n >= 0).then_some(n as usize)
}
fn select(window: HWND, n: Option<usize>) {
    unsafe { SendMessageW(window, CB_SETCURSEL, n.unwrap_or(usize::MAX), 0) };
}
fn value_checked(window: HWND) -> bool {
    unsafe { SendMessageW(window, BM_GETCHECK, 0, 0) == 1 }
}
fn set_checked(window: HWND, checked: bool) {
    unsafe { SendMessageW(window, BM_SETCHECK, usize::from(checked), 0) };
}

fn localized(ru: bool, english: &'static str, russian: &'static str) -> &'static str {
    if ru { russian } else { english }
}

struct App {
    parent: HWND,
    ctl: Controls,
    theme: Theme,
    page: Page,
    ru: bool,
    minimized: bool,
    quitting: bool,
    smoke: bool,
    target: bool,
    connected: bool,
    writable: bool,
    busy: bool,
    sampling: bool,
    had_supply: Option<u8>,
    telemetry: Option<Telemetry>,
    detected: String,
    reason: Option<String>,
    blocking_process: Option<String>,
    devices: Devices,
    lighting: Option<lighting::Lighting>,
    disks: Option<Vec<Disk>>,
    curve: curve::Editor,
    display: display::Display,
    commands: Sender<Command>,
    replies: Receiver<Reply>,
    event_stop: Option<futures::channel::oneshot::Sender<()>>,
    last_key: [Option<Instant>; 8],
    pending_key: Option<Command>,
    pending_color: bool,
    tray: NOTIFYICONDATAW,
    taskbar_message: u32,
    power_events: Vec<HPOWERNOTIFY>,
}

impl App {
    fn new(parent: HWND, minimized: bool, smoke: bool) -> Self {
        let ru = settings::read_num("Russian") == Some(1);
        let theme = Theme::new(layout_scale());
        let ctl = Controls::build(parent, &theme, ru);
        let (commands, replies) = firmware::launch(parent);
        let mut tray: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        tray.cbSize = size_of_val(&tray) as u32;
        tray.hWnd = parent;
        tray.uID = 1;
        tray.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        tray.uCallbackMessage = WM_TRAY;
        tray.hIcon = unsafe { LoadIconW(null_mut(), IDI_APPLICATION) };
        copy_utf16(&mut tray.szTip, "OpenGCC");
        let taskbar_message = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        let mut power_events = Vec::new();
        if !smoke {
            unsafe { Shell_NotifyIconW(NIM_ADD, &tray) };
            for id in [&power::AC_DC_SOURCE, &power::PLAN_CHANGED, &GUID_BATTERY] {
                let handle = unsafe {
                    RegisterPowerSettingNotification(parent, id, DEVICE_NOTIFY_WINDOW_HANDLE)
                };
                if handle != 0 {
                    power_events.push(handle);
                }
            }
        }
        let app = Self {
            parent,
            ctl,
            theme,
            page: Page::General,
            ru,
            minimized,
            quitting: false,
            smoke,
            target: false,
            connected: false,
            writable: false,
            busy: false,
            sampling: false,
            had_supply: None,
            telemetry: None,
            detected: String::new(),
            reason: None,
            blocking_process: None,
            devices: Devices::default(),
            lighting: None,
            disks: None,
            curve: curve::Editor::from_saved(firmware::saved_curve()),
            display: display::Display::default(),
            commands,
            replies,
            event_stop: None,
            last_key: [None; 8],
            pending_key: None,
            pending_color: !smoke,
            tray,
            taskbar_message,
            power_events,
        };
        app.restore_controls();
        app.ctl.show(app.page);
        app
    }

    fn lang(&self, en: &'static str, ru: &'static str) -> &'static str {
        localized(self.ru, en, ru)
    }
    fn status(&self, message: &str) {
        set_text(self.ctl.status, message)
    }
    fn close_to_tray(&mut self, hide: bool) {
        self.minimized = hide;
        if hide {
            unsafe { ShowWindow(self.parent, SW_HIDE) };
            self.refresh_timer();
        } else {
            unsafe {
                ShowWindow(self.parent, SW_RESTORE);
                SetForegroundWindow(self.parent);
            }
            self.refresh_page();
        }
    }

    fn refresh_timer(&self) {
        unsafe { KillTimer(self.parent, TELEMETRY_TIMER) };
        if self.connected
            && !self.minimized
            && !self.quitting
            && matches!(self.page, Page::Dashboard | Page::Cooling)
        {
            unsafe { SetTimer(self.parent, TELEMETRY_TIMER, 3000, None) };
        }
    }
    fn sample(&mut self) {
        if self.connected && !self.sampling && !self.busy && !self.quitting {
            self.sampling = self.commands.send(Command::Sample).is_ok();
        }
    }

    fn settings_button(&self, id: u16) -> HWND {
        unsafe { GetDlgItem(self.parent, i32::from(id)) }
    }
    fn restore_controls(&self) {
        let profile = settings::read_num("Profile")
            .filter(|p| *p < 4)
            .unwrap_or(0) as usize;
        select(self.ctl.profile, Some(profile));
        self.load_profile(profile);
        let color = settings::read_num("Temperature")
            .filter(|v| (5500..=7500).contains(v))
            .unwrap_or(6500);
        select(
            self.ctl.color_combo,
            Some(
                TEMPERATURES[..4]
                    .iter()
                    .position(|v| *v == color)
                    .unwrap_or(4),
            ),
        );
        set_text(self.ctl.temp, &color.to_string());
        select(self.settings_button(LANGUAGE), Some(usize::from(self.ru)));
        set_checked(
            self.settings_button(AUTOSTART),
            settings::autostart_active(),
        );
        set_checked(
            self.settings_button(WRITE_ACCESS),
            settings::read_num("HardwareControl") == Some(1),
        );
        set_checked(
            self.settings_button(OSD),
            settings::read_num("FanOsd") != Some(0),
        );
        self.update_availability();
        self.show_telemetry();
        self.show_devices();
        self.show_disks();
        self.show_lighting();
    }

    fn writer_enabled(&self) -> bool {
        self.writable
            && self.blocking_process.is_none()
            && value_checked(self.settings_button(WRITE_ACCESS))
    }

    fn enable(&self, id: u16, enabled: bool) {
        unsafe {
            EnableWindow(self.settings_button(id), enabled.into());
        }
    }

    fn update_availability(&self) {
        let enabled = self.writer_enabled() && !self.busy;
        self.enable(WRITE_ACCESS, self.target);
        let lighting = self.target && self.blocking_process.is_none() && !self.busy;
        self.enable(RGB_REFRESH, lighting);
        let lighting_write = lighting
            && self.lighting.is_some()
            && value_checked(self.settings_button(WRITE_ACCESS));
        self.enable(RGB_BRIGHTNESS, lighting_write);
        self.enable(RGB_APPLY, lighting_write);
        self.enable(
            RGB_COLOR,
            lighting_write && self.lighting.is_some_and(|s| s.rgb),
        );
        for id in FAN_PRESET..FAN_PRESET + 4 {
            self.enable(id, enabled);
        }
        self.enable(CURVE_READ, self.connected && !self.busy);
        self.enable(GRAPH_RESET, self.curve.loaded());
        self.enable(CURVE_APPLY, enabled && self.curve.applicable().is_some());
        self.enable(
            BOOST,
            enabled && self.telemetry.as_ref().is_some_and(|s| s.boost.is_some()),
        );
        self.enable(
            CHARGE,
            enabled && self.telemetry.as_ref().is_some_and(|s| s.charge.is_some()),
        );
        for (id, available) in [
            (DISPLAY_LEVEL, self.devices.brightness.is_some()),
            (AUDIO_LEVEL, self.devices.volume.is_some()),
            (MUTE, self.devices.muted.is_some()),
            (WIFI, self.devices.wifi.is_some()),
            (BLUETOOTH, self.devices.bluetooth.is_some()),
        ] {
            self.enable(id, available && !self.busy);
        }
    }

    fn show_devices(&self) {
        let text = |value: Option<u8>| value.map(|v| format!("{v}%")).unwrap_or_else(|| "—".into());
        set_text(self.ctl.brightness_status, &text(self.devices.brightness));
        set_text(self.ctl.audio_status, &text(self.devices.volume));
        for (id, value) in [
            (DISPLAY_LEVEL, self.devices.brightness),
            (AUDIO_LEVEL, self.devices.volume),
        ] {
            if let Some(value) = value {
                unsafe {
                    SendMessageW(self.settings_button(id), TBM_SETPOS, 1, value.into());
                }
            }
        }
        let state = |state: Option<bool>| match state {
            Some(true) => self.lang("On", "Вкл."),
            Some(false) => self.lang("Off", "Выкл."),
            None => "—",
        };
        set_text(
            self.settings_button(WIFI),
            &format!("Wi-Fi · {}", state(self.devices.wifi)),
        );
        set_text(
            self.settings_button(BLUETOOTH),
            &format!("Bluetooth · {}", state(self.devices.bluetooth)),
        );
        set_text(
            self.settings_button(MUTE),
            if self.devices.muted == Some(true) {
                self.lang("Unmute", "Включить звук")
            } else {
                self.lang("Mute", "Выключить звук")
            },
        );
    }

    fn show_disks(&self) {
        let Some(disks) = &self.disks else {
            set_text(
                self.ctl.disks,
                self.lang(
                    "Click Refresh to query Windows storage.",
                    "Нажмите «Обновить», чтобы получить данные Windows.",
                ),
            );
            return;
        };
        let report = disks
            .iter()
            .map(|disk| {
                let kind = match disk.media_type {
                    4 => "SSD",
                    3 => "HDD",
                    _ => "—",
                };
                let health = match disk.health_status {
                    0 => self.lang("Healthy", "Исправен"),
                    1 => self.lang("Warning", "Предупреждение"),
                    2 => self.lang("Unhealthy", "Ошибка"),
                    _ => self.lang("Unknown", "Неизвестно"),
                };
                format!(
                    "{}\r\n{} · {:.1} {} · {}",
                    disk.friendly_name,
                    kind,
                    disk.size as f64 / 1073741824.0,
                    self.lang("GiB", "ГиБ"),
                    health
                )
            })
            .collect::<Vec<_>>()
            .join("\r\n\r\n");
        set_text(
            self.ctl.disks,
            if report.is_empty() {
                self.lang(
                    "No physical drives reported.",
                    "Windows не вернула список накопителей.",
                )
            } else {
                &report
            },
        );
    }

    fn show_lighting(&self) {
        let status = if let Some(lighting) = self.lighting {
            unsafe {
                SendMessageW(
                    self.settings_button(RGB_BRIGHTNESS),
                    TBM_SETPOS,
                    1,
                    lighting.brightness.into(),
                );
            }
            let kind = if lighting.rgb {
                self.lang("RGB controller", "Контроллер RGB")
            } else {
                self.lang("White backlight controller", "Контроллер белой подсветки")
            };
            let palette = [
                self.lang("White", "Белый"),
                self.lang("Red", "Красный"),
                self.lang("Green", "Зелёный"),
                self.lang("Blue", "Синий"),
                self.lang("Purple", "Фиолетовый"),
            ];
            let effect = lighting.palette.and_then(|n| palette.get(n).copied());
            let mut result = format!("{kind} · {}%", lighting.brightness);
            if let Some(color) = effect {
                result.push_str(" · ");
                result.push_str(color);
            }
            result
        } else if let Some(process) = &self.blocking_process {
            format!(
                "{} · {process}",
                self.lang(
                    "Close GCC to access the keyboard",
                    "Закройте GCC для доступа к клавиатуре"
                )
            )
        } else {
            self.lang(
                "No compatible keyboard controller detected.",
                "Совместимый контроллер клавиатуры не обнаружен.",
            )
            .into()
        };
        select(self.settings_button(RGB_COLOR), Some(0));
        set_text(self.ctl.lighting_status, &status);
    }

    fn update_graph_status(&self) {
        let text = if let Some((t, duty)) = self.curve.status() {
            format!("{t} °C · {duty}%")
        } else if self.curve.loaded() {
            self.lang(
                "Drag the points to edit. Full speed is required by 85 °C.",
                "Перетащите точки. Полная скорость нужна к 85 °C.",
            )
            .into()
        } else {
            self.lang(
                "Read the curve from firmware to edit it.",
                "Считайте кривую из прошивки для редактирования.",
            )
            .into()
        };
        set_text(self.ctl.graph_status, &text);
    }

    fn redraw(&self) {
        unsafe {
            InvalidateRect(self.parent, null(), 0);
        }
    }

    fn select_page(&mut self, page: Page) {
        self.page = page;
        let (en, ru) = page.label();
        set_text(self.ctl.page_title, self.lang(en, ru));
        self.ctl.show(page);
        for i in 0..Page::ALL.len() {
            unsafe {
                InvalidateRect(self.settings_button(NAV_FIRST + i as u16), null(), 0);
            }
        }
        self.redraw();
        self.refresh_page();
    }

    fn refresh_page(&mut self) {
        self.refresh_timer();
        if self.smoke || self.minimized {
            return;
        }
        self.sample();
        match self.page {
            Page::General => self.command(Command::System(DeviceAction::Read)),
            Page::Cooling if self.connected && !self.curve.loaded() => self.command(Command::Curve),
            Page::Lighting if self.target && self.blocking_process.is_none() => {
                self.command(Command::Lighting(None))
            }
            Page::Disks if self.disks.is_none() => self.command(Command::Disks),
            _ => {}
        }
    }

    fn load_profile(&self, n: usize) {
        let profile = PowerProfile::PRESETS.get(n).copied().unwrap_or_else(|| {
            let values = settings::read_bytes::<4>("CustomPower").unwrap_or([100, 100, 40, 70]);
            PowerProfile::from_values(values.map(u32::from)).unwrap_or(PowerProfile::PRESETS[0])
        });
        for (window, value) in self.ctl.numbers.into_iter().zip(profile.values()) {
            set_text(window, &value.to_string());
        }
    }

    fn power_status(&mut self) {
        if let Some((source, battery)) = power::supply() {
            if source != 1
                && self.had_supply == Some(1)
                && self.connected
                && settings::read_num("FanRestorePending") == Some(1)
            {
                let _ = self.commands.send(Command::Safe);
            }
            self.had_supply = Some(source);
            let name = match source {
                1 => self.lang("AC power", "Питание от сети"),
                0 => self.lang("Battery power", "Питание от аккумулятора"),
                _ => self.lang("Power source unknown", "Источник питания неизвестен"),
            };
            let text = battery
                .map(|level| format!("{name} · {level}%"))
                .unwrap_or_else(|| name.into());
            set_text(self.ctl.supply, &text);
        }
        if let Ok(name) = power::active_name() {
            let active_label = self.lang("Active plan", "Активный план");
            set_text(self.ctl.power_actual, &format!("{active_label} · {name}"));
        }
    }

    fn mode_name(&self, mode: Mode) -> &'static str {
        match mode {
            Mode::Normal => self.lang("Normal", "Обычный"),
            Mode::Gaming => self.lang("Gaming", "Игровой"),
            Mode::Eco => self.lang("Eco", "Экономичный"),
            Mode::Maximum => self.lang("Maximum", "Максимум"),
            Mode::Curve => self.lang("Custom curve", "Своя кривая"),
            Mode::Fixed => self.lang("Fixed duty", "Фиксированные обороты"),
            Mode::Other => self.lang("Other firmware mode", "Другой режим прошивки"),
        }
    }

    fn show_telemetry(&self) {
        if !self.detected.is_empty() {
            set_text(self.ctl.machine, &self.detected);
        }
        let connection = if self.writable {
            self.lang(
                "Gigabyte ACPI WMI is available",
                "Gigabyte ACPI WMI доступен",
            )
        } else if self.connected {
            self.lang(
                "Gigabyte ACPI WMI is read-only",
                "Gigabyte ACPI WMI доступен для чтения",
            )
        } else if self.target {
            self.lang(
                "Gigabyte ACPI WMI is unavailable",
                "Gigabyte ACPI WMI недоступен",
            )
        } else if !self.detected.is_empty() {
            self.lang(
                "Model outside the supported SE4 firmware family",
                "Модель не относится к поддерживаемому семейству SE4",
            )
        } else {
            self.lang("Checking firmware…", "Проверка прошивки…")
        };
        set_text(self.ctl.firmware, connection);
        let detail = if let Some(process) = &self.blocking_process {
            format!(
                "{} ({process})",
                self.lang(
                    "Close the other cooling utility to enable writes.",
                    "Закройте другую программу управления, чтобы разблокировать запись."
                )
            )
        } else if let Some(reason) = &self.reason {
            reason.clone()
        } else if self.writable && !self.writer_enabled() {
            self.lang(
                "Activate hardware control in Settings.",
                "Разрешите аппаратное управление в настройках.",
            )
            .into()
        } else {
            String::new()
        };
        set_text(self.ctl.detail, &detail);
        let sample = self.telemetry.as_ref();
        let rpm = self.lang("RPM", "об/мин");
        let text = |n: Option<u16>, unit: &str| {
            n.map(|v| format!("{v} {unit}"))
                .unwrap_or_else(|| "—".into())
        };
        let values = [
            text(sample.and_then(|s| s.cpu), "°C"),
            text(sample.and_then(|s| s.gpu), "°C"),
            text(
                power::supply().and_then(|(_, level)| level.map(u16::from)),
                "%",
            ),
            text(sample.and_then(|s| s.rpm1), rpm),
            text(sample.and_then(|s| s.rpm2), rpm),
            text(memory(), "%"),
        ];
        for (label, value) in self.ctl.dashboard.into_iter().zip(&values) {
            set_text(label, value);
        }
        let mode = sample
            .and_then(|s| s.mode)
            .map(|mode| self.mode_name(mode))
            .unwrap_or("—");
        let cooling = if let Some(s) = sample {
            let duty = |v: Option<u16>| {
                v.map(|value| format!("{value}%"))
                    .unwrap_or_else(|| "—".into())
            };
            format!(
                "{mode}\r\nCPU {}   GPU {}\r\n1 · {} · {}\r\n2 · {} · {}",
                values[0],
                values[1],
                values[3],
                duty(s.duty1),
                values[4],
                duty(s.duty2)
            )
        } else {
            connection.into()
        };
        set_text(self.ctl.cooling_status, &cooling);
        if !self.busy {
            select(
                self.ctl.boost,
                sample.and_then(|s| s.boost).map(usize::from),
            );
            select(
                self.ctl.charge,
                sample
                    .and_then(|s| s.charge)
                    .and_then(|level| [100, 80, 60].iter().position(|&v| v == level)),
            );
        }
        for id in FAN_PRESET..FAN_PRESET + 4 {
            unsafe {
                InvalidateRect(self.settings_button(id), null(), 0);
            }
        }
    }

    fn slider(&mut self, id: u16, notification: u16) {
        let value =
            unsafe { SendMessageW(self.settings_button(id), TBM_GETPOS, 0, 0) }.clamp(0, 100) as u8;
        let (label, action) = match id {
            DISPLAY_LEVEL => (self.ctl.brightness_status, DeviceAction::Brightness(value)),
            AUDIO_LEVEL => (self.ctl.audio_status, DeviceAction::Volume(value)),
            _ => return,
        };
        set_text(label, &format!("{value}%"));
        if matches!(u32::from(notification), TB_ENDTRACK | TB_THUMBPOSITION)
            && !self.quitting
            && !self.smoke
        {
            self.command(Command::System(action));
        }
    }

    fn open(&self, target: &str) -> io::Result<&'static str> {
        let result = unsafe {
            ShellExecuteW(
                self.parent,
                null(),
                wide(target).as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            )
        } as isize;
        if result <= 32 {
            Err(io::Error::other(format!("Windows shell returned {result}")))
        } else {
            Ok(self.lang("Opened system controls.", "Открыты системные настройки."))
        }
    }

    fn command(&mut self, command: Command) {
        if self.busy || self.quitting {
            return;
        }
        if self.commands.send(command).is_ok() {
            self.busy = true;
            self.update_availability();
        }
    }

    fn hotkey_command(&mut self, command: Command) {
        if self.busy {
            self.pending_key = Some(command);
        } else {
            self.command(command);
        }
    }

    fn handle_result(&mut self) {
        while let Ok(reply) = self.replies.try_recv() {
            match reply {
                Reply::Machine {
                    label,
                    target,
                    connected,
                    writable,
                    reason,
                } => {
                    self.busy = false;
                    self.target = target;
                    self.connected = connected;
                    self.writable = writable;
                    self.detected = label;
                    self.reason = reason;
                    self.blocking_process = (target && !self.smoke)
                        .then(|| firmware::conflict().ok().flatten())
                        .flatten();
                    self.telemetry = None;
                    self.lighting = None;
                    self.show_lighting();
                    if target && !self.smoke {
                        if let Err(error) = hotkeys::register(self.parent) {
                            self.status(&error.to_string());
                        }
                        self.event_stop = connected.then(|| hotkeys::subscribe(self.parent));
                    }
                    if connected && settings::read_num("FanRestorePending") == Some(1) {
                        let _ = self.commands.send(Command::Safe);
                    }
                    self.refresh_page();
                }
                Reply::Telemetry(values) => {
                    self.sampling = false;
                    self.telemetry = Some(values);
                    if self.page == Page::Cooling {
                        self.redraw();
                    }
                }
                Reply::System(devices) => {
                    self.busy = false;
                    self.devices = devices;
                    self.show_devices();
                }
                Reply::Lighting(current) => {
                    self.busy = false;
                    self.lighting = current;
                    self.show_lighting();
                    if current.is_some() {
                        self.status(self.lang(
                            "Lighting read from keyboard.",
                            "Подсветка считана с клавиатуры.",
                        ));
                    }
                }
                Reply::Disks(disks) => {
                    self.busy = false;
                    self.disks = Some(disks);
                    self.show_disks();
                }
                Reply::Curve(curve) => {
                    self.busy = false;
                    let valid = self.curve.read(curve);
                    self.update_graph_status();
                    self.redraw();
                    self.status(if valid {
                        self.lang("Curve read from firmware.", "Кривая считана из прошивки.")
                    } else {
                        self.lang(
                            "The firmware returned an unusable fan curve.",
                            "Прошивка вернула непригодную таблицу вентиляторов.",
                        )
                    });
                }
                Reply::CurveApplied(curve) => {
                    self.busy = false;
                    self.curve.read(curve);
                    self.update_graph_status();
                    self.redraw();
                    self.status(self.lang(
                        "Firmware confirmed the fan curve.",
                        "Прошивка подтвердила кривую вентиляторов.",
                    ));
                    self.sample();
                }
                Reply::FanKey(mode) => {
                    self.busy = false;
                    if let Some(data) = self.telemetry.as_mut() {
                        data.mode = Some(mode);
                    }
                    let message = self.mode_name(mode);
                    self.status(message);
                    self.osd(message);
                    self.sample();
                }
                Reply::Done => {
                    self.busy = false;
                    self.status(self.lang(
                        "Hardware setting applied.",
                        "Аппаратная настройка применена.",
                    ));
                    self.sample();
                }
                Reply::Error(error) => {
                    self.sampling = false;
                    self.busy = false;
                    self.status(&error);
                    self.show_devices();
                    if self.quitting {
                        unsafe {
                            MessageBoxW(
                                self.parent,
                                wide(&error).as_ptr(),
                                w!("OpenGCC"),
                                MB_ICONWARNING | MB_OK,
                            );
                            DestroyWindow(self.parent);
                        }
                        return;
                    }
                }
                Reply::Quit => {
                    unsafe { DestroyWindow(self.parent) };
                    return;
                }
            }
            self.show_telemetry();
            self.update_availability();
        }
        if !self.busy
            && !self.quitting
            && let Some(command) = self.pending_key.take()
        {
            self.command(command);
        }
    }

    fn osd(&self, message: &str) {
        if settings::read_num("FanOsd") == Some(0) {
            return;
        }
        let mut tray = self.tray;
        tray.uFlags = NIF_INFO;
        tray.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND;
        copy_utf16(&mut tray.szInfoTitle, "OpenGCC");
        copy_utf16(&mut tray.szInfo, message);
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &tray) };
    }

    fn key(&mut self, key: Hotkey) {
        if !self.target || self.quitting {
            return;
        }
        let now = Instant::now();
        let previous = self.last_key[key as usize].replace(now);
        if previous.is_some_and(|when| now.duration_since(when) < Duration::from_millis(650)) {
            return;
        }
        match key {
            Hotkey::Fan if self.writable && value_checked(self.settings_button(WRITE_ACCESS)) => {
                self.hotkey_command(Command::FanKey)
            }
            Hotkey::Display
                if self.writable && value_checked(self.settings_button(WRITE_ACCESS)) =>
            {
                self.hotkey_command(Command::DisplayOff)
            }
            Hotkey::KeyboardLight if self.page == Page::Lighting && !self.minimized => {
                self.command(Command::Lighting(None));
            }
            Hotkey::Ai
                if value_checked(self.settings_button(WRITE_ACCESS))
                    && firmware::conflict().is_ok_and(|v| v.is_none()) =>
            {
                self.osd(self.lang(
                    "Gigabyte AI scenarios are unavailable in this build.",
                    "Сценарии Gigabyte AI недоступны в этой версии.",
                ));
            }
            _ => {}
        }
    }

    fn select_color(&self) -> Option<u32> {
        let n = index(self.ctl.color_combo)?;
        TEMPERATURES
            .get(n)
            .filter(|&&value| value != 0)
            .copied()
            .or_else(|| get_text(self.ctl.temp).parse().ok())
    }

    fn click(&mut self, id: u16, notification: u16) {
        if self.quitting {
            return;
        }
        let is_select = matches!(id, PROFILE | TARGET_COLOR | LANGUAGE | CHARGE | BOOST);
        if (is_select && notification != CBN_SELCHANGE as u16)
            || (!is_select && notification != BN_CLICKED as u16)
        {
            return;
        }
        if id == QUIT {
            self.quit();
            return;
        }
        if let Some(page) = id
            .checked_sub(NAV_FIRST)
            .and_then(|n| Page::ALL.get(n as usize))
        {
            self.select_page(*page);
            return;
        }
        let status: io::Result<&str> = match id {
            PROFILE => {
                if let Some(n) = index(self.ctl.profile) {
                    self.load_profile(n)
                };
                return;
            }
            TARGET_COLOR => {
                if let Some(t) = index(self.ctl.color_combo)
                    .and_then(|n| TEMPERATURES.get(n))
                    .filter(|&&t| t != 0)
                {
                    set_text(self.ctl.temp, &t.to_string());
                }
                return;
            }
            APPLY_POWER => self.apply_power(),
            RESTORE_POWER => power::restore().map(|_| {
                self.lang(
                    "Previous Windows plan restored.",
                    "Предыдущий план Windows восстановлен.",
                )
            }),
            APPLY_COLOR => {
                let Some(t) = self.select_color() else {
                    self.status(self.lang(
                        "Enter a temperature in Kelvin.",
                        "Введите температуру в кельвинах.",
                    ));
                    return;
                };
                self.pending_color = false;
                self.display.apply(t).and_then(|exact| {
                    settings::write_num("Temperature", t)?;
                    Ok(if exact {
                        self.lang(
                            "OEM gamma table applied.",
                            "Применена таблица гаммы Gigabyte.",
                        )
                    } else {
                        self.lang("SDR white point applied.", "Применена точка белого SDR.")
                    })
                })
            }
            RESTORE_COLOR => {
                self.pending_color = false;
                self.display
                    .restore()
                    .and_then(|_| settings::write_num("Temperature", 0))
                    .map(|_| {
                        self.lang(
                            "Original display colors restored.",
                            "Исходные цвета восстановлены.",
                        )
                    })
            }
            AUTOSTART => settings::autostart(value_checked(self.settings_button(AUTOSTART)))
                .map(|_| self.lang("Startup setting saved.", "Настройка автозапуска сохранена.")),
            LANGUAGE => {
                self.change_language();
                return;
            }
            WRITE_ACCESS => self.write_access(),
            REFRESH => {
                self.command(Command::Probe);
                self.power_status();
                return;
            }
            FAN_PRESET..=133 => {
                let mode = [Mode::Normal, Mode::Gaming, Mode::Eco, Mode::Maximum]
                    [usize::from(id - FAN_PRESET)];
                self.command(Command::Fan(mode, None));
                return;
            }
            CURVE_READ => {
                self.command(Command::Curve);
                return;
            }
            GRAPH_RESET => {
                self.curve.reset();
                self.update_graph_status();
                self.redraw();
                self.update_availability();
                return;
            }
            CURVE_APPLY => {
                if let Some(curve) = self.curve.applicable() {
                    self.command(Command::Fan(Mode::Curve, Some(curve)));
                }
                return;
            }
            BOOST => {
                if let Some(choice) = index(self.ctl.boost) {
                    self.command(Command::Boost(choice == 1));
                }
                return;
            }
            MUTE | WIFI | BLUETOOTH => {
                let action = match id {
                    MUTE => self.devices.muted.map(|v| DeviceAction::Mute(!v)),
                    WIFI => self.devices.wifi.map(|v| DeviceAction::Wifi(!v)),
                    _ => self.devices.bluetooth.map(|v| DeviceAction::Bluetooth(!v)),
                };
                if let Some(action) = action {
                    self.command(Command::System(action));
                }
                return;
            }
            OSD => settings::write_num(
                "FanOsd",
                u32::from(value_checked(self.settings_button(OSD))),
            )
            .map(|_| {
                self.lang(
                    "Notification preference saved.",
                    "Настройка уведомлений сохранена.",
                )
            }),
            WINDOWS_WIFI => self.open("ms-settings:network-wifi"),
            WINDOWS_BLUETOOTH => self.open("ms-settings:bluetooth"),
            NIGHT => self.open("ms-settings:nightlight"),
            GRAPHICS => self.open("ms-settings:display-advancedgraphics"),
            PROJECT => self.open("DisplaySwitch.exe"),
            RGB_REFRESH => {
                self.command(Command::Lighting(None));
                return;
            }
            RGB_APPLY => {
                let brightness =
                    unsafe { SendMessageW(self.settings_button(RGB_BRIGHTNESS), TBM_GETPOS, 0, 0) }
                        .clamp(0, 100) as u8;
                let palette = index(self.settings_button(RGB_COLOR)).and_then(|n| n.checked_sub(1));
                self.command(Command::Lighting(Some((brightness, palette))));
                return;
            }
            OPEN_HARDWARE => {
                self.select_page(Page::Settings);
                return;
            }
            DISK_REFRESH => {
                self.command(Command::Disks);
                return;
            }
            DISK_SETTINGS => self.open("ms-settings:storagesense"),
            SETUP_HELP => self.open("https://github.com/ISAIandCO/OpenGCC#переход-с-gcc"),
            CHARGE => {
                if let Some(p) = index(self.ctl.charge).and_then(|n| [100, 80, 60].get(n)) {
                    self.command(Command::Charge(*p));
                }
                return;
            }
            _ => return,
        };
        match status {
            Ok(message) => self.status(message),
            Err(error) => {
                self.status(&error.to_string());
                set_checked(
                    self.settings_button(AUTOSTART),
                    settings::autostart_active(),
                );
                set_checked(
                    self.settings_button(WRITE_ACCESS),
                    settings::read_num("HardwareControl") == Some(1),
                );
            }
        }
        self.power_status();
        self.show_telemetry();
        self.update_availability();
    }

    fn write_access(&mut self) -> io::Result<&'static str> {
        let new = value_checked(self.settings_button(WRITE_ACCESS));
        if new {
            self.blocking_process = firmware::conflict()?;
            if let Some(process) = &self.blocking_process {
                return Err(io::Error::other(format!(
                    "{} ({process})",
                    self.lang(
                        "Another hardware controller is running",
                        "Запущена другая программа управления оборудованием"
                    )
                )));
            }
            let message = self.lang(
                "Firmware control was derived from the official installer. The AORUS 5 SE4 hardware has not been tested with this build. Stop GCC and other cooling tools before enabling it.",
                "Управление реализовано на основе официального установщика. Сборка ещё не проверена на AORUS 5 SE4. Перед включением остановите GCC и другие программы управления охлаждением.",
            );
            if unsafe {
                MessageBoxW(
                    self.parent,
                    wide(message).as_ptr(),
                    w!("OpenGCC"),
                    MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2,
                )
            } != IDOK
            {
                set_checked(self.settings_button(WRITE_ACCESS), false);
                return Ok("");
            }
        }
        settings::write_num("HardwareControl", u32::from(new))?;
        if !new && settings::read_num("FanRestorePending") == Some(1) {
            let _ = self.commands.send(Command::Safe);
        }
        Ok(self.lang(
            "Hardware preference saved.",
            "Настройка аппаратного управления сохранена.",
        ))
    }

    fn apply_power(&mut self) -> io::Result<&'static str> {
        let values = self
            .ctl
            .numbers
            .map(|window| get_text(window).parse::<u32>().unwrap_or(u32::MAX));
        let profile = PowerProfile::from_values(values).ok_or_else(|| {
            io::Error::other(self.lang(
                "CPU maximum must be 50–100%; EPP must be 0–100%.",
                "Максимум CPU должен быть 50–100%, EPP — 0–100%.",
            ))
        })?;
        let n = PowerProfile::PRESETS
            .iter()
            .position(|p| *p == profile)
            .unwrap_or(3);
        power::apply(profile)?;
        if n == 3 {
            settings::write_bytes("CustomPower", &profile.values().map(|n| n as u8))?;
        }
        settings::write_num("Profile", n as u32)?;
        select(self.ctl.profile, Some(n));
        Ok(self.lang(
            "Windows power plan applied.",
            "План питания Windows применён.",
        ))
    }

    fn change_language(&mut self) {
        let ru = index(self.settings_button(LANGUAGE)) == Some(1);
        if self.ru == ru {
            return;
        }
        if let Err(error) = settings::write_num("Russian", u32::from(ru)) {
            self.status(&error.to_string());
            return;
        }
        let profile = index(self.ctl.profile);
        let numbers = self.ctl.numbers.map(get_text);
        let temp = get_text(self.ctl.temp);
        let color = index(self.ctl.color_combo);
        self.ctl.remove();
        self.ru = ru;
        self.ctl = Controls::build(self.parent, &self.theme, ru);
        self.restore_controls();
        select(self.ctl.profile, profile);
        select(self.ctl.color_combo, color);
        set_text(self.ctl.temp, &temp);
        self.update_graph_status();
        self.select_page(self.page);
        for (window, number) in self.ctl.numbers.into_iter().zip(numbers) {
            set_text(window, &number);
        }
        self.power_status();
    }

    fn display_changed(&mut self) {
        if self.pending_color {
            self.pending_color = false;
            if let Some(t) = settings::read_num("Temperature").filter(|v| (5500..=7500).contains(v))
                && let Err(error) = self.display.apply(t)
            {
                self.status(&error.to_string());
            }
        } else {
            self.display.resume();
        }
    }

    fn tray_message(&mut self, message: u32) {
        match message {
            WM_LBUTTONUP | WM_LBUTTONDBLCLK => self.close_to_tray(false),
            WM_RBUTTONUP | WM_CONTEXTMENU => unsafe {
                let menu = CreatePopupMenu();
                if menu.is_null() {
                    return;
                }
                let mut point = POINT { x: 0, y: 0 };
                GetCursorPos(&mut point);
                AppendMenuW(
                    menu,
                    MF_STRING,
                    1,
                    wide(self.lang("Open", "Открыть")).as_ptr(),
                );
                AppendMenuW(
                    menu,
                    MF_STRING,
                    QUIT as usize,
                    wide(self.lang("Exit", "Выход")).as_ptr(),
                );
                SetForegroundWindow(self.parent);
                let action = TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_RIGHTBUTTON,
                    point.x,
                    point.y,
                    0,
                    self.parent,
                    null(),
                ) as u16;
                DestroyMenu(menu);
                PostMessageW(self.parent, WM_NULL, 0, 0);
                if action == 1 {
                    self.close_to_tray(false);
                }
                if action == QUIT {
                    self.quit();
                }
            },
            _ => {}
        }
    }

    fn quit(&mut self) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        self.refresh_timer();
        let _ = self.display.restore();
        unsafe { SetTimer(self.parent, SHUTDOWN_TIMER, 3500, None) };
        if self.commands.send(Command::Quit).is_err() {
            unsafe { DestroyWindow(self.parent) };
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.display.restore();
        unsafe {
            if !self.smoke {
                Shell_NotifyIconW(NIM_DELETE, &self.tray);
            }
            for event in &self.power_events {
                UnregisterPowerSettingNotification(*event);
            }
        }
    }
}

const GUID_BATTERY: windows_sys::core::GUID =
    windows_sys::core::GUID::from_u128(0xa7ad8041_b45a_4cae_87a3_eecbb468a9e1);

fn make_font(pixels: i32, dpi: u32, weight: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -(pixels * dpi as i32 / 96),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET.into(),
            OUT_DEFAULT_PRECIS.into(),
            CLIP_DEFAULT_PRECIS.into(),
            CLEARTYPE_QUALITY.into(),
            DEFAULT_PITCH.into(),
            w!("Segoe UI"),
        )
    }
}

fn layout_scale() -> u32 {
    let dpi = unsafe { GetDpiForSystem() }.max(96);
    let mut work: RECT = unsafe { std::mem::zeroed() };
    if unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut RECT).cast(), 0) } == 0
    {
        return dpi;
    }
    let horizontal = ((work.right - work.left - 24).max(0) * 96 / WIDTH) as u32;
    let vertical = ((work.bottom - work.top - 56).max(0) * 96 / HEIGHT) as u32;
    dpi.min(horizontal).min(vertical).max(56)
}

fn memory() -> Option<u16> {
    let mut memory: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    memory.dwLength = size_of_val(&memory) as u32;
    (unsafe { GlobalMemoryStatusEx(&mut memory) } != 0).then_some(memory.dwMemoryLoad as u16)
}

fn mouse_position(param: LPARAM) -> (i32, i32) {
    (i32::from(param as i16), i32::from((param >> 16) as i16))
}

fn copy_utf16(target: &mut [u16], text: &str) {
    target.fill(0);
    let count = target.len().saturating_sub(1);
    for (out, c) in target[..count].iter_mut().zip(text.encode_utf16()) {
        *out = c;
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_DESTROY {
        unsafe { PostQuitMessage(0) };
        return 0;
    }
    let pointer = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *mut WindowState;
    // Ignore synchronous child notifications generated while building or changing controls.
    if message == WM_COMMAND && (wparam as u16 == 0) {
        return 0;
    }
    let basic = matches!(
        message,
        WM_WORK
            | WM_TRAY
            | WM_ACPI_KEY
            | WM_SHOW_APP
            | WM_COMMAND
            | WM_CLOSE
            | WM_TIMER
            | WM_POWERBROADCAST
            | WM_DISPLAYCHANGE
            | WM_INPUT
            | WM_ENDSESSION
            | WM_PAINT
            | WM_DRAWITEM
            | WM_CTLCOLORSTATIC
            | WM_CTLCOLOREDIT
            | WM_CTLCOLORLISTBOX
            | WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_MOUSEMOVE
            | WM_CAPTURECHANGED
            | WM_KEYDOWN
            | WM_HSCROLL
            | WM_ACTIVATEAPP
    );
    if pointer.is_null() {
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    }
    let state = unsafe { &*pointer };
    if message == WM_ERASEBKGND {
        return 1;
    }
    if !basic {
        if let Ok(app) = state.app.try_borrow()
            && app.taskbar_message != 0
            && message == app.taskbar_message
        {
            unsafe {
                Shell_NotifyIconW(NIM_ADD, &app.tray);
            }
            return 0;
        }
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    }
    let Ok(mut app) = state.app.try_borrow_mut() else {
        if message == WM_WORK {
            state.reply_pending.set(true);
        }
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    };
    match message {
        WM_PAINT => unsafe {
            let mut paint: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(window, &mut paint);
            app.theme.paint(dc, app.page);
            if app.page == Page::Cooling {
                app.curve.paint(
                    dc,
                    &app.theme,
                    app.ru,
                    app.telemetry.as_ref().and_then(|s| s.cpu),
                );
            }
            EndPaint(window, &paint);
        },
        WM_DRAWITEM if lparam != 0 => {
            let item = unsafe { &*(lparam as *const DRAWITEMSTRUCT) };
            let id = item.CtlID as u16;
            let active = id
                .checked_sub(NAV_FIRST)
                .and_then(|n| Page::ALL.get(n as usize))
                == Some(&app.page)
                || (FAN_PRESET..FAN_PRESET + 4).contains(&id)
                    && app.telemetry.as_ref().and_then(|s| s.mode)
                        == Some(
                            [Mode::Normal, Mode::Gaming, Mode::Eco, Mode::Maximum]
                                [(id - FAN_PRESET) as usize],
                        );
            app.theme.draw_button(item, active);
            return 1;
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            return app
                .theme
                .control_color(wparam as HDC, message, lparam as HWND);
        }
        WM_LBUTTONDOWN if app.page == Page::Cooling => {
            let (x, y) = mouse_position(lparam);
            let App { curve, theme, .. } = &mut *app;
            if curve.pick(theme, x, y) {
                unsafe {
                    SetFocus(window);
                    SetCapture(window);
                }
                app.update_graph_status();
                app.redraw();
            }
        }
        WM_MOUSEMOVE if app.curve.dragging => {
            let (x, y) = mouse_position(lparam);
            let App { curve, theme, .. } = &mut *app;
            if curve.drag(theme, x, y) {
                app.update_graph_status();
                app.update_availability();
                app.redraw();
            }
        }
        WM_LBUTTONUP if app.curve.dragging => {
            app.curve.dragging = false;
            unsafe {
                ReleaseCapture();
            }
        }
        WM_CAPTURECHANGED => app.curve.dragging = false,
        WM_KEYDOWN if app.page == Page::Cooling => {
            if app.curve.arrow(wparam as u32) {
                app.update_graph_status();
                app.update_availability();
                app.redraw();
            }
        }
        WM_ACTIVATEAPP if wparam != 0 && !app.smoke => {
            app.blocking_process = if app.target {
                firmware::conflict().ok().flatten()
            } else {
                None
            };
            app.show_telemetry();
            app.update_availability();
            app.refresh_page();
        }
        WM_HSCROLL if lparam != 0 => {
            let id = unsafe { GetDlgCtrlID(lparam as HWND) };
            app.slider(id as u16, wparam as u16);
        }
        WM_WORK => {
            if !app.quitting {
                app.display_changed_if_pending();
            }
            app.handle_result();
        }
        WM_TRAY => app.tray_message(lparam as u32),
        WM_SHOW_APP => app.close_to_tray(false),
        WM_CLOSE => app.close_to_tray(true),
        WM_COMMAND => app.click(wparam as u16, (wparam >> 16) as u16),
        WM_TIMER => match wparam {
            TELEMETRY_TIMER if unsafe { IsIconic(window) } == 0 => app.sample(),
            SMOKE_TIMER => {
                for page in Page::ALL {
                    app.select_page(page);
                    let visible = app.ctl.elements.iter().all(|(owner, handle)| {
                        !handle.is_null()
                            && (unsafe { IsWindowVisible(*handle) } != 0)
                                == (owner.is_none() || *owner == Some(page))
                    });
                    if !visible {
                        std::process::exit(7);
                    }
                }
                unsafe { DestroyWindow(window) };
            }
            SHUTDOWN_TIMER => {
                if settings::read_num("FanRestorePending") == Some(1) {
                    unsafe {
                        KillTimer(window, SHUTDOWN_TIMER);
                        MessageBoxW(window, wide(app.lang(
                            "Firmware did not respond before exit. On next launch OpenGCC will retry restoring normal cooling.",
                            "Прошивка не ответила до выхода. При следующем запуске OpenGCC повторит восстановление обычного охлаждения.",
                        )).as_ptr(), w!("OpenGCC"), MB_OK | MB_ICONWARNING);
                    }
                }
                unsafe { DestroyWindow(window) };
            }
            _ => {}
        },
        WM_ACPI_KEY => match wparam {
            204 => app.key(Hotkey::Fan),
            202 if !app.minimized
                && app.writable
                && value_checked(app.settings_button(WRITE_ACCESS))
                && firmware::conflict().is_ok_and(|v| v.is_none()) =>
            {
                let state = if lparam == 0 {
                    app.lang("Touchpad off", "Тачпад выключен")
                } else {
                    app.lang("Touchpad on", "Тачпад включён")
                };
                app.status(state);
            }
            246 if !app.minimized
                && app.writable
                && value_checked(app.settings_button(WRITE_ACCESS))
                && firmware::conflict().is_ok_and(|v| v.is_none()) =>
            {
                let state = if lparam == 0 {
                    app.lang("Keyboard backlight off", "Подсветка клавиатуры выключена")
                } else {
                    app.lang("Keyboard backlight on", "Подсветка клавиатуры включена")
                };
                app.status(state);
                app.key(Hotkey::KeyboardLight);
            }
            _ => {}
        },
        WM_INPUT => {
            if let Some(action) = hotkeys::raw(lparam) {
                app.key(action);
            }
            return unsafe { DefWindowProcW(window, message, wparam, lparam) };
        }
        WM_POWERBROADCAST => {
            if !app.smoke {
                match wparam as u32 {
                    PBT_APMSUSPEND => {
                        if app.connected && settings::read_num("FanRestorePending") == Some(1) {
                            let _ = app.commands.send(Command::Safe);
                        }
                    }
                    PBT_APMRESUMEAUTOMATIC => {
                        if app.commands.send(Command::Probe).is_ok() {
                            app.busy = true;
                        }
                        app.display_changed();
                    }
                    _ => {}
                }
                app.power_status();
            }
            return 1;
        }
        WM_DISPLAYCHANGE => app.display_changed(),
        WM_ENDSESSION if wparam != 0 => {
            let _ = app.display.restore();
            if app.connected {
                let _ = app.commands.send(Command::Safe);
            }
        }
        _ => {}
    }
    if state.reply_pending.replace(false) && unsafe { IsWindow(window) } != 0 {
        unsafe {
            PostMessageW(window, WM_WORK, 0, 0);
        }
    }
    0
}

struct WindowState {
    app: RefCell<App>,
    reply_pending: Cell<bool>,
}

impl App {
    fn display_changed_if_pending(&mut self) {
        if self.pending_color {
            self.display_changed()
        }
    }
}

pub fn run() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [argument, parent] = args.as_slice()
        && argument == "--watch-cooling"
    {
        if let Some(pid) = parent.to_str().and_then(|v| v.parse::<u32>().ok()) {
            firmware::watch_cooling(pid);
        }
        return;
    }
    let smoke = args.iter().any(|arg| arg == "--smoke-test");
    let tray = args.iter().any(|arg| arg == "--tray") && !smoke;
    let mutex = unsafe { CreateMutexW(null(), 0, INSTANCE_MUTEX) };
    let last_error = unsafe { GetLastError() };
    if mutex.is_null() {
        std::process::exit(1);
    }
    if last_error == ERROR_ALREADY_EXISTS {
        unsafe {
            CloseHandle(mutex);
            let window = FindWindowW(CLASS, null());
            if !window.is_null() && !tray && !smoke {
                PostMessageW(window, WM_SHOW_APP, 0, 0);
            }
        }
        if smoke {
            std::process::exit(2);
        }
        return;
    }
    let instance = unsafe { GetModuleHandleW(null()) };
    let class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(window_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: unsafe { LoadIconW(null_mut(), IDI_APPLICATION) },
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: CLASS,
    };
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_BAR_CLASSES,
        });
        if RegisterClassW(&class) == 0 {
            std::process::exit(3);
        }
    }
    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
    let dpi = layout_scale() as i32;
    let mut bounds = RECT {
        left: 0,
        top: 0,
        right: WIDTH * dpi / 96,
        bottom: HEIGHT * dpi / 96,
    };
    let window = unsafe {
        AdjustWindowRectEx(&mut bounds, style, 0, WS_EX_CONTROLPARENT);
        CreateWindowExW(
            WS_EX_CONTROLPARENT,
            CLASS,
            w!("OpenGCC"),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            bounds.right - bounds.left,
            bounds.bottom - bounds.top,
            null_mut(),
            null_mut(),
            instance,
            null(),
        )
    };
    if window.is_null() {
        std::process::exit(4);
    }
    let mut app = App::new(window, tray, smoke);
    if app.ctl.elements.iter().any(|(_, handle)| handle.is_null()) {
        std::process::exit(5);
    }
    app.power_status();
    let raw = Box::into_raw(Box::new(WindowState {
        app: RefCell::new(app),
        reply_pending: Cell::new(false),
    }));
    unsafe {
        SetWindowLongPtrW(window, GWLP_USERDATA, raw as isize);
        if !tray {
            ShowWindow(window, SW_SHOWNORMAL);
        }
        if smoke {
            SetTimer(window, SMOKE_TIMER, 1500, None);
        }
        let mut message: MSG = std::mem::zeroed();
        loop {
            let result = GetMessageW(&mut message, null_mut(), 0, 0);
            if result <= 0 {
                drop(Box::from_raw(raw));
                CloseHandle(mutex);
                if result < 0 {
                    std::process::exit(6);
                }
                break;
            }
            if IsDialogMessageW(window, &message) == 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}
