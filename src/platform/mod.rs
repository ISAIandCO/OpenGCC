pub(super) mod bridge;
mod devices;
mod display;
mod firmware;
mod hardware_helper;
mod hotkeys;
mod lighting;
mod power;
mod settings;

use std::io;
use windows_sys::Win32::UI::WindowsAndMessaging::WM_APP;
use windows_sys::core::{GUID, PCWSTR, w};

const INSTANCE_MUTEX: PCWSTR = w!("Local\\OpenGCC.ControlPanel");
const WM_WORK: u32 = WM_APP + 1;
const WM_ACPI_KEY: u32 = WM_APP + 3;
const GUID_BATTERY: GUID = GUID::from_u128(0xa7ad8041_b45a_4cae_87a3_eecbb468a9e1);

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

fn check(status: u32) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}
