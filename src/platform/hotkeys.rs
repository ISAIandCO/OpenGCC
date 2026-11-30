use std::io;
use std::ptr::null_mut;
use std::thread;

use futures::{StreamExt, channel::oneshot, executor::block_on, future::Either};
use serde::Deserialize;
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::UI::Input::*;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

use super::WM_ACPI_KEY;
use crate::model::{Hotkey, hid_action};

const USAGES: [(u16, u16); 3] = [(0xff00, 0xff00), (0xff01, 0x2209), (0xff02, 1)];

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

pub fn raw(input: LPARAM) -> Option<Hotkey> {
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
        || (length as usize) < header_size + 12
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
        || !matches!(hid.dwProductId, 0x7a38..=0x7a3b | 0x7a3f..=0x7a41 | 0x7a44..=0x7a45 | 0x7a5a | 0x8000..=0x8009 | 0x8100..=0x8107)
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
    if size < 4 || count == 0 {
        return None;
    }
    let end = 8usize.checked_add(size.checked_mul(count)?)?;
    let reports = payload.get(8..end)?;
    reports.chunks_exact(size).find_map(|report| {
        report[4..]
            .iter()
            .all(|&b| b == 0)
            .then(|| hid_action(&report[..4]))
            .flatten()
    })
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "Data")]
    data: Vec<u8>,
}

pub fn subscribe(window: HWND) -> oneshot::Sender<()> {
    let (stop, closed) = oneshot::channel();
    let window = window as usize;
    thread::spawn(move || {
        block_on(async {
            let Ok(wmi) = wmi::WMIConnection::with_namespace_path("ROOT\\WMI") else {
                return;
            };
            let Ok(events) = wmi.async_raw_notification::<Event>("SELECT * FROM GB_WMIACPI_Event")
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
                {
                    unsafe {
                        PostMessageW(
                            window as HWND,
                            WM_ACPI_KEY,
                            usize::from(*code),
                            isize::from(*state),
                        )
                    };
                }
            }
        });
    });
    stop
}
