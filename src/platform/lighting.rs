use std::io;
use std::mem::{offset_of, size_of};
use std::ptr::{null, null_mut};
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Devices::HumanInterfaceDevice::*;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_NO_MORE_ITEMS, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::core::GUID;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Controller {
    Ite { zone: bool, white: bool },
    Ione,
}

const PALETTE: [(u8, [u8; 3]); 5] = [
    (7, [255, 255, 255]),
    (1, [255, 0, 0]),
    (2, [0, 255, 0]),
    (4, [0, 0, 255]),
    (6, [128, 0, 255]),
];

#[derive(Clone, Copy)]
pub struct Lighting {
    pub brightness: u8,
    pub rgb: bool,
    pub palette: Option<usize>,
}

struct Interfaces(HDEVINFO);

impl Drop for Interfaces {
    fn drop(&mut self) {
        unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

struct Device(HANDLE);

impl Drop for Device {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn open(path: *const u16, access: u32) -> io::Result<Device> {
    let handle = unsafe {
        CreateFileW(
            path,
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        Ok(Device(handle))
    }
}

fn identify(device: &Device) -> Option<Controller> {
    let mut ids = HIDD_ATTRIBUTES {
        Size: size_of::<HIDD_ATTRIBUTES>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    if unsafe { HidD_GetAttributes(device.0, &mut ids) } == 0
        || !matches!(ids.VendorID, 0x1044 | 0x0414)
    {
        return None;
    }
    let mut data: PHIDP_PREPARSED_DATA = 0;
    let mut caps = unsafe { std::mem::zeroed::<HIDP_CAPS>() };
    if unsafe { HidD_GetPreparsedData(device.0, &mut data) } == 0 {
        return None;
    }
    let result = unsafe { HidP_GetCaps(data, &mut caps) };
    unsafe { HidD_FreePreparsedData(data) };
    if result != HIDP_STATUS_SUCCESS || caps.UsagePage < 0xff00 {
        return None;
    }
    match (ids.ProductID, caps.FeatureReportByteLength) {
        (0x7a3c..=0x7a3e, 264) => Some(Controller::Ione),
        (pid @ (0x7a38 | 0x7a3a..=0x7a3b | 0x7a3f..=0x7a41 | 0x7a5a), 9) => Some(Controller::Ite {
            zone: matches!(pid, 0x7a41 | 0x7a5a),
            white: matches!(pid, 0x7a3a | 0x7a40),
        }),
        _ => None,
    }
}

fn find() -> io::Result<Option<(Device, Controller)>> {
    let mut guid = unsafe { std::mem::zeroed::<GUID>() };
    unsafe { HidD_GetHidGuid(&mut guid) };
    let list = unsafe {
        SetupDiGetClassDevsW(
            &guid,
            null(),
            null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    if list == INVALID_HANDLE_VALUE as isize {
        return Err(io::Error::last_os_error());
    }
    let list = Interfaces(list);
    let mut found = None;
    let mut next = 0;
    loop {
        let index = next;
        next += 1;
        let mut item = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..unsafe { std::mem::zeroed() }
        };
        if unsafe { SetupDiEnumDeviceInterfaces(list.0, null(), &guid, index, &mut item) } == 0 {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_NO_MORE_ITEMS as i32) {
                Ok(found)
            } else {
                Err(error)
            };
        }
        let mut bytes = 0;
        unsafe {
            SetupDiGetDeviceInterfaceDetailW(list.0, &item, null_mut(), 0, &mut bytes, null_mut());
        }
        if !(8..=65536).contains(&bytes) {
            continue;
        }
        let mut buffer = vec![0u64; (bytes as usize).div_ceil(size_of::<u64>())];
        let details = buffer
            .as_mut_ptr()
            .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        unsafe { (*details).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 };
        if unsafe {
            SetupDiGetDeviceInterfaceDetailW(list.0, &item, details, bytes, null_mut(), null_mut())
        } == 0
        {
            continue;
        }
        let path = unsafe {
            buffer
                .as_ptr()
                .cast::<u8>()
                .add(offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath))
                .cast::<u16>()
        };
        let Ok(device) = open(path, 0) else { continue };
        let Some(controller) = identify(&device) else {
            continue;
        };
        let opened = open(path, GENERIC_READ | GENERIC_WRITE)?;
        if found.is_some() {
            return Err(io::Error::other(
                "Multiple compatible keyboard HID interfaces",
            ));
        }
        found = Some((opened, controller));
    }
}

fn ite_checksum(report: &mut [u8]) {
    report[8] = 255 - report[1..8].iter().copied().fold(0u8, u8::wrapping_add);
}

fn send(device: &Device, data: &mut [u8]) -> io::Result<()> {
    if unsafe { HidD_SetFeature(device.0, data.as_mut_ptr().cast(), data.len() as u32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn read(device: &Device, kind: Controller) -> io::Result<Vec<u8>> {
    let mut data = match kind {
        Controller::Ite { zone, .. } => {
            let mut query = vec![0, 0x88, if zone { 2 } else { 0 }, 0, 0, 0, 0, 0, 0];
            ite_checksum(&mut query);
            send(device, &mut query)?;
            vec![0; 9]
        }
        Controller::Ione => {
            let mut query = vec![0; 264];
            query[..2].copy_from_slice(&[7, 0x82]);
            send(device, &mut query)?;
            thread::sleep(Duration::from_millis(65));
            query
        }
    };
    if unsafe { HidD_GetFeature(device.0, data.as_mut_ptr().cast(), data.len() as u32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let valid = match kind {
        Controller::Ite { zone, .. } => {
            let mode = data[3];
            data[0] == 0
                && data[5] <= 50
                && if zone {
                    matches!(mode, 1..=7 | 9)
                } else {
                    matches!(mode, 1..=13 | 51..=55)
                }
        }
        Controller::Ione => data[0] == 7 && data[10] <= 20 && data[12] <= 100,
    };
    if !valid {
        let message = if matches!(kind, Controller::Ite { zone: true, .. }) {
            "The zoned RGB keyboard returned an unrecognized effect profile"
        } else {
            "Keyboard firmware returned an unrecognized profile"
        };
        return Err(io::Error::new(io::ErrorKind::InvalidData, message));
    }
    Ok(data)
}

fn state(data: &[u8], kind: Controller) -> Lighting {
    match kind {
        Controller::Ite { white, .. } => Lighting {
            brightness: data[5] * 2,
            rgb: !white,
            palette: (data[3] == 1)
                .then(|| PALETTE.iter().position(|&(color, _)| color == data[6]))
                .flatten(),
        },
        Controller::Ione => Lighting {
            brightness: data[12],
            rgb: true,
            palette: (data[10] == 0)
                .then(|| PALETTE.iter().position(|&(_, color)| data[14..17] == color))
                .flatten(),
        },
    }
}

pub fn controls(change: Option<(u8, Option<usize>)>) -> io::Result<Option<Lighting>> {
    let Some((device, kind)) = find()? else {
        return Ok(None);
    };
    let mut data = match read(&device, kind) {
        Err(error) if change.is_none() && error.kind() == io::ErrorKind::InvalidData => {
            return Ok(None);
        }
        result => result?,
    };
    if let Some((brightness, palette)) = change {
        let old = state(&data, kind);
        if brightness > 100 || palette.is_some_and(|n| !old.rgb || n >= PALETTE.len()) {
            return Err(io::Error::other("Unsupported keyboard lighting setting"));
        }
        let expected = match kind {
            Controller::Ite { .. } => {
                data[1] = 8;
                data[2] = 0;
                data[5] = brightness.div_ceil(2);
                if let Some(index) = palette {
                    data[3] = 1;
                    data[6] = PALETTE[index].0;
                }
                ite_checksum(&mut data);
                data[5] * 2
            }
            Controller::Ione => {
                data[1] = 2;
                data[2] = 0;
                data[12] = brightness;
                if let Some(index) = palette {
                    data[10] = 0;
                    data[11] = 255;
                    data[14..17].copy_from_slice(&PALETTE[index].1);
                }
                brightness
            }
        };
        send(&device, &mut data)?;
        thread::sleep(Duration::from_millis(65));
        data = read(&device, kind)?;
        let current = state(&data, kind);
        if current.brightness != expected || palette.is_some_and(|n| current.palette != Some(n)) {
            return Err(io::Error::other(
                "Keyboard firmware did not confirm the requested profile",
            ));
        }
        return Ok(Some(current));
    }
    Ok(Some(state(&data, kind)))
}
