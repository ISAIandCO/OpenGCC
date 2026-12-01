use std::cell::{Cell, RefCell};
use std::ptr::null;
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::{PCWSTR, w};

use super::{get_text, localized, make_font, wide};

const SS_NOPREFIX: u32 = 0x0080;
pub const TBM_GETPOS: u32 = WM_USER;

pub const WIDTH: i32 = 1000;
pub const HEIGHT: i32 = 653;
pub const PROFILE: u16 = 101;
pub const APPLY_POWER: u16 = 102;
pub const RESTORE_POWER: u16 = 103;
pub const APPLY_COLOR: u16 = 104;
pub const RESTORE_COLOR: u16 = 105;
pub const TARGET_COLOR: u16 = 106;
pub const REFRESH: u16 = 107;
pub const AUTOSTART: u16 = 108;
pub const LANGUAGE: u16 = 109;
pub const WRITE_ACCESS: u16 = 110;
pub const CURVE_READ: u16 = 113;
pub const CURVE_APPLY: u16 = 114;
pub const BOOST: u16 = 115;
pub const CHARGE: u16 = 116;
pub const GRAPH_RESET: u16 = 117;
pub const OSD: u16 = 118;
pub const QUIT: u16 = 120;
pub const FAN_PRESET: u16 = 130;
pub const DISPLAY_LEVEL: u16 = 140;
pub const AUDIO_LEVEL: u16 = 141;
pub const MUTE: u16 = 142;
pub const WIFI: u16 = 143;
pub const BLUETOOTH: u16 = 144;
pub const PROJECT: u16 = 145;
pub const NIGHT: u16 = 146;
pub const GRAPHICS: u16 = 147;
pub const WINDOWS_WIFI: u16 = 148;
pub const WINDOWS_BLUETOOTH: u16 = 149;
pub const DISK_REFRESH: u16 = 150;
pub const DISK_SETTINGS: u16 = 151;
pub const SETUP_HELP: u16 = 152;
pub const RGB_BRIGHTNESS: u16 = 155;
pub const RGB_APPLY: u16 = 157;
pub const RGB_REFRESH: u16 = 158;
pub const RGB_COLOR: u16 = 159;
pub const OPEN_HARDWARE: u16 = 160;
pub const NAV_FIRST: u16 = 200;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    General,
    Dashboard,
    Cooling,
    Lighting,
    Disks,
    Settings,
}

impl Page {
    pub const ALL: [Self; 6] = [
        Self::General,
        Self::Dashboard,
        Self::Cooling,
        Self::Lighting,
        Self::Disks,
        Self::Settings,
    ];
    pub fn label(self) -> (&'static str, &'static str) {
        match self {
            Self::General => ("General", "Общие"),
            Self::Dashboard => ("Dashboard", "Мониторинг"),
            Self::Cooling => ("Cooling", "Охлаждение"),
            Self::Lighting => ("Keyboard lighting", "Подсветка"),
            Self::Disks => ("Storage", "Накопители"),
            Self::Settings => ("Settings", "Настройки"),
        }
    }
}

pub const fn color(r: u32, g: u32, b: u32) -> COLORREF {
    r | g << 8 | b << 16
}
pub const BACK: COLORREF = color(17, 26, 34);
pub const PANEL: COLORREF = color(25, 38, 48);
pub const FIELD: COLORREF = color(33, 50, 61);
pub const LINE: COLORREF = color(52, 72, 81);
pub const TEXT: COLORREF = color(234, 243, 244);
pub const QUIET: COLORREF = color(150, 178, 187);
pub const ACCENT: COLORREF = color(87, 216, 184);
const PRESSED: COLORREF = color(48, 74, 84);

pub struct Theme {
    pub dpi: u32,
    pub font: HFONT,
    pub title: HFONT,
    pub strong: HFONT,
    pub panel: HBRUSH,
    field: HBRUSH,
}

impl Theme {
    pub fn new(dpi: u32) -> Self {
        Self {
            dpi,
            font: make_font(15, dpi, FW_NORMAL as i32),
            title: make_font(28, dpi, FW_SEMIBOLD as i32),
            strong: make_font(17, dpi, FW_SEMIBOLD as i32),
            panel: unsafe { CreateSolidBrush(PANEL) },
            field: unsafe { CreateSolidBrush(FIELD) },
        }
    }

    pub fn scale(&self, n: i32) -> i32 {
        n * self.dpi as i32 / 96
    }

    pub fn rect(&self, [x, y, w, h]: [i32; 4]) -> RECT {
        RECT {
            left: self.scale(x),
            top: self.scale(y),
            right: self.scale(x + w),
            bottom: self.scale(y + h),
        }
    }

    pub fn fill(&self, dc: HDC, area: [i32; 4], bg: COLORREF) {
        fill(dc, self.rect(area), bg)
    }

    pub fn control_color(&self, dc: HDC, message: u32, control: HWND) -> isize {
        let field = matches!(message, WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX);
        let fg = if unsafe { IsWindowEnabled(control) } == 0 {
            QUIET
        } else {
            TEXT
        };
        unsafe {
            SetTextColor(dc, fg);
            SetBkColor(dc, if field { FIELD } else { PANEL });
            SetBkMode(dc, if field { OPAQUE } else { TRANSPARENT } as i32);
        }
        if field {
            self.field as isize
        } else {
            self.panel as isize
        }
    }

    pub fn draw_button(&self, item: &DRAWITEMSTRUCT, active: bool) {
        let disabled = item.itemState & ODS_DISABLED != 0;
        let selected = item.itemState & ODS_SELECTED != 0;
        let background = if active && !disabled {
            ACCENT
        } else if selected {
            PRESSED
        } else if disabled {
            PANEL
        } else {
            FIELD
        };
        fill(item.hDC, item.rcItem, background);
        let border = unsafe { CreateSolidBrush(if active && !disabled { ACCENT } else { LINE }) };
        unsafe {
            FrameRect(item.hDC, &item.rcItem, border);
            DeleteObject(border);
        }
        let fg = if active && !disabled {
            BACK
        } else if disabled {
            QUIET
        } else {
            TEXT
        };
        letter(
            item.hDC,
            item.rcItem,
            &get_text(item.hwndItem),
            self.font,
            fg,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        if item.itemState & ODS_FOCUS != 0 {
            let mut inside = item.rcItem;
            unsafe {
                InflateRect(&mut inside, -3, -3);
                DrawFocusRect(item.hDC, &inside);
            }
        }
    }

    pub fn paint(&self, dc: HDC, page: Page) {
        self.fill(dc, [0, 0, WIDTH, HEIGHT], BACK);
        self.fill(dc, [0, 0, 186, HEIGHT], PANEL);
        self.fill(dc, [202, 16, 780, 82], PANEL);
        self.fill(dc, [202, 599, 780, 38], PANEL);
        for &rect in match page {
            Page::General => &[
                [202, 114, 381, 215],
                [202, 343, 381, 241],
                [599, 114, 383, 470],
            ][..],
            Page::Dashboard => &[
                [202, 114, 250, 116],
                [467, 114, 250, 116],
                [732, 114, 250, 116],
                [202, 245, 250, 116],
                [467, 245, 250, 116],
                [732, 245, 250, 116],
                [202, 379, 780, 205],
            ],
            Page::Cooling => &[[202, 114, 220, 470], [437, 114, 545, 470]],
            Page::Lighting => &[[202, 114, 780, 434]],
            Page::Disks => &[[202, 114, 780, 470]],
            Page::Settings => &[[202, 114, 780, 181], [202, 310, 780, 274]],
        } {
            self.fill(dc, rect, PANEL);
        }
    }
}

impl Drop for Theme {
    fn drop(&mut self) {
        unsafe {
            for object in [self.font, self.title, self.strong, self.panel, self.field] {
                if !object.is_null() {
                    DeleteObject(object);
                }
            }
        }
    }
}

pub fn fill(dc: HDC, rect: RECT, bg: COLORREF) {
    let brush = unsafe { CreateSolidBrush(bg) };
    unsafe {
        FillRect(dc, &rect, brush);
        DeleteObject(brush);
    }
}

pub fn letter(dc: HDC, mut rect: RECT, text: &str, font: HFONT, fg: COLORREF, flags: u32) {
    let text = wide(text);
    unsafe {
        let old_font = SelectObject(dc, font);
        let old_color = SetTextColor(dc, fg);
        let old_mode = SetBkMode(dc, TRANSPARENT as i32);
        DrawTextW(dc, text.as_ptr(), -1, &mut rect, flags);
        SetBkMode(dc, old_mode);
        SetTextColor(dc, old_color);
        SelectObject(dc, old_font);
    }
}

pub struct Builder<'a> {
    parent: HWND,
    theme: &'a Theme,
    ru: bool,
    page: Cell<Option<Page>>,
    controls: RefCell<Vec<(Option<Page>, HWND)>>,
}

impl<'a> Builder<'a> {
    fn new(parent: HWND, theme: &'a Theme, ru: bool) -> Self {
        Self {
            parent,
            theme,
            ru,
            page: Cell::new(None),
            controls: RefCell::new(Vec::new()),
        }
    }

    fn control(
        &self,
        class: PCWSTR,
        text: &str,
        id: u16,
        style: u32,
        position: [i32; 4],
        font: HFONT,
    ) -> HWND {
        let r = self.theme.rect(position);
        let flags = WS_CHILD | style;
        let item = unsafe {
            CreateWindowExW(
                0,
                class,
                wide(text).as_ptr(),
                flags,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                self.parent,
                id as usize as HMENU,
                GetModuleHandleW(null()),
                null(),
            )
        };
        unsafe { SendMessageW(item, WM_SETFONT, font as usize, 0) };
        self.controls.borrow_mut().push((self.page.get(), item));
        item
    }

    fn text(&self, position: [i32; 4], text: (&'static str, &'static str)) -> HWND {
        self.control(
            w!("STATIC"),
            localized(self.ru, text.0, text.1),
            0,
            SS_NOPREFIX,
            position,
            self.theme.font,
        )
    }

    fn heading(&self, position: [i32; 4], text: (&'static str, &'static str)) -> HWND {
        self.control(
            w!("STATIC"),
            localized(self.ru, text.0, text.1),
            0,
            SS_NOPREFIX,
            position,
            self.theme.strong,
        )
    }

    fn large(&self, position: [i32; 4], text: (&'static str, &'static str)) -> HWND {
        self.control(
            w!("STATIC"),
            localized(self.ru, text.0, text.1),
            0,
            SS_NOPREFIX,
            position,
            self.theme.title,
        )
    }

    fn button(&self, id: u16, position: [i32; 4], text: (&'static str, &'static str)) -> HWND {
        self.control(
            w!("BUTTON"),
            localized(self.ru, text.0, text.1),
            id,
            WS_TABSTOP | BS_OWNERDRAW as u32,
            position,
            self.theme.font,
        )
    }

    fn check(&self, id: u16, position: [i32; 4], text: (&'static str, &'static str)) -> HWND {
        self.control(
            w!("BUTTON"),
            localized(self.ru, text.0, text.1),
            id,
            WS_TABSTOP | BS_AUTOCHECKBOX as u32,
            position,
            self.theme.font,
        )
    }

    fn combo(&self, id: u16, position: [i32; 4], labels: &[(&str, &str)]) -> HWND {
        let item = self.control(
            w!("COMBOBOX"),
            "",
            id,
            CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP,
            position,
            self.theme.font,
        );
        for &(en, ru) in labels {
            let text = wide(if self.ru { ru } else { en });
            unsafe { SendMessageW(item, CB_ADDSTRING, 0, text.as_ptr() as LPARAM) };
        }
        item
    }

    fn edit(&self, position: [i32; 4], limit: usize) -> HWND {
        let edit = self.control(
            w!("EDIT"),
            "",
            0,
            WS_BORDER | WS_TABSTOP | ES_NUMBER as u32,
            position,
            self.theme.font,
        );
        unsafe { SendMessageW(edit, EM_SETLIMITTEXT, limit, 0) };
        edit
    }

    fn slider(&self, id: u16, position: [i32; 4], min: i32, max: i32) -> HWND {
        // A native trackbar keeps keyboard and accessibility support.
        let item = self.control(
            TRACKBAR_CLASSW,
            "",
            id,
            WS_TABSTOP | TBS_NOTICKS,
            position,
            self.theme.font,
        );
        unsafe {
            SendMessageW(item, TBM_SETRANGEMIN, 0, min as isize);
            SendMessageW(item, TBM_SETRANGEMAX, 0, max as isize);
            SendMessageW(item, TBM_SETPAGESIZE, 0, 10);
        }
        item
    }
}

pub struct Controls {
    pub elements: Vec<(Option<Page>, HWND)>,
    pub page_title: HWND,
    pub machine: HWND,
    pub supply: HWND,
    pub power_actual: HWND,
    pub profile: HWND,
    pub numbers: [HWND; 4],
    pub temp: HWND,
    pub color_combo: HWND,
    pub firmware: HWND,
    pub detail: HWND,
    pub status: HWND,
    pub dashboard: [HWND; 6],
    pub cooling_status: HWND,
    pub graph_status: HWND,
    pub boost: HWND,
    pub charge: HWND,
    pub brightness_status: HWND,
    pub audio_status: HWND,
    pub disks: HWND,
    pub lighting_status: HWND,
}

impl Controls {
    pub fn build(parent: HWND, theme: &Theme, ru: bool) -> Self {
        let b = Builder::new(parent, theme, ru);
        b.large([20, 26, 160, 40], ("OpenGCC", "OpenGCC"));
        for (i, page) in Page::ALL.into_iter().enumerate() {
            b.button(
                NAV_FIRST + i as u16,
                [15, 112 + 49 * i as i32, 155, 37],
                page.label(),
            );
        }
        let page_title = b.large([222, 25, 440, 40], Page::General.label());
        let machine = b.text(
            [223, 68, 470, 21],
            ("Detecting hardware…", "Определение оборудования…"),
        );
        let supply = b.text([695, 69, 267, 20], ("", ""));
        let status = b.text([220, 608, 750, 28], ("", ""));

        b.page.set(Some(Page::General));
        b.heading(
            [220, 127, 344, 26],
            ("Power and battery", "Питание и аккумулятор"),
        );
        let profile = b.combo(
            PROFILE,
            [220, 163, 195, 135],
            &[
                ("Balanced", "Баланс"),
                ("Performance", "Производительность"),
                ("Battery saver", "Экономия заряда"),
                ("Custom", "Пользовательский"),
            ],
        );
        b.button(APPLY_POWER, [426, 160, 139, 32], ("Apply", "Применить"));
        let power_actual = b.text([220, 205, 345, 24], ("", ""));
        b.text(
            [220, 239, 345, 20],
            ("Battery charge limit", "Предел заряда"),
        );
        let charge = b.combo(
            CHARGE,
            [220, 262, 345, 112],
            &[
                ("Full capacity · 100%", "Полная ёмкость · 100%"),
                ("Balanced · 80%", "Баланс · 80%"),
                ("Battery care · 60%", "Ресурс батареи · 60%"),
            ],
        );
        b.heading(
            [220, 358, 345, 24],
            ("Display color and GPU", "Цвет дисплея и GPU"),
        );
        b.text(
            [220, 396, 330, 20],
            ("Color temperature", "Цветовая температура"),
        );
        let color_combo = b.combo(
            TARGET_COLOR,
            [220, 424, 130, 140],
            &[
                ("5800 K", "5800 К"),
                ("6000 K", "6000 К"),
                ("6500 K", "6500 К"),
                ("6800 K", "6800 К"),
                ("Custom", "Своя"),
            ],
        );
        let temp = b.edit([363, 424, 64, 25], 4);
        b.button(
            APPLY_COLOR,
            [440, 420, 125, 32],
            ("Apply color", "Применить"),
        );
        b.button(
            RESTORE_COLOR,
            [220, 465, 143, 32],
            ("Native color", "Исходный цвет"),
        );
        b.text([220, 515, 115, 22], ("GPU boost", "Ускорение GPU"));
        let boost = b.combo(
            BOOST,
            [341, 511, 224, 92],
            &[
                ("Off", "Выкл."),
                ("NVIDIA Dynamic Boost", "NVIDIA Dynamic Boost"),
            ],
        );
        b.text(
            [220, 550, 340, 20],
            (
                "NVIDIA driver and firmware control",
                "Управление через драйвер и прошивку",
            ),
        );

        b.heading([617, 127, 345, 25], ("Device controls", "Устройства"));
        b.text([617, 165, 230, 21], ("Panel brightness", "Яркость дисплея"));
        let brightness_status = b.text([897, 165, 60, 22], ("—", "—"));
        b.slider(DISPLAY_LEVEL, [617, 193, 345, 32], 0, 100);
        b.text([617, 246, 230, 21], ("Speaker volume", "Громкость"));
        let audio_status = b.text([897, 246, 60, 22], ("—", "—"));
        b.slider(AUDIO_LEVEL, [617, 274, 345, 32], 0, 100);
        b.button(MUTE, [617, 317, 166, 32], ("Mute", "Выключить звук"));
        b.button(
            PROJECT,
            [795, 317, 169, 32],
            ("Project display", "Вывод на экран"),
        );
        b.button(WIFI, [617, 365, 166, 32], ("Wi-Fi", "Wi-Fi"));
        b.button(BLUETOOTH, [795, 365, 169, 32], ("Bluetooth", "Bluetooth"));
        b.button(
            WINDOWS_WIFI,
            [617, 406, 166, 32],
            ("Wi-Fi settings", "Настройки Wi-Fi"),
        );
        b.button(
            WINDOWS_BLUETOOTH,
            [795, 406, 169, 32],
            ("Bluetooth settings", "Настройки Bluetooth"),
        );
        b.button(NIGHT, [617, 471, 166, 32], ("Night light", "Ночной свет"));
        b.button(
            GRAPHICS,
            [795, 471, 169, 32],
            ("Graphics settings", "Настройки графики"),
        );

        b.button(
            OPEN_HARDWARE,
            [617, 529, 347, 34],
            (
                "Configure AORUS hardware access",
                "Настроить доступ к оборудованию AORUS",
            ),
        );

        b.page.set(Some(Page::Dashboard));
        let labels = [
            ("CPU temperature", "Температура CPU"),
            ("GPU temperature", "Температура GPU"),
            ("Battery", "Аккумулятор"),
            ("Fan 1", "Вентилятор 1"),
            ("Fan 2", "Вентилятор 2"),
            ("Memory in use", "Занято памяти"),
        ];
        let dashboard = std::array::from_fn(|i| {
            let x = 220 + (i % 3) as i32 * 265;
            let y = 133 + (i / 3) as i32 * 131;
            b.heading([x, y, 221, 24], labels[i]);
            b.large([x, y + 40, 222, 45], ("—", "—"))
        });
        b.heading(
            [220, 395, 742, 26],
            ("Firmware connection", "Подключение к прошивке"),
        );
        let firmware = b.text([220, 433, 735, 24], ("Checking…", "Проверка…"));
        let detail = b.text([220, 469, 735, 78], ("", ""));
        b.button(REFRESH, [220, 542, 180, 31], ("Recheck", "Перепроверить"));
        b.button(
            SETUP_HELP,
            [414, 542, 223, 31],
            ("Setup instructions", "Инструкция по настройке"),
        );

        b.page.set(Some(Page::Cooling));
        b.heading([220, 127, 188, 23], ("Fan profiles", "Режимы вентиляторов"));
        for (i, text) in [
            ("Standard", "Стандартный"),
            ("Performance", "Производительный"),
            ("Quiet", "Экономичный"),
            ("Turbo · 100%", "Турбо · 100%"),
        ]
        .into_iter()
        .enumerate()
        {
            b.button(
                FAN_PRESET + i as u16,
                [220, 161 + 46 * i as i32, 184, 34],
                text,
            );
        }
        let cooling_status = b.text([220, 365, 180, 108], ("", ""));
        b.text(
            [220, 500, 182, 55],
            ("Fn + Esc · maximum fans", "Fn + Esc · максимум оборотов"),
        );
        b.heading(
            [455, 128, 510, 25],
            ("Custom fan curve", "Пользовательская кривая"),
        );
        let graph_status = b.text(
            [455, 159, 505, 24],
            (
                "Read the curve from firmware to edit it.",
                "Прочитайте кривую из прошивки для редактирования.",
            ),
        );
        b.button(
            CURVE_READ,
            [455, 532, 152, 34],
            ("Read from firmware", "Считать из EC"),
        );
        b.button(
            GRAPH_RESET,
            [623, 532, 145, 34],
            ("Reset edits", "Сбросить правки"),
        );
        b.button(
            CURVE_APPLY,
            [784, 532, 180, 34],
            ("Apply dynamic curve", "Применить кривую"),
        );

        b.page.set(Some(Page::Lighting));
        b.heading(
            [222, 133, 741, 26],
            ("Keyboard lighting", "Подсветка клавиатуры"),
        );
        let lighting_status = b.text(
            [222, 174, 734, 63],
            (
                "Detecting the keyboard controller…",
                "Определение контроллера подсветки…",
            ),
        );
        b.text(
            [222, 258, 330, 21],
            ("Keyboard brightness", "Яркость клавиатуры"),
        );
        b.slider(RGB_BRIGHTNESS, [222, 289, 440, 32], 0, 100);
        b.button(
            RGB_APPLY,
            [681, 282, 260, 36],
            ("Apply lighting", "Применить подсветку"),
        );
        b.text([222, 344, 330, 21], ("Static color", "Постоянный цвет"));
        b.combo(
            RGB_COLOR,
            [222, 371, 440, 224],
            &[
                ("Keep current effect", "Сохранить текущий эффект"),
                ("White", "Белый"),
                ("Red", "Красный"),
                ("Green", "Зелёный"),
                ("Blue", "Синий"),
                ("Purple", "Фиолетовый"),
            ],
        );
        b.button(
            RGB_REFRESH,
            [222, 456, 215, 34],
            ("Read current lighting", "Считать подсветку"),
        );
        b.text(
            [452, 454, 496, 68],
            (
                "Fn + Space retains its firmware behavior.",
                "Fn + пробел обрабатывается прошивкой клавиатуры.",
            ),
        );

        b.page.set(Some(Page::Disks));
        b.heading(
            [220, 129, 730, 25],
            ("Physical drives", "Физические накопители"),
        );
        let disks = b.text([220, 190, 735, 333], ("", ""));
        b.button(DISK_REFRESH, [220, 529, 177, 33], ("Refresh", "Обновить"));
        b.button(
            DISK_SETTINGS,
            [418, 529, 212, 33],
            ("Windows storage", "Хранилище Windows"),
        );

        b.page.set(Some(Page::Settings));
        b.heading([220, 129, 740, 25], ("OpenGCC", "OpenGCC"));
        b.combo(
            LANGUAGE,
            [220, 165, 154, 90],
            &[("English", "English"), ("Русский", "Русский")],
        );
        b.check(
            AUTOSTART,
            [400, 169, 359, 23],
            ("Start in tray at sign-in", "Запускать в трее при входе"),
        );
        b.check(
            OSD,
            [220, 211, 366, 24],
            (
                "Show fan mode notifications",
                "Показывать уведомления о вентиляторах",
            ),
        );
        b.check(
            WRITE_ACCESS,
            [220, 247, 682, 23],
            (
                "Enable AORUS hardware writes",
                "Разрешить аппаратное управление AORUS",
            ),
        );
        b.heading(
            [220, 329, 724, 28],
            ("Windows power profile", "Настройка плана Windows"),
        );
        b.text([456, 366, 172, 26], ("On AC", "От сети"));
        b.text([621, 366, 210, 26], ("On battery", "От аккумулятора"));
        b.text([220, 405, 217, 26], ("Maximum CPU, %", "Максимум CPU, %"));
        b.text(
            [220, 450, 217, 26],
            ("Energy preference, %", "Экономия, EPP %"),
        );
        let numbers = [
            b.edit([456, 401, 108, 27], 3),
            b.edit([621, 401, 108, 27], 3),
            b.edit([456, 446, 108, 27], 3),
            b.edit([621, 446, 108, 27], 3),
        ];
        b.button(
            RESTORE_POWER,
            [220, 522, 241, 34],
            ("Restore previous power plan", "Вернуть предыдущий план"),
        );
        b.button(
            QUIT,
            [765, 522, 197, 34],
            ("Exit OpenGCC", "Выйти из OpenGCC"),
        );
        Self {
            elements: b.controls.into_inner(),
            page_title,
            machine,
            supply,
            power_actual,
            profile,
            numbers,
            temp,
            color_combo,
            firmware,
            detail,
            status,
            dashboard,
            cooling_status,
            graph_status,
            boost,
            charge,
            brightness_status,
            audio_status,
            disks,
            lighting_status,
        }
    }

    pub fn show(&self, page: Page) {
        for &(owner, handle) in &self.elements {
            unsafe {
                ShowWindow(
                    handle,
                    if owner.is_none() || owner == Some(page) {
                        SW_SHOWNA
                    } else {
                        SW_HIDE
                    },
                );
            }
        }
    }

    pub fn remove(&self) {
        for &(_, handle) in &self.elements {
            unsafe {
                DestroyWindow(handle);
            }
        }
    }
}
