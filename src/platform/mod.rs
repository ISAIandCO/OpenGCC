mod display;
mod firmware;
mod hotkeys;
mod power;
mod settings;

use std::cell::{Cell, RefCell};
use std::io;
use std::ptr::{null, null_mut};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Power::*;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Controls::EM_SETLIMITTEXT;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::{PCWSTR, w};

use crate::model::{Curve, FanPoint, Hotkey, PowerProfile, TEMPERATURES, curve_len};
use firmware::{Command, Mode, Reply, Telemetry};

const CLASS: PCWSTR = w!("OpenGCC.ControlPanel");
const INSTANCE_MUTEX: PCWSTR = w!("Local\\OpenGCC.ControlPanel");
const WM_WORK: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
const WM_ACPI_KEY: u32 = WM_APP + 3;
const WM_SHOW_APP: u32 = WM_APP + 4;
const TELEMETRY_TIMER: usize = 1;
const SMOKE_TIMER: usize = 2;
const SHUTDOWN_TIMER: usize = 3;

const PROFILE: u16 = 101;
const APPLY_POWER: u16 = 102;
const RESTORE_POWER: u16 = 103;
const APPLY_COLOR: u16 = 104;
const RESTORE_COLOR: u16 = 105;
const TARGET_COLOR: u16 = 106;
const REFRESH: u16 = 107;
const AUTOSTART: u16 = 108;
const LANGUAGE: u16 = 109;
const WRITE_ACCESS: u16 = 110;
const FAN_MODE: u16 = 111;
const FAN_APPLY: u16 = 112;
const CURVE_READ: u16 = 113;
const CURVE_APPLY: u16 = 114;
const BOOST: u16 = 115;
const CHARGE: u16 = 116;
const CURVE_EDIT: u16 = 117;
const QUIT: u16 = 120;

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

struct Builder {
    parent: HWND,
    scale: u32,
    font: HFONT,
    title_font: HFONT,
    ru: bool,
}
impl Builder {
    fn control(&self, class: PCWSTR, text: &str, id: u16, style: u32, rect: [i32; 4]) -> HWND {
        let [x, y, width, height] = rect.map(|n| n * self.scale as i32 / 96);
        let edge = if class == w!("EDIT") {
            WS_EX_CLIENTEDGE
        } else {
            0
        };
        let item = unsafe {
            CreateWindowExW(
                edge,
                class,
                wide(text).as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                x,
                y,
                width,
                height,
                self.parent,
                id as usize as HMENU,
                GetModuleHandleW(null()),
                null(),
            )
        };
        unsafe { SendMessageW(item, WM_SETFONT, self.font as usize, 1) };
        item
    }
    fn text(&self, rect: [i32; 4], text: (&'static str, &'static str)) -> HWND {
        self.control(w!("STATIC"), localized(self.ru, text.0, text.1), 0, 0, rect)
    }
    fn button(
        &self,
        id: u16,
        rect: [i32; 4],
        text: (&'static str, &'static str),
        styles: u32,
    ) -> HWND {
        self.control(
            w!("BUTTON"),
            localized(self.ru, text.0, text.1),
            id,
            WS_TABSTOP | styles,
            rect,
        )
    }
    fn group(&self, rect: [i32; 4], text: (&'static str, &'static str)) {
        self.control(
            w!("BUTTON"),
            localized(self.ru, text.0, text.1),
            0,
            BS_GROUPBOX as u32,
            rect,
        );
    }
    fn combo(&self, id: u16, rect: [i32; 4], choices: &[(&str, &str)]) -> HWND {
        let item = self.control(
            w!("COMBOBOX"),
            "",
            id,
            CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP,
            rect,
        );
        for &(en, ru) in choices {
            let text = wide(if self.ru { ru } else { en });
            unsafe { SendMessageW(item, CB_ADDSTRING, 0, text.as_ptr() as LPARAM) };
        }
        item
    }
    fn edit(&self, id: u16, rect: [i32; 4], style: u32, limit: usize) -> HWND {
        let edit = self.control(w!("EDIT"), "", id, WS_TABSTOP | style, rect);
        unsafe { SendMessageW(edit, EM_SETLIMITTEXT, limit, 0) };
        edit
    }
}

struct Controls {
    machine: HWND,
    supply: HWND,
    power_actual: HWND,
    profile: HWND,
    numbers: [HWND; 4],
    temp: HWND,
    color_combo: HWND,
    firmware: HWND,
    stats: HWND,
    fan_combo: HWND,
    boost: HWND,
    charge: HWND,
    curve: HWND,
    status: HWND,
}
impl Controls {
    fn build(b: &Builder) -> Self {
        let title = b.text([18, 12, 340, 34], ("OpenGCC", "OpenGCC"));
        unsafe { SendMessageW(title, WM_SETFONT, b.title_font as usize, 1) };
        let machine = b.text(
            [20, 50, 365, 20],
            ("Detecting hardware…", "Определение оборудования…"),
        );
        let supply = b.text([20, 74, 365, 20], ("", ""));
        b.button(
            AUTOSTART,
            [402, 25, 205, 24],
            ("Start in tray at sign-in", "Запускать в трее при входе"),
            BS_AUTOCHECKBOX as u32,
        );
        b.combo(
            LANGUAGE,
            [456, 57, 145, 100],
            &[("English", "English"), ("Русский", "Русский")],
        );

        b.group(
            [15, 103, 601, 147],
            ("Windows power plan", "План питания Windows"),
        );
        let profile = b.combo(
            PROFILE,
            [29, 129, 165, 130],
            &[
                ("Balanced", "Баланс"),
                ("Performance", "Производительность"),
                ("Battery saver", "Экономия заряда"),
                ("Custom", "Пользовательский"),
            ],
        );
        b.text([207, 135, 132, 20], ("Maximum CPU %", "Максимум CPU, %"));
        b.text(
            [207, 170, 132, 20],
            ("Energy preference %", "Экономия, EPP %"),
        );
        let numbers = [
            b.edit(0, [342, 127, 49, 24], ES_NUMBER as u32, 3),
            b.edit(0, [404, 127, 49, 24], ES_NUMBER as u32, 3),
            b.edit(0, [342, 163, 49, 24], ES_NUMBER as u32, 3),
            b.edit(0, [404, 163, 49, 24], ES_NUMBER as u32, 3),
        ];
        b.text([342, 151, 60, 16], ("AC", "Сеть"));
        b.text([404, 151, 70, 16], ("Battery", "Батарея"));
        b.button(
            APPLY_POWER,
            [468, 128, 132, 28],
            ("Apply profile", "Применить"),
            0,
        );
        b.button(
            RESTORE_POWER,
            [468, 163, 132, 28],
            ("Restore plan", "Вернуть план"),
            0,
        );
        let power_actual = b.text([30, 213, 564, 22], ("", ""));

        b.group(
            [15, 260, 601, 90],
            ("Internal display (SDR)", "Встроенный дисплей (SDR)"),
        );
        let color_combo = b.combo(
            TARGET_COLOR,
            [29, 288, 157, 145],
            &[
                ("5800 K", "5800 К"),
                ("6000 K", "6000 К"),
                ("6500 K", "6500 К"),
                ("6800 K", "6800 К"),
                ("Custom", "Своя температура"),
            ],
        );
        let temp = b.edit(0, [197, 287, 72, 25], ES_NUMBER as u32, 4);
        b.text([278, 292, 175, 20], ("5500–7500 K", "5500–7500 К"));
        b.button(
            APPLY_COLOR,
            [468, 281, 132, 27],
            ("Apply color", "Применить цвет"),
            0,
        );
        b.button(
            RESTORE_COLOR,
            [468, 311, 132, 27],
            ("Restore color", "Вернуть цвет"),
            0,
        );

        b.group(
            [15, 362, 601, 264],
            ("AORUS hardware", "Оборудование AORUS"),
        );
        let firmware = b.text(
            [29, 386, 420, 20],
            (
                "Checking the firmware interface…",
                "Проверка интерфейса прошивки…",
            ),
        );
        b.button(
            REFRESH,
            [468, 381, 132, 27],
            ("Recheck", "Перепроверить"),
            0,
        );
        let stats = b.text([29, 412, 569, 20], ("", ""));
        b.button(
            WRITE_ACCESS,
            [29, 434, 556, 24],
            (
                "Enable hardware controls (preview)",
                "Включить аппаратное управление (предварительная версия)",
            ),
            BS_AUTOCHECKBOX as u32,
        );
        let fan_combo = b.combo(
            FAN_MODE,
            [29, 470, 147, 140],
            &[
                ("Normal", "Обычный"),
                ("Gaming", "Игровой"),
                ("Eco", "Экономичный"),
                ("Maximum", "Максимум"),
            ],
        );
        b.button(
            FAN_APPLY,
            [185, 468, 120, 27],
            ("Apply cooling", "Сменить режим"),
            0,
        );
        let boost = b.button(
            BOOST,
            [319, 469, 270, 24],
            ("NVIDIA Dynamic Boost", "NVIDIA Dynamic Boost"),
            BS_AUTOCHECKBOX as u32,
        );
        let charge = b.combo(
            CHARGE,
            [29, 506, 276, 115],
            &[
                ("Charge limit · 100%", "Предел заряда · 100%"),
                ("Charge limit · 80%", "Предел заряда · 80%"),
                ("Charge limit · 60%", "Предел заряда · 60%"),
            ],
        );
        b.text(
            [319, 510, 279, 19],
            (
                "Fan curve · temperature:duty (0–229)",
                "Кривая · температура:ШИМ (0–229)",
            ),
        );
        b.button(
            CURVE_READ,
            [29, 546, 133, 27],
            ("Read curve", "Прочитать кривую"),
            0,
        );
        b.button(
            CURVE_APPLY,
            [170, 546, 135, 27],
            ("Apply curve", "Применить кривую"),
            0,
        );
        let curve = b.edit(
            CURVE_EDIT,
            [319, 535, 280, 73],
            WS_VSCROLL | ES_MULTILINE as u32 | ES_AUTOVSCROLL as u32,
            220,
        );
        b.text(
            [29, 590, 282, 20],
            (
                "Fn + Esc · maximum cooling",
                "Fn + Esc · максимальное охлаждение",
            ),
        );
        let status = b.text([20, 642, 590, 54], ("", ""));
        Self {
            machine,
            supply,
            power_actual,
            profile,
            numbers,
            temp,
            color_combo,
            firmware,
            stats,
            fan_combo,
            boost,
            charge,
            curve,
            status,
        }
    }
}

struct App {
    parent: HWND,
    ctl: Controls,
    dpi: u32,
    font: HFONT,
    title_font: HFONT,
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
    curve: Option<Curve>,
    display: display::Display,
    commands: Sender<Command>,
    replies: Receiver<Reply>,
    event_stop: Option<futures::channel::oneshot::Sender<()>>,
    last_key: [Option<Instant>; 8],
    pending_color: bool,
    tray: NOTIFYICONDATAW,
    taskbar_message: u32,
    power_events: Vec<HPOWERNOTIFY>,
}

impl App {
    fn new(parent: HWND, minimized: bool, smoke: bool) -> Self {
        let ru = settings::read_num("Russian") == Some(1);
        let dpi = unsafe { GetDpiForWindow(parent) }.max(96);
        let font = make_font(15, dpi, FW_NORMAL as i32);
        let title_font = make_font(28, dpi, FW_SEMIBOLD as i32);
        let ctl = Controls::build(&Builder {
            parent,
            scale: dpi,
            font,
            title_font,
            ru,
        });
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
            dpi,
            font,
            title_font,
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
            curve: firmware::saved_curve(),
            display: display::Display::default(),
            commands,
            replies,
            event_stop: None,
            last_key: [None; 8],
            pending_color: !smoke,
            tray,
            taskbar_message,
            power_events,
        };
        app.restore_controls();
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
            self.sample();
            self.refresh_timer();
        }
    }

    fn refresh_timer(&self) {
        unsafe { KillTimer(self.parent, TELEMETRY_TIMER) };
        if self.connected && !self.minimized && !self.quitting {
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
        if let Some(curve) = &self.curve {
            self.show_curve(curve)
        }
        self.update_availability();
        self.show_telemetry();
    }

    fn update_availability(&self) {
        let enabled =
            self.writable && !self.busy && value_checked(self.settings_button(WRITE_ACCESS));
        unsafe {
            EnableWindow(self.settings_button(WRITE_ACCESS), self.writable.into());
            EnableWindow(self.ctl.fan_combo, enabled.into());
            EnableWindow(self.settings_button(FAN_APPLY), enabled.into());
            EnableWindow(
                self.settings_button(CURVE_READ),
                (self.connected && !self.busy).into(),
            );
            EnableWindow(
                self.settings_button(CURVE_APPLY),
                (enabled && self.curve.is_some()).into(),
            );
            EnableWindow(
                self.ctl.boost,
                (enabled && self.telemetry.as_ref().is_some_and(|s| s.boost.is_some())).into(),
            );
            EnableWindow(
                self.ctl.charge,
                (enabled && self.telemetry.as_ref().is_some_and(|s| s.charge.is_some())).into(),
            );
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
            Mode::Other => self.lang("Other firmware mode", "Другой режим прошивки"),
        }
    }

    fn show_telemetry(&self) {
        let interface = if self.writable {
            self.lang(
                "Gigabyte ACPI WMI · available",
                "Gigabyte ACPI WMI · доступен",
            )
        } else if self.connected {
            self.lang(
                "Gigabyte ACPI WMI · read-only",
                "Gigabyte ACPI WMI · только чтение",
            )
        } else if self.target {
            self.lang(
                "Gigabyte ACPI WMI · unavailable. See README.",
                "Gigabyte ACPI WMI · недоступен. См. README.",
            )
        } else if !self.detected.is_empty() {
            self.lang(
                "AORUS 5 SE4 hardware controls require that exact model.",
                "Аппаратное управление доступно для модели AORUS 5 SE4.",
            )
        } else {
            return;
        };
        set_text(self.ctl.firmware, interface);
        if !self.detected.is_empty() {
            set_text(self.ctl.machine, &self.detected)
        }
        let Some(s) = &self.telemetry else {
            set_text(self.ctl.stats, "");
            return;
        };
        let value = |n: Option<u16>| n.map(|v| v.to_string()).unwrap_or("—".into());
        let fan = self.lang("Fans", "Вентиляторы");
        let unit = self.lang("RPM", "об/мин");
        let mode = s.mode.map(|m| self.mode_name(m)).unwrap_or("—");
        set_text(
            self.ctl.stats,
            &format!(
                "CPU {} °C   GPU {} °C   {fan} {} / {} {unit}   ·   {mode}",
                value(s.cpu),
                value(s.gpu),
                value(s.rpm1),
                value(s.rpm2)
            ),
        );
        if !self.busy {
            set_checked(self.ctl.boost, s.boost == Some(true));
            select(
                self.ctl.charge,
                s.charge
                    .and_then(|charge| [100, 80, 60].iter().position(|&n| n == charge)),
            );
        }
        if index(self.ctl.fan_combo).is_none() {
            select(
                self.ctl.fan_combo,
                s.mode.and_then(|mode| {
                    [Mode::Normal, Mode::Gaming, Mode::Eco, Mode::Maximum]
                        .iter()
                        .position(|&m| m == mode)
                }),
            );
        }
    }

    fn show_curve(&self, curve: &Curve) {
        set_text(
            self.ctl.curve,
            &curve
                .iter()
                .take_while(|p| **p != FanPoint::default())
                .map(|p| format!("{}:{}", p.temperature, p.duty))
                .collect::<Vec<_>>()
                .chunks(4)
                .map(|p| p.join("  "))
                .collect::<Vec<_>>()
                .join("\r\n"),
        );
    }
    fn parse_curve(&self) -> Option<Curve> {
        let mut result = Curve::default();
        for (i, pair) in get_text(self.ctl.curve).split_whitespace().enumerate() {
            let (temp, duty) = pair.split_once(':')?;
            *result.get_mut(i)? = FanPoint {
                temperature: temp.parse().ok()?,
                duty: duty.parse().ok()?,
            };
        }
        curve_len(&result).map(|_| result)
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

    fn handle_result(&mut self) {
        while let Ok(reply) = self.replies.try_recv() {
            match reply {
                Reply::Machine {
                    label,
                    target,
                    connected,
                    writable,
                } => {
                    self.busy = false;
                    self.target = target;
                    self.connected = connected;
                    self.writable = writable;
                    self.detected = label;
                    self.telemetry = None;
                    if target && !self.smoke {
                        if let Err(error) = hotkeys::register(self.parent) {
                            self.status(&error.to_string());
                        }
                        self.event_stop = connected.then(|| hotkeys::subscribe(self.parent));
                    }
                    if connected && settings::read_num("FanRestorePending") == Some(1) {
                        let _ = self.commands.send(Command::Safe);
                    } else if connected && !self.minimized {
                        self.sample();
                    }
                    self.refresh_timer();
                }
                Reply::Telemetry(values) => {
                    self.sampling = false;
                    self.telemetry = Some(values);
                }
                Reply::Curve(curve) => {
                    self.busy = false;
                    self.show_curve(&curve);
                    self.curve = Some(curve);
                    self.status(
                        self.lang("Curve read from firmware.", "Кривая считана из прошивки."),
                    );
                }
                Reply::FanKey(mode) => {
                    self.busy = false;
                    select(
                        self.ctl.fan_combo,
                        [Mode::Normal, Mode::Gaming, Mode::Eco, Mode::Maximum]
                            .iter()
                            .position(|&m| m == mode),
                    );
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
    }

    fn osd(&self, message: &str) {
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
                self.command(Command::FanKey)
            }
            Hotkey::Display
                if self.writable && value_checked(self.settings_button(WRITE_ACCESS)) =>
            {
                self.command(Command::DisplayOff)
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
        let is_select = matches!(id, PROFILE | TARGET_COLOR | LANGUAGE | CHARGE);
        if (is_select && notification != CBN_SELCHANGE as u16)
            || (!is_select && notification != BN_CLICKED as u16)
        {
            return;
        }
        if id == QUIT {
            self.quit();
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
            FAN_APPLY => {
                if let Some(mode) = index(self.ctl.fan_combo)
                    .and_then(|n| [Mode::Normal, Mode::Gaming, Mode::Eco, Mode::Maximum].get(n))
                {
                    self.command(Command::Fan(*mode, None));
                }
                return;
            }
            CURVE_READ => {
                self.command(Command::Curve);
                return;
            }
            CURVE_APPLY => {
                if let Some(curve) = self.parse_curve() {
                    self.command(Command::Fan(Mode::Curve, Some(curve)));
                } else {
                    self.status(self.lang(
                        "Enter ordered temperature:duty pairs.",
                        "Введите упорядоченные пары температура:ШИМ.",
                    ));
                }
                return;
            }
            BOOST => {
                self.command(Command::Boost(value_checked(self.ctl.boost)));
                return;
            }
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
        self.update_availability();
    }

    fn write_access(&mut self) -> io::Result<&'static str> {
        let new = value_checked(self.settings_button(WRITE_ACCESS));
        if new {
            if let Some(name) = firmware::conflict()? {
                return Err(io::Error::other(format!(
                    "Another hardware controller is running ({name})"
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
        let fan = index(self.ctl.fan_combo);
        let temp = get_text(self.ctl.temp);
        let color = index(self.ctl.color_combo);
        let curve = get_text(self.ctl.curve);
        let mut child = unsafe { GetWindow(self.parent, GW_CHILD) };
        while !child.is_null() {
            unsafe {
                let next = GetWindow(child, GW_HWNDNEXT);
                DestroyWindow(child);
                child = next;
            }
        }
        self.ru = ru;
        self.ctl = Controls::build(&Builder {
            parent: self.parent,
            scale: self.dpi,
            font: self.font,
            title_font: self.title_font,
            ru,
        });
        self.restore_controls();
        select(self.ctl.profile, profile);
        select(self.ctl.fan_combo, fan);
        select(self.ctl.color_combo, color);
        set_text(self.ctl.temp, &temp);
        set_text(self.ctl.curve, &curve);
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
            if !self.font.is_null() {
                DeleteObject(self.font);
            }
            if !self.title_font.is_null() {
                DeleteObject(self.title_font);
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
    if message == WM_COMMAND && (wparam as u16 == 0 || wparam as u16 == CURVE_EDIT) {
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
    );
    if pointer.is_null() {
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    }
    let state = unsafe { &*pointer };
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
        hbrBackground: (COLOR_WINDOW as usize + 1) as HBRUSH,
        lpszMenuName: null(),
        lpszClassName: CLASS,
    };
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
        if RegisterClassW(&class) == 0 {
            std::process::exit(3);
        }
    }
    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
    let dpi = unsafe { GetDpiForSystem() }.max(96) as i32;
    let mut bounds = RECT {
        left: 0,
        top: 0,
        right: 632 * dpi / 96,
        bottom: 700 * dpi / 96,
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
    if [
        app.ctl.profile,
        app.ctl.temp,
        app.ctl.fan_combo,
        app.ctl.stats,
        app.ctl.status,
    ]
    .iter()
    .any(|item| item.is_null())
    {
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
