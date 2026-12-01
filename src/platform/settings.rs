use std::io;
use std::ptr::{null, null_mut};
use windows_sys::Win32::System::Registry::*;

use super::{check, wide};

const KEY: &str = "Software\\OpenGCC";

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
    read(KEY, name, RRF_RT_REG_DWORD).map(u32::from_le_bytes)
}

pub fn write_num(name: &str, value: u32) -> io::Result<()> {
    write(KEY, name, REG_DWORD, &value.to_le_bytes())
}

pub fn read_bytes<const N: usize>(name: &str) -> Option<[u8; N]> {
    read(KEY, name, RRF_RT_REG_BINARY)
}

pub fn oem_cached_curve<const N: usize>() -> Option<[u8; N]> {
    read("Software\\GCC", "CustomFanTable", RRF_RT_REG_BINARY)
}

pub fn write_bytes(name: &str, value: &[u8]) -> io::Result<()> {
    write(KEY, name, REG_BINARY, value)
}
