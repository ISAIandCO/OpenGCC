use std::io::{self, Read};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Devices::Display::*;
use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::ColorSystem::{GetDeviceGammaRamp, SetDeviceGammaRamp};

use super::check;
use crate::model::{TEMPERATURES, read_vcgt, white_point};

type Ramp = [[u16; 256]; 3];

struct Panel {
    source: [u16; 32],
    path: String,
    id: String,
}

fn active_paths() -> io::Result<Vec<DISPLAYCONFIG_PATH_INFO>> {
    let (mut path_count, mut mode_count) = (0, 0);
    let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = Vec::new();
    let mut queried = false;
    for _ in 0..3 {
        unsafe {
            check(GetDisplayConfigBufferSizes(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                &mut mode_count,
            ))?;
            paths.resize(path_count as usize, std::mem::zeroed());
            let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> =
                vec![std::mem::zeroed(); mode_count as usize];
            let result = QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                null_mut(),
            );
            if result == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            check(result)?;
        }
        paths.truncate(path_count as usize);
        queried = true;
        break;
    }
    if !queried {
        return Err(io::Error::other("Display topology is changing"));
    }

    Ok(paths)
}

// Explicit request only. Creating a DXGI factory can wake a discrete GPU.
pub fn topology() -> io::Result<serde_json::Value> {
    use serde_json::json;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    let paths = active_paths()?;
    let adapters = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }?;
    let mut result = Vec::new();
    for index in 0..64 {
        let adapter = match unsafe { adapters.EnumAdapters1(index) } {
            Ok(adapter) => adapter,
            Err(e) if e.code().0 as u32 == 0x887a0002 => break,
            Err(e) => return Err(e.into()),
        };
        let Ok(d) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if d.Flags & 2 != 0 {
            continue;
        }
        let name = String::from_utf16_lossy(
            &d.Description[..d
                .Description
                .iter()
                .position(|v| *v == 0)
                .unwrap_or(d.Description.len())],
        );
        let id = d.AdapterLuid;
        let targets=paths.iter().filter(|path|{
            let other=path.targetInfo.adapterId;
            id.LowPart==other.LowPart && id.HighPart==other.HighPart
        }).map(|path|{
            let target=path.targetInfo;
            let source=path.sourceInfo;
            let connection=match target.outputTechnology {
                DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED=>"eDP",
                DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL=>"Internal",
                DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS=>"LVDS",
                DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI=>"HDMI",
                DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL=>"DisplayPort",
                _=>"Other",
            };
            let rate=target.refreshRate;
            json!({"connection":connection,"numerator":rate.Numerator,"denominator":rate.Denominator,
                "source":format!("{:08X}:{:08X}/{}",source.adapterId.HighPart,source.adapterId.LowPart,source.id),
                "target":target.id})
        }).collect::<Vec<_>>();
        result.push(
            json!({"name":name,"luid":format!("{:08X}:{:08X}",id.HighPart,id.LowPart),
            "pci":(d.DeviceId<<16)|d.VendorId,"subsystem":d.SubSysId,"outputs":targets}),
        );
    }
    Ok(json!(result))
}

fn internal_panel() -> io::Result<Panel> {
    let paths = active_paths()?;
    let path = paths
        .iter()
        .find(|p| {
            matches!(
                p.targetInfo.outputTechnology,
                DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
            )
        })
        .ok_or_else(|| io::Error::other("No active internal display"))?;
    let same_source = |other: &&DISPLAYCONFIG_PATH_INFO| {
        let a = other.sourceInfo.adapterId;
        let b = path.sourceInfo.adapterId;
        a.HighPart == b.HighPart
            && a.LowPart == b.LowPart
            && other.sourceInfo.id == path.sourceInfo.id
    };
    if paths.iter().filter(same_source).count() != 1 {
        return Err(io::Error::other(
            "Internal display shares its output with a cloned screen",
        ));
    }

    let mut advanced: DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO = unsafe { std::mem::zeroed() };
    advanced.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
        size: size_of_val(&advanced) as u32,
        adapterId: path.targetInfo.adapterId,
        id: path.targetInfo.id,
    };
    check(unsafe { DisplayConfigGetDeviceInfo(&mut advanced.header) } as u32)?;
    if unsafe { advanced.Anonymous.value } & 2 != 0 {
        return Err(io::Error::other("Advanced Color / HDR is active"));
    }

    let mut source: DISPLAYCONFIG_SOURCE_DEVICE_NAME = unsafe { std::mem::zeroed() };
    source.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
        size: size_of_val(&source) as u32,
        adapterId: path.sourceInfo.adapterId,
        id: path.sourceInfo.id,
    };
    check(unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } as u32)?;
    let mut target: DISPLAYCONFIG_TARGET_DEVICE_NAME = unsafe { std::mem::zeroed() };
    target.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
        size: size_of_val(&target) as u32,
        adapterId: path.targetInfo.adapterId,
        id: path.targetInfo.id,
    };
    check(unsafe { DisplayConfigGetDeviceInfo(&mut target.header) } as u32)?;
    let n = target
        .monitorDevicePath
        .iter()
        .position(|&x| x == 0)
        .unwrap_or(target.monitorDevicePath.len());
    let device_path = String::from_utf16_lossy(&target.monitorDevicePath[..n]).to_ascii_uppercase();
    let id = device_path
        .split('#')
        .nth(1)
        .filter(|s| {
            s.len() == 7
                && s.as_bytes()[..3].iter().all(u8::is_ascii_uppercase)
                && s.as_bytes()[3..].iter().all(u8::is_ascii_hexdigit)
        })
        .ok_or_else(|| io::Error::other("Internal display has no usable EDID model ID"))?;
    Ok(Panel {
        source: source.viewGdiDeviceName,
        id: id.into(),
        path: device_path,
    })
}

struct Dc(HDC);
impl Dc {
    fn open(panel: &Panel) -> io::Result<Self> {
        let dc = unsafe {
            CreateDCW(
                windows_sys::w!("DISPLAY"),
                panel.source.as_ptr(),
                null(),
                null(),
            )
        };
        if dc.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(dc))
        }
    }

    fn read(&self) -> io::Result<Ramp> {
        let mut ramp = [[0u16; 256]; 3];
        if unsafe { GetDeviceGammaRamp(self.0, ramp.as_mut_ptr().cast()) } == 0 {
            return Err(io::Error::other(
                "Display driver does not expose a readable SDR gamma ramp",
            ));
        }
        Ok(ramp)
    }

    fn write(&self, desired: &Ramp) -> io::Result<Ramp> {
        let mut ramp = *desired;
        if unsafe { SetDeviceGammaRamp(self.0, ramp.as_mut_ptr().cast()) } == 0 {
            return Err(io::Error::other(
                "Display driver rejected the SDR gamma ramp",
            ));
        }
        let actual = self.read()?;
        if actual
            .iter()
            .flatten()
            .zip(desired.iter().flatten())
            .any(|(actual, target)| actual.abs_diff(*target) > 511)
        {
            return Err(io::Error::other(
                "Display driver did not apply the requested SDR gamma ramp",
            ));
        }
        Ok(actual)
    }
}
impl Drop for Dc {
    fn drop(&mut self) {
        unsafe { DeleteDC(self.0) };
    }
}

struct Calibration {
    path: String,
    original: Ramp,
    applied: Ramp,
    expected: Ramp,
}

#[derive(Default)]
pub struct Display {
    saved: Option<Calibration>,
}

impl Display {
    pub fn observed(&self, selected: Option<u32>) -> Option<u32> {
        let temperature = selected?;
        if temperature == 0 {
            return Some(0);
        }
        let saved = self.saved.as_ref()?;
        let panel = internal_panel().ok()?;
        if panel.path != saved.path || Dc::open(&panel).ok()?.read().ok()? != saved.applied {
            return None;
        }
        Some(temperature)
    }

    pub fn apply(&mut self, temperature: u32) -> io::Result<bool> {
        let panel = internal_panel()?;
        let dc = Dc::open(&panel)?;
        let current = dc.read()?;
        let original = match &self.saved {
            Some(saved) if saved.path == panel.path && current == saved.applied => saved.original,
            Some(_) => {
                return Err(io::Error::other(
                    "The display or calibration changed externally. Release the previous correction first.",
                ));
            }
            None => current,
        };
        let gain =
            white_point(temperature).ok_or_else(|| io::Error::other("Expected 5500–7500 K"))?;
        let path = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|p| {
                p.join("OpenGCC")
                    .join("color")
                    .join(&panel.id)
                    .join(format!("D{temperature}.icm"))
            });
        let oem = if TEMPERATURES[..4].contains(&temperature) {
            path.filter(|p| p.is_file())
                .map(|p| {
                    let mut profile = Vec::new();
                    std::fs::File::open(p)?
                        .take(5_000_001)
                        .read_to_end(&mut profile)?;
                    read_vcgt(&profile)
                        .ok_or_else(|| io::Error::other("Invalid OEM ICC video card table"))
                })
                .transpose()?
        } else {
            None
        };
        let desired = oem.unwrap_or_else(|| {
            std::array::from_fn(|i| {
                original[i].map(|sample| (f64::from(sample) * gain[i]).round() as u16)
            })
        });
        let applied = match dc.write(&desired) {
            Ok(applied) => applied,
            Err(error) => {
                let _ = dc.write(&current);
                return Err(error);
            }
        };
        self.saved = Some(Calibration {
            path: panel.path,
            original,
            applied,
            expected: desired,
        });
        Ok(oem.is_some())
    }

    pub fn restore(&mut self) -> io::Result<()> {
        if let Some(saved) = &self.saved {
            let panel = internal_panel()?;
            if saved.path != panel.path {
                return Err(io::Error::other(
                    "The calibrated panel is not the active panel",
                ));
            }
            let dc = Dc::open(&panel)?;
            if dc.read()? == saved.applied {
                dc.write(&saved.original)?;
            }
        }
        self.saved = None;
        Ok(())
    }

    pub fn resume(&mut self) {
        let Some(saved) = &mut self.saved else { return };
        let Ok(panel) = internal_panel() else { return };
        if panel.path != saved.path {
            return;
        }
        let Ok(dc) = Dc::open(&panel) else { return };
        if dc.read().is_ok_and(|ramp| ramp == saved.original) {
            if let Ok(applied) = dc.write(&saved.expected) {
                saved.applied = applied;
            } else {
                let _ = dc.write(&saved.original);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "single DXGI and active display query which may wake a GPU"]
    fn physical_display_routes() {
        let routes = topology().unwrap();
        assert!(
            routes
                .as_array()
                .unwrap()
                .iter()
                .any(|a| !a["outputs"].as_array().unwrap().is_empty())
        );
        println!("ROUTES={routes}");
    }

    #[test]
    #[ignore = "requires an active internal Windows SDR display"]
    fn physical_sdr_readback() {
        let panel = internal_panel().expect("active internal SDR panel");
        let ramp = Dc::open(&panel).unwrap().read().unwrap();
        assert!(ramp.iter().all(|channel| channel[255] > channel[0]));
        println!(
            "{}: {} SDR samples/channel, endpoints {:?}",
            panel.id,
            ramp[0].len(),
            ramp.map(|channel| (channel[0], channel[255]))
        );
    }

    #[test]
    #[ignore = "temporarily changes the active internal SDR white point and restores its original LUT"]
    fn physical_white_point_round_trip() {
        let panel = internal_panel().expect("active internal SDR panel");
        let dc = Dc::open(&panel).unwrap();
        let before = dc.read().unwrap();
        let mut display = Display::default();
        let apply = display.apply(5800);
        let actual = dc.read();
        let observed = display.observed(Some(5800));
        let restore = display.restore();
        let after = dc.read().unwrap();
        assert!(after == before, "the original SDR table was not restored");
        restore.unwrap();
        apply.unwrap();
        assert!(
            actual.unwrap() != before,
            "the test white point made no change"
        );
        assert_eq!(observed, Some(5800));
    }
}
