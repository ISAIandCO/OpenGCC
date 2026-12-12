use std::collections::VecDeque;
use std::io;
use std::ptr::null_mut;
use std::thread;
use std::time::{Duration, Instant};

use futures::{StreamExt, channel::oneshot, executor::block_on, future::Either};
use serde::Deserialize;
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HIDP_STATUS_SUCCESS, HidP_GetUsages, HidP_Input,
};
use windows_sys::Win32::Foundation::{HANDLE, HWND, LPARAM};
use windows_sys::Win32::System::Power::POWERBROADCAST_SETTING;
use windows_sys::Win32::UI::Input::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};
use windows_sys::core::GUID;

use crate::model::{FirmwareProfile, Hotkey, hid_action};

const USAGES: [(u16, u16); 5] = [
    (0xff00, 0xff00),
    (0xff01, 0x2209),
    (0xff02, 1),
    (0x0c, 1),
    (1, 0x0c),
];

pub const WIFI_TIMER: usize = 100;
const NATIVE_WAIT: Duration = Duration::from_millis(150);
pub const BRIGHTNESS_CHANGED: GUID = GUID::from_u128(0x8ffee2c6_2d01_46be_adb9_398addc5b4ff);

pub unsafe fn changed_brightness(data: LPARAM) -> Option<u8> {
    let update = unsafe { (data as *const POWERBROADCAST_SETTING).as_ref()? };
    let guid = update.PowerSetting;
    if guid.data1 != BRIGHTNESS_CHANGED.data1
        || guid.data2 != BRIGHTNESS_CHANGED.data2
        || guid.data3 != BRIGHTNESS_CHANGED.data3
        || guid.data4 != BRIGHTNESS_CHANGED.data4
        || update.DataLength != size_of::<u32>() as u32
    {
        return None;
    }
    let value = unsafe {
        (data as *const u8)
            .add(std::mem::offset_of!(POWERBROADCAST_SETTING, Data))
            .cast::<u32>()
            .read_unaligned()
    };
    (value <= 100).then_some(value as u8)
}

#[derive(Clone, Copy)]
pub enum Input {
    Vendor(Hotkey, (u16, u16)),
    Native(Hotkey),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Hid,
    Acpi,
}

#[derive(Default)]
pub struct PairedEvents(VecDeque<(Source, Instant)>);

impl PairedEvents {
    pub fn first(&mut self, source: Source, now: Instant) -> bool {
        const WINDOW: Duration = Duration::from_millis(300);
        self.0.retain(|&(_, at)| now.duration_since(at) < WINDOW);
        if let Some(match_index) = self.0.iter().position(|&(origin, _)| origin != source) {
            self.0.remove(match_index);
            false
        } else {
            self.0.push_back((source, now));
            true
        }
    }
}

#[derive(Default)]
pub struct WifiKey {
    vendor: VecDeque<Instant>,
    native: VecDeque<Instant>,
}

impl WifiKey {
    fn observe(&mut self, vendor: bool, now: Instant) {
        self.native
            .retain(|&at| now.duration_since(at) < NATIVE_WAIT);
        if vendor {
            if self.native.pop_front().is_none() {
                self.vendor.push_back(now);
            }
        } else if let Some(index) = self
            .vendor
            .iter()
            .position(|&at| now.duration_since(at) < NATIVE_WAIT)
        {
            self.vendor.remove(index);
        } else {
            self.native.push_back(now);
        }
    }

    fn expire(&mut self, now: Instant) -> usize {
        let count = self
            .vendor
            .iter()
            .take_while(|&&at| now.duration_since(at) >= NATIVE_WAIT)
            .count();
        self.vendor.drain(..count);
        count
    }

    pub fn input(&mut self, window: HWND, vendor: bool) {
        let now = Instant::now();
        self.observe(vendor, now);
        self.arm(window, now);
    }

    pub fn timeout(&mut self, window: HWND) -> usize {
        let now = Instant::now();
        let count = self.expire(now);
        self.arm(window, now);
        count
    }

    fn arm(&self, window: HWND, now: Instant) {
        unsafe {
            if let Some(at) = self.vendor.front() {
                let remaining = NATIVE_WAIT.saturating_sub(now.duration_since(*at));
                SetTimer(window, WIFI_TIMER, remaining.as_millis() as u32 + 1, None);
            } else {
                KillTimer(window, WIFI_TIMER);
            }
        }
    }
}

pub fn register(window: HWND) -> io::Result<()> {
    let devices = USAGES.map(|(page, usage)| RAWINPUTDEVICE {
        usUsagePage: page,
        usUsage: usage,
        dwFlags: RIDEV_INPUTSINK,
        hwndTarget: window,
    });
    if unsafe {
        RegisterRawInputDevices(
            devices.as_ptr(),
            devices.len() as u32,
            size_of::<RAWINPUTDEVICE>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn raw(input: LPARAM, emit: impl FnMut(Input)) {
    let _ = decode_raw(input, emit);
}

fn decode_raw(input: LPARAM, mut emit: impl FnMut(Input)) -> Option<()> {
    let header_size = size_of::<RAWINPUTHEADER>();
    let mut length = 0u32;
    let input = input as HRAWINPUT;
    if unsafe {
        GetRawInputData(
            input,
            RID_INPUT,
            null_mut(),
            &mut length,
            header_size as u32,
        )
    } != 0
        || length as usize > 512
        || (length as usize) < header_size + 9
    {
        return None;
    }
    let mut data = [0u64; 64];
    if unsafe {
        GetRawInputData(
            input,
            RID_INPUT,
            data.as_mut_ptr().cast(),
            &mut length,
            header_size as u32,
        )
    } != length
    {
        return None;
    }
    let header = unsafe { &*data.as_ptr().cast::<RAWINPUTHEADER>() };
    if header.dwType != RIM_TYPEHID || header.hDevice.is_null() || header.dwSize != length {
        return None;
    }
    let mut device: RID_DEVICE_INFO = unsafe { std::mem::zeroed() };
    let mut size = size_of_val(&device) as u32;
    device.cbSize = size;
    if unsafe {
        GetRawInputDeviceInfoW(
            header.hDevice,
            RIDI_DEVICEINFO,
            (&mut device as *mut RID_DEVICE_INFO).cast(),
            &mut size,
        )
    } == u32::MAX
        || device.dwType != RIM_TYPEHID
    {
        return None;
    }
    let hid = unsafe { device.Anonymous.hid };
    if !USAGES.contains(&(hid.usUsagePage, hid.usUsage))
        || !matches!(hid.dwVendorId, 0x1044 | 0x0414)
        || !matches!(hid.dwProductId, 0x7a38..=0x7a41 | 0x7a44..=0x7a45 | 0x7a5a | 0x8000..=0x8009 | 0x8100..=0x8107)
    {
        return None;
    }
    let payload = unsafe {
        std::slice::from_raw_parts(
            data.as_ptr().cast::<u8>().add(header_size),
            length as usize - header_size,
        )
    };
    let size = u32::from_ne_bytes(payload[..4].try_into().ok()?) as usize;
    let count = u32::from_ne_bytes(payload[4..8].try_into().ok()?) as usize;
    if size == 0 || count == 0 {
        return None;
    }
    let end = 8usize.checked_add(size.checked_mul(count)?)?;
    let reports = payload.get(8..end)?;
    let usage = (hid.usUsagePage, hid.usUsage);
    for report in reports.chunks_exact(size) {
        if matches!(usage, (0x0c, 1) | (1, 0x0c)) {
            if let Some(key) = native_action(header.hDevice, usage.0, report) {
                emit(Input::Native(key));
            }
        } else if size >= 4
            && report[4..].iter().all(|&b| b == 0)
            && let Some(key) = hid_action(&report[..4])
        {
            emit(Input::Vendor(key, usage));
        }
    }
    Some(())
}

fn native_action(device: HANDLE, page: u16, report: &[u8]) -> Option<Hotkey> {
    let mut size = 0u32;
    if unsafe { GetRawInputDeviceInfoW(device, RIDI_PREPARSEDDATA, null_mut(), &mut size) } != 0
        || !(1..=16_384).contains(&size)
    {
        return None;
    }
    let mut preparsed = vec![0u64; (size as usize).div_ceil(size_of::<u64>())];
    if unsafe {
        GetRawInputDeviceInfoW(
            device,
            RIDI_PREPARSEDDATA,
            preparsed.as_mut_ptr().cast(),
            &mut size,
        )
    } != size
    {
        return None;
    }
    let mut usages = [0u16; 16];
    let mut count = usages.len() as u32;
    if unsafe {
        HidP_GetUsages(
            HidP_Input,
            page,
            0,
            usages.as_mut_ptr(),
            &mut count,
            preparsed.as_ptr() as isize,
            report.as_ptr().cast_mut(),
            report.len() as u32,
        )
    } != HIDP_STATUS_SUCCESS
    {
        return None;
    }
    usages
        .get(..count as usize)?
        .iter()
        .find_map(|usage| match (page, usage) {
            (0x0c, 0x006f) => Some(Hotkey::BrightnessUp),
            (0x0c, 0x0070) => Some(Hotkey::BrightnessDown),
            (1, 0x00c6 | 0x00c8) => Some(Hotkey::Wifi),
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_only_companion_events_and_preserves_same_source_repeats() {
        let now = Instant::now();
        let mut events = PairedEvents::default();
        assert!(events.first(Source::Hid, now));
        assert!(events.first(Source::Hid, now + Duration::from_millis(30)));
        assert!(!events.first(Source::Acpi, now + Duration::from_millis(40)));
        assert!(!events.first(Source::Acpi, now + Duration::from_millis(50)));
        assert!(events.first(Source::Acpi, now + Duration::from_millis(60)));
        assert!(!events.first(Source::Hid, now + Duration::from_millis(70)));
        assert!(events.first(Source::Hid, now + Duration::from_millis(80)));
        assert!(events.first(Source::Acpi, now + Duration::from_millis(400)));
    }

    #[test]
    fn wifi_matches_one_native_event_and_preserves_unmatched_presses() {
        let now = Instant::now();
        let mut keys = WifiKey::default();
        keys.observe(false, now);
        keys.observe(true, now + Duration::from_millis(1));
        keys.observe(true, now + Duration::from_millis(10));
        keys.observe(true, now + Duration::from_millis(20));
        keys.observe(true, now + Duration::from_millis(30));
        keys.observe(false, now + Duration::from_millis(40));
        assert_eq!(keys.expire(now + Duration::from_millis(175)), 1);
        assert_eq!(keys.expire(now + Duration::from_millis(190)), 1);
    }
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "Data")]
    data: Vec<u8>,
}

pub struct Subscription {
    stop: Option<oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub fn subscribe(
    profile: FirmwareProfile,
    emit: impl Fn(u8, u8) -> bool + Send + 'static,
) -> Subscription {
    let (stop, closed) = oneshot::channel();
    let thread = thread::spawn(move || {
        block_on(async {
            let Ok(wmi) = wmi::WMIConnection::with_namespace_path("ROOT\\WMI") else {
                return;
            };
            let (_, _, class) = profile.wmi_classes();
            let Ok(events) = wmi.async_raw_notification::<Event>(format!("SELECT * FROM {class}"))
            else {
                return;
            };
            let mut events = std::pin::pin!(events);
            let mut closed = closed;
            while let Either::Left((Some(item), pending)) =
                futures::future::select(events.next(), closed).await
            {
                closed = pending;
                if let Ok(event) = item
                    && let [code, state, _, _] = event.data.as_slice()
                    && matches!(*code, 202 | 204 | 246)
                    && !emit(*code, *state)
                {
                    break;
                }
            }
        });
    });
    Subscription {
        stop: Some(stop),
        thread: Some(thread),
    }
}
