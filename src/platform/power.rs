use std::io;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NOT_FOUND, LocalFree};
use windows_sys::Win32::System::Power::*;
use windows_sys::core::GUID;

use super::{check, settings, wide};
use crate::model::PowerProfile;

pub const AC_DC_SOURCE: GUID = GUID::from_u128(0x5d3e9a59_e9d5_4b00_a6bd_ff34ff516548);
pub const PLAN_CHANGED: GUID = GUID::from_u128(0x31f9f286_5084_42fe_b720_2b0264993763);
const CPU_GROUP: GUID = GUID::from_u128(0x54533251_82be_4824_96c1_47b60b740d00);
const CPU_MAX: GUID = GUID::from_u128(0xbc5038f7_23e0_4960_96da_33abaf5935ec);
const CPU_EPP: GUID = GUID::from_u128(0x36687f9e_e3a5_4dbf_b1dc_15eb381c6863);
const VIDEO_GROUP: GUID = GUID::from_u128(0x7516b95f_f776_4464_8c53_06167f40cc99);
const BRIGHTNESS: GUID = GUID::from_u128(0xaded5e82_b909_4619_9949_f5d71dac0bcb);
const BALANCED: GUID = GUID::from_u128(0x381b4222_f694_41f0_9685_ff5bb260df2e);
const MANAGED: [GUID; 2] = [
    GUID::from_u128(0x59dd82fd_601a_43e7_a11c_d9bd37aef1cd),
    GUID::from_u128(0x6251b1b8_611c_4aeb_94ac_44c2f68b563b),
];

fn bytes(guid: GUID) -> [u8; 16] {
    let mut result = [0; 16];
    result[0..4].copy_from_slice(&guid.data1.to_le_bytes());
    result[4..6].copy_from_slice(&guid.data2.to_le_bytes());
    result[6..8].copy_from_slice(&guid.data3.to_le_bytes());
    result[8..].copy_from_slice(&guid.data4);
    result
}

fn from_bytes(data: [u8; 16]) -> GUID {
    GUID {
        data1: u32::from_le_bytes(data[0..4].try_into().unwrap()),
        data2: u16::from_le_bytes(data[4..6].try_into().unwrap()),
        data3: u16::from_le_bytes(data[6..8].try_into().unwrap()),
        data4: data[8..].try_into().unwrap(),
    }
}

fn is_managed(guid: GUID) -> bool {
    MANAGED.iter().any(|id| bytes(*id) == bytes(guid))
}

fn active() -> io::Result<GUID> {
    let mut result = null_mut();
    check(unsafe { PowerGetActiveScheme(null_mut(), &mut result) })?;
    if result.is_null() {
        return Err(io::Error::other("PowerGetActiveScheme returned no GUID"));
    }
    let guid = unsafe { *result };
    unsafe { LocalFree(result.cast()) };
    Ok(guid)
}

fn scheme_name(guid: &GUID) -> io::Result<String> {
    let mut name = [0u16; 256];
    let mut size = size_of_val(&name) as u32;
    check(unsafe {
        PowerReadFriendlyName(
            null_mut(),
            guid,
            null(),
            null(),
            name.as_mut_ptr().cast(),
            &mut size,
        )
    })?;
    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    Ok(String::from_utf16_lossy(&name[..end]))
}

fn read_value(scheme: &GUID, group: &GUID, setting: &GUID, on_ac: bool) -> io::Result<u32> {
    let read = if on_ac {
        PowerReadACValueIndex
    } else {
        PowerReadDCValueIndex
    };
    let mut value = 0;
    check(unsafe { read(null_mut(), scheme, group, setting, &mut value) })?;
    Ok(value)
}

fn profile(scheme: &GUID) -> io::Result<PowerProfile> {
    let read = |setting, on_ac| read_value(scheme, &CPU_GROUP, setting, on_ac);
    PowerProfile::from_values([
        read(&CPU_MAX, true)?,
        read(&CPU_MAX, false)?,
        read(&CPU_EPP, true)?,
        read(&CPU_EPP, false)?,
    ])
    .ok_or_else(|| io::Error::other("The power scheme uses values outside the editor's range"))
}

pub fn processor_policy() -> serde_json::Value {
    let Ok(scheme) = active() else {
        return serde_json::Value::Null;
    };
    let read = |id: u128| {
        let setting = GUID::from_u128(id);
        [true, false].map(|ac| read_value(&scheme, &CPU_GROUP, &setting, ac).ok())
    };
    serde_json::json!({
        "epp1":read(0x36687f9e_e3a5_4dbf_b1dc_15eb381c6864),
        "boost":read(0xbe337238_0d82_4146_a960_4f3749d470c7)
    })
}

pub fn state() -> (Option<String>, Option<PowerProfile>, bool, Option<String>) {
    let Ok(scheme) = active() else {
        return (None, None, false, None);
    };
    (
        scheme_name(&scheme).ok(),
        profile(&scheme).ok(),
        is_managed(scheme),
        Some(format!(
            "{:?}",
            windows::core::GUID::from_values(
                scheme.data1,
                scheme.data2,
                scheme.data3,
                scheme.data4
            )
        )),
    )
}

fn write_brightness(scheme: &GUID, on_ac: bool, value: u32) -> io::Result<()> {
    let write = if on_ac {
        PowerWriteACValueIndex
    } else {
        PowerWriteDCValueIndex
    };
    check(unsafe { write(null_mut(), scheme, &VIDEO_GROUP, &BRIGHTNESS, value) })
}

pub fn save_brightness(percent: u8) -> io::Result<()> {
    let on_ac = match supply().map(|(source, _)| source) {
        Some(1) => true,
        Some(0) => false,
        _ => {
            return Err(io::Error::other(
                "Windows did not identify the active power source",
            ));
        }
    };
    let scheme = active()?;
    let value = u32::from(percent);
    let previous = read_value(&scheme, &VIDEO_GROUP, &BRIGHTNESS, on_ac)?;
    if previous != value {
        write_brightness(&scheme, on_ac, value)?;
        // The plan must be reactivated after changing one of its settings.
        if let Err(error) = check(unsafe { PowerSetActiveScheme(null_mut(), &scheme) }) {
            let _ = write_brightness(&scheme, on_ac, previous);
            return Err(error);
        }
    }
    Ok(())
}

fn previous() -> GUID {
    settings::read_bytes("PreviousPlan")
        .map(from_bytes)
        .filter(|guid| !is_managed(*guid))
        .unwrap_or(BALANCED)
}

fn delete(guid: &GUID) -> io::Result<()> {
    if !is_managed(*guid) || bytes(active()?) == bytes(*guid) {
        return Err(io::Error::other(
            "Refusing to delete an active or unmanaged plan",
        ));
    }
    if scheme_name(guid).is_ok_and(|name| name != "OpenGCC") {
        return Err(io::Error::other("The power plan was renamed externally"));
    }
    let status = unsafe { PowerDeleteScheme(null_mut(), guid) };
    if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_NOT_FOUND) {
        Ok(())
    } else {
        check(status)
    }
}

pub fn apply(request: PowerProfile) -> io::Result<()> {
    let old = active()?;
    let previously_managed = is_managed(old);
    if !previously_managed {
        settings::write_bytes("PreviousPlan", &bytes(old))?;
    }
    let mut new = if bytes(old) == bytes(MANAGED[0]) {
        MANAGED[1]
    } else {
        MANAGED[0]
    };
    delete(&new)?;
    let base = if previously_managed { previous() } else { old };
    let mut destination = &mut new as *mut GUID;
    let status = unsafe { PowerDuplicateScheme(null_mut(), &base, &mut destination) };
    if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_NOT_FOUND) && previously_managed {
        check(unsafe { PowerDuplicateScheme(null_mut(), &BALANCED, &mut destination) })?;
    } else {
        check(status)?;
    }

    let result = (|| {
        let name = wide("OpenGCC");
        check(unsafe {
            PowerWriteFriendlyName(
                null_mut(),
                &new,
                null(),
                null(),
                name.as_ptr().cast(),
                (name.len() * 2) as u32,
            )
        })?;
        for (setting, ac, dc) in [
            (CPU_MAX, request.ac_cpu_max, request.dc_cpu_max),
            (CPU_EPP, request.ac_epp, request.dc_epp),
        ] {
            check(unsafe { PowerWriteACValueIndex(null_mut(), &new, &CPU_GROUP, &setting, ac) })?;
            check(unsafe { PowerWriteDCValueIndex(null_mut(), &new, &CPU_GROUP, &setting, dc) })?;
        }
        if previously_managed {
            for on_ac in [true, false] {
                if let Ok(value) = read_value(&old, &VIDEO_GROUP, &BRIGHTNESS, on_ac) {
                    write_brightness(&new, on_ac, value)?;
                }
            }
        }
        if profile(&new)? != request {
            return Err(io::Error::other(
                "Windows did not retain the requested power settings",
            ));
        }
        if bytes(active()?) != bytes(old) {
            return Err(io::Error::other(
                "The active plan changed during preparation",
            ));
        }
        check(unsafe { PowerSetActiveScheme(null_mut(), &new) })?;
        if bytes(active()?) != bytes(new) {
            return Err(io::Error::other(
                "Windows did not activate the OpenGCC plan",
            ));
        }
        if profile(&new).ok() != Some(request) {
            if bytes(active()?) == bytes(new) {
                check(unsafe { PowerSetActiveScheme(null_mut(), &old) })?;
            }
            return Err(io::Error::other(
                "Windows changed the requested indices after activation",
            ));
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = delete(&new);
    } else if previously_managed {
        let _ = delete(&old);
    }
    result
}

pub fn restore() -> io::Result<()> {
    if is_managed(active()?) {
        let status = unsafe { PowerSetActiveScheme(null_mut(), &previous()) };
        if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_NOT_FOUND) {
            check(unsafe { PowerSetActiveScheme(null_mut(), &BALANCED) })?;
        } else {
            check(status)?;
        }
    }
    for guid in &MANAGED {
        delete(guid)?;
    }
    Ok(())
}

pub fn supply() -> Option<(u8, Option<u8>)> {
    let mut status: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    if unsafe { GetSystemPowerStatus(&mut status) } == 0 {
        return None;
    }
    Some((
        status.ACLineStatus,
        (status.BatteryLifePercent <= 100).then_some(status.BatteryLifePercent),
    ))
}
