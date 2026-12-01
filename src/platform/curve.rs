use super::ui::{self, ACCENT, BACK, LINE, QUIET, Theme};
use crate::model::{Curve, MAX_DUTY, curve_len, move_curve_point, safe_curve};
use windows_sys::Win32::Foundation::{COLORREF, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::*;

const PLOT: [i32; 4] = [503, 214, 439, 260];
const AREA: [i32; 4] = [451, 185, 512, 335];

#[derive(Default)]
pub struct Editor {
    original: Option<Curve>,
    draft: Option<Curve>,
    marker: Option<usize>,
    pub dragging: bool,
}

impl Editor {
    pub fn from_saved(draft: Option<Curve>) -> Self {
        Self {
            draft,
            ..Default::default()
        }
    }

    pub fn loaded(&self) -> bool {
        self.original.is_some()
    }

    pub fn read(&mut self, curve: Curve) -> bool {
        if curve_len(&curve).is_none() {
            self.original = None;
            self.draft = None;
            return false;
        }
        let stored = self.original.is_none().then_some(self.draft).flatten();
        self.original = Some(curve);
        self.draft = stored
            .filter(|draft| safe_curve(&curve, draft))
            .or(Some(curve));
        self.marker = None;
        true
    }

    pub fn reset(&mut self) {
        self.draft = self.original;
        self.marker = None;
    }

    pub fn applicable(&self) -> Option<Curve> {
        let original = self.original?;
        self.draft.filter(|draft| safe_curve(&original, draft))
    }

    fn pos(plot: RECT, temperature: u8, duty: u8) -> POINT {
        POINT {
            x: plot.left + i32::from(temperature) * (plot.right - plot.left) / 100,
            y: plot.bottom - i32::from(duty) * (plot.bottom - plot.top) / i32::from(MAX_DUTY),
        }
    }

    pub fn pick(&mut self, theme: &Theme, x: i32, y: i32) -> bool {
        let Some(data) = self.draft.filter(|_| self.loaded()) else {
            return false;
        };
        let plot = theme.rect(PLOT);
        let hit = data
            .iter()
            .take(curve_len(&data).unwrap_or_default())
            .enumerate()
            .map(|(i, point)| {
                let position = Self::pos(plot, point.temperature, point.duty);
                (i, (position.x - x).abs() + (position.y - y).abs())
            })
            .min_by_key(|(_, distance)| *distance)
            .filter(|(_, distance)| *distance <= theme.scale(20));
        if let Some((index, _)) = hit {
            self.marker = Some(index);
            self.dragging = true;
        }
        hit.is_some()
    }

    pub fn drag(&mut self, theme: &Theme, x: i32, y: i32) -> bool {
        let plot = theme.rect(PLOT);
        let t = (100 * (x - plot.left) / (plot.right - plot.left)).clamp(0, 100) as u8;
        let duty = (i32::from(MAX_DUTY) * (plot.bottom - y) / (plot.bottom - plot.top))
            .clamp(0, i32::from(MAX_DUTY)) as u8;
        self.update(t, duty)
    }

    pub fn arrow(&mut self, key: u32) -> bool {
        let Some((index, draft)) = self.marker.zip(self.draft) else {
            return false;
        };
        let point = draft[index];
        let (temp, duty) = match key {
            0x25 => (point.temperature.saturating_sub(1), point.duty),
            0x27 => (point.temperature.saturating_add(1), point.duty),
            0x26 => (point.temperature, point.duty.saturating_add(3)),
            0x28 => (point.temperature, point.duty.saturating_sub(3)),
            _ => return false,
        };
        self.update(temp, duty)
    }

    fn update(&mut self, temperature: u8, duty: u8) -> bool {
        let Some(index) = self.marker else {
            return false;
        };
        let (Some(original), Some(draft)) = (&self.original, &mut self.draft) else {
            return false;
        };
        move_curve_point(original, draft, index, temperature, duty)
    }

    pub fn status(&self) -> Option<(u8, u32)> {
        let point = self.draft?[self.marker?];
        Some((
            point.temperature,
            (u32::from(point.duty) * 100 + u32::from(MAX_DUTY) / 2) / u32::from(MAX_DUTY),
        ))
    }

    pub fn paint(&self, dc: HDC, theme: &Theme, ru: bool, cpu: Option<u16>) {
        let plot = theme.rect(PLOT);
        theme.fill(dc, AREA, BACK);
        for value in (0..=100).step_by(10) {
            let tx = Self::pos(plot, value, 0).x;
            let py = plot.bottom - i32::from(value) * (plot.bottom - plot.top) / 100;
            line(
                dc,
                POINT { x: tx, y: plot.top },
                POINT {
                    x: tx,
                    y: plot.bottom,
                },
                LINE,
                1,
            );
            line(
                dc,
                POINT {
                    x: plot.left,
                    y: py,
                },
                POINT {
                    x: plot.right,
                    y: py,
                },
                LINE,
                1,
            );
            ui::letter(
                dc,
                RECT {
                    left: tx - theme.scale(14),
                    top: plot.bottom + theme.scale(6),
                    right: tx + theme.scale(16),
                    bottom: plot.bottom + theme.scale(26),
                },
                &value.to_string(),
                theme.font,
                QUIET,
                DT_CENTER | DT_SINGLELINE,
            );
            ui::letter(
                dc,
                RECT {
                    left: plot.left - theme.scale(36),
                    top: py - theme.scale(8),
                    right: plot.left - theme.scale(6),
                    bottom: py + theme.scale(12),
                },
                &value.to_string(),
                theme.font,
                QUIET,
                DT_RIGHT | DT_SINGLELINE,
            );
        }
        ui::letter(
            dc,
            theme.rect([463, 190, 126, 21]),
            if ru {
                "Скорость, %"
            } else {
                "Fan speed, %"
            },
            theme.font,
            QUIET,
            DT_SINGLELINE,
        );
        ui::letter(
            dc,
            theme.rect([755, 501, 184, 20]),
            if ru {
                "Температура, °C"
            } else {
                "Temperature, °C"
            },
            theme.font,
            QUIET,
            DT_RIGHT | DT_SINGLELINE,
        );
        if let Some(current) = cpu.filter(|value| *value <= 100) {
            let x = Self::pos(plot, current as u8, 0).x;
            line(
                dc,
                POINT { x, y: plot.top },
                POINT { x, y: plot.bottom },
                QUIET,
                1,
            );
        }
        let Some(data) = self.draft.filter(|_| self.loaded()) else {
            return;
        };
        let points: Vec<_> = data
            .iter()
            .take(curve_len(&data).unwrap_or_default())
            .map(|point| Self::pos(plot, point.temperature, point.duty))
            .collect();
        for pair in points.windows(2) {
            line(dc, pair[0], pair[1], ACCENT, theme.scale(2).max(1));
        }
        for (i, p) in points.into_iter().enumerate() {
            let radius = theme.scale(if self.marker == Some(i) { 6 } else { 4 });
            ui::fill(
                dc,
                RECT {
                    left: p.x - radius,
                    top: p.y - radius,
                    right: p.x + radius + 1,
                    bottom: p.y + radius + 1,
                },
                ACCENT,
            );
        }
    }
}

fn line(dc: HDC, a: POINT, b: POINT, color: COLORREF, width: i32) {
    let pen = unsafe { CreatePen(PS_SOLID, width, color) };
    unsafe {
        let old = SelectObject(dc, pen);
        MoveToEx(dc, a.x, a.y, std::ptr::null_mut());
        LineTo(dc, b.x, b.y);
        SelectObject(dc, old);
        DeleteObject(pen);
    }
}
