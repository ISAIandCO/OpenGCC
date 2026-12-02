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

use crate::model::{Hotkey, hid_action};

const USAGES: [(u16, u16); 5] = [
    (0xff00, 0xff00),
    (0xff01, 0x2209),
    (0xff02, 1),
    (0x0c, 1),
    (1, 0x0c),
];

const DEVICE_KEYS: [Hotkey; 3] = [Hotkey::Wifi, Hotkey::BrightnessDown, Hotkey::BrightnessUp];
const FIRST_TIMER: usize = 100;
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
    Vendor(Hotkey),
    Native(Hotkey),
}

#[derive(Clone, Copy)]
enum Companion {
    Vendor(Instant),
    Native(Instant),
}

impl Companion {
    fn should_schedule(current: Option<Self>, now: Instant) -> bool {
        match current {
            Some(Self::Vendor(_)) => false,
            Some(Self::Native(prior)) => now.duration_since(prior) >= NATIVE_WAIT,
            None => true,
        }
    }
}

#[derive(Default)]
pub struct DeviceKeys {
    observed: [Option<Companion>; DEVICE_KEYS.len()],
    brightness: Option<u8>,
}

impl DeviceKeys {
    pub fn input(&mut self, window: HWND, input: Input) -> Option<Hotkey> {
        let key = match input {
            Input::Vendor(key) | Input::Native(key) => key,
        };
        let Some(index) = DEVICE_KEYS.iter().position(|&candidate| candidate == key) else {
            return Some(key);
        };
        let now = Instant::now();
        let timer = FIRST_TIMER + index;
        match input {
            Input::Native(_) => {
                if matches!(self.observed[index], Some(Companion::Vendor(_))) {
                    unsafe { KillTimer(window, timer) };
                }
                self.observed[index] = Some(Companion::Native(now));
            }
            Input::Vendor(_) if Companion::should_schedule(self.observed[index], now) => {
                // Give a standard Windows report from the same press time to arrive.
                if unsafe { SetTimer(window, timer, NATIVE_WAIT.as_millis() as u32, None) } != 0 {
                    self.observed[index] = Some(Companion::Vendor(now));
                }
            }
            Input::Vendor(_) => {}
        }
        None
    }

    pub fn brightness(&mut self, window: HWND, value: u8) -> Option<Hotkey> {
        let key = match value.cmp(&self.brightness.replace(value)?) {
            std::cmp::Ordering::Greater => Hotkey::BrightnessUp,
            std::cmp::Ordering::Less => Hotkey::BrightnessDown,
            std::cmp::Ordering::Equal => return None,
        };
        let _ = self.input(window, Input::Native(key));
        Some(key)
    }

    pub fn timeout(&mut self, window: HWND, timer: usize) -> Option<Hotkey> {
        let index = timer.checked_sub(FIRST_TIMER)?;
        let slot = self.observed.get_mut(index)?;
        let Some(Companion::Vendor(at)) = *slot else {
            return None;
        };
        if at.elapsed() < NATIVE_WAIT {
            return None;
        }
        *slot = None;
        unsafe { KillTimer(window, timer) };
        Some(DEVICE_KEYS[index])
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

pub fn raw(input: LPARAM) -> Option<Input> {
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
    if matches!(usage, (0x0c, 1) | (1, 0x0c)) {
        return reports
            .chunks_exact(size)
            .find_map(|report| native_action(header.hDevice, usage.0, report))
            .map(Input::Native);
    }
    if size < 4 {
        return None;
    }
    reports.chunks_exact(size).find_map(|report| {
        report[4..]
            .iter()
            .all(|&b| b == 0)
            .then(|| hid_action(&report[..4]))
            .flatten()
            .map(Input::Vendor)
    })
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
    fn defer_vendor_only_if_native_report_has_not_arrived() {
        let now = Instant::now();
        assert!(Companion::should_schedule(None, now));
        assert!(!Companion::should_schedule(
            Some(Companion::Vendor(now)),
            now
        ));
        assert!(!Companion::should_schedule(
            Some(Companion::Native(now)),
            now
        ));
        assert!(Companion::should_schedule(
            Some(Companion::Native(now)),
            now + NATIVE_WAIT,
        ));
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

pub fn subscribe(emit: impl Fn(u8, u8) -> bool + Send + 'static) -> Subscription {
    let (stop, closed) = oneshot::channel();
    let thread = thread::spawn(move || {
        block_on(async {
            let Ok(wmi) = wmi::WMIConnection::with_namespace_path("ROOT\\WMI") else {
                return;
            };
            let Ok(events) = wmi.async_raw_notification::<Event>("SELECT * FROM OpenGCC_SE4_Event")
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
