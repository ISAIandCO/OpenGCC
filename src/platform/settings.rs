use std::io;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Win32::System::Registry::*;

use super::{check, wide};

const KEY: &str = "Software\\OpenGCC";
static SESSION_ONLY: AtomicBool = AtomicBool::new(false);
static HARDWARE_CONTROL: AtomicBool = AtomicBool::new(false);
static FAN_RESTORE_PENDING: AtomicBool = AtomicBool::new(false);

pub fn use_hardware_session() {
    SESSION_ONLY.store(true, Ordering::Relaxed);
}

pub fn hardware_session() -> bool {
    SESSION_ONLY.load(Ordering::Relaxed)
}

fn session_flag(name: &str) -> Option<&'static AtomicBool> {
    match name {
        "HardwareControl" => Some(&HARDWARE_CONTROL),
        "FanRestorePending" => Some(&FAN_RESTORE_PENDING),
        _ => None,
    }
}

fn read<const N: usize>(key: &str, name: &str, flags: u32) -> Option<[u8; N]> {
    let mut value = [0u8; N];
    let mut size = N as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            flags,
            null_mut(),
            value.as_mut_ptr().cast(),
            &mut size,
        )
    };
    (status == 0 && size as usize == N).then_some(value)
}

fn write(key: &str, name: &str, kind: u32, bytes: &[u8]) -> io::Result<()> {
    let mut handle = null_mut();
    check(unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wide(key).as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            null(),
            &mut handle,
            null_mut(),
        )
    })?;
    let result = check(unsafe {
        RegSetValueExW(
            handle,
            wide(name).as_ptr(),
            0,
            kind,
            bytes.as_ptr(),
            bytes.len() as u32,
        )
    });
    unsafe { RegCloseKey(handle) };
    result
}

pub fn read_num(name: &str) -> Option<u32> {
    if hardware_session() {
        return session_flag(name).map(|value| u32::from(value.load(Ordering::Relaxed)));
    }
    read(KEY, name, RRF_RT_REG_DWORD).map(u32::from_le_bytes)
}

pub fn write_num(name: &str, value: u32) -> io::Result<()> {
    if hardware_session() {
        if let Some(flag) = session_flag(name) {
            flag.store(value != 0, Ordering::Relaxed);
        }
        return Ok(());
    }
    write(KEY, name, REG_DWORD, &value.to_le_bytes())
}

pub fn read_bytes<const N: usize>(name: &str) -> Option<[u8; N]> {
    if hardware_session() {
        None
    } else {
        read(KEY, name, RRF_RT_REG_BINARY)
    }
}

pub fn oem_cached_curve<const N: usize>() -> Option<[u8; N]> {
    if hardware_session() {
        None
    } else {
        read("Software\\GCC", "CustomFanTable", RRF_RT_REG_BINARY)
    }
}

pub fn write_bytes(name: &str, value: &[u8]) -> io::Result<()> {
    if hardware_session() {
        return Ok(());
    }
    write(KEY, name, REG_BINARY, value)
}
