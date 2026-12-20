use serde::Deserialize;
use std::fs::OpenOptions;
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::time::{Duration, Instant};
use std::{io, ptr::null};
use windows::Devices::Radios::{Radio, RadioAccessStatus, RadioKind, RadioState};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eMultimedia, eRender};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows_sys::Win32::Storage::Nvme::{NVME_HEALTH_INFO_LOG, NVME_LOG_PAGE_HEALTH_INFO};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    IOCTL_STORAGE_QUERY_PROPERTY, NVMeDataTypeLogPage, PropertyStandardQuery, ProtocolTypeNvme,
    STORAGE_PROPERTY_ID, STORAGE_PROTOCOL_DATA_DESCRIPTOR, STORAGE_PROTOCOL_SPECIFIC_DATA,
    STORAGE_QUERY_TYPE, StorageDeviceProtocolSpecificProperty,
};
use wmi::WMIConnection;

use super::power;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy)]
pub enum DeviceAction {
    Read,
    Brightness(u8),
    BrightnessStep(bool),
    Volume(u8),
    Mute(bool),
    Wifi(bool),
    ToggleWifi,
    Bluetooth(bool),
}

impl DeviceAction {
    pub fn changes_brightness(self) -> bool {
        matches!(self, Self::Brightness(_) | Self::BrightnessStep(_))
    }
}

#[derive(Default)]
pub struct Devices {
    pub brightness: Option<u8>,
    pub volume: Option<u8>,
    pub muted: Option<bool>,
    pub wifi: Option<bool>,
    pub bluetooth: Option<bool>,
}

#[derive(Deserialize)]
struct PanelBrightness {
    #[serde(rename = "CurrentBrightness")]
    current: u8,
    #[serde(rename = "Level")]
    levels: Vec<u8>,
}

#[derive(Deserialize)]
#[serde(rename = "WmiMonitorBrightnessMethods")]
struct BrightnessMethods {
    #[serde(rename = "__Path")]
    path: String,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "PascalCase")]
struct BrightnessInput {
    timeout: u32,
    brightness: u8,
}

fn brightness(wmi: &WMIConnection) -> Result<PanelBrightness> {
    let list: Vec<PanelBrightness> = wmi.raw_query(
        "SELECT CurrentBrightness, Level FROM WmiMonitorBrightness WHERE Active = TRUE",
    )?;
    let [panel] = list
        .try_into()
        .map_err(|_| io::Error::other("Expected one active brightness controller"))?;
    Ok(panel)
}

fn set_brightness(request: impl FnOnce(u8) -> u8) -> Result<u8> {
    let wmi = WMIConnection::with_namespace_path("ROOT\\WMI")?;
    let panel = brightness(&wmi)?;
    let requested = request(panel.current);
    let actual = panel
        .levels
        .into_iter()
        .filter(|v| *v <= 100)
        .min_by_key(|level| level.abs_diff(requested))
        .ok_or_else(|| io::Error::other("The panel exposes no supported brightness levels"))?;
    if panel.current != actual {
        let methods: Vec<BrightnessMethods> =
            wmi.raw_query("SELECT * FROM WmiMonitorBrightnessMethods WHERE Active = TRUE")?;
        let [method] = methods
            .try_into()
            .map_err(|_| io::Error::other("Expected one active brightness method"))?;
        let method: BrightnessMethods = method;
        wmi.exec_instance_method::<BrightnessMethods, ()>(
            &method.path,
            "WmiSetBrightness",
            BrightnessInput {
                timeout: 0,
                brightness: actual,
            },
        )?;
        let deadline = Instant::now() + Duration::from_millis(450);
        while brightness(&wmi)?.current != actual {
            if Instant::now() >= deadline {
                return Err(
                    io::Error::other("The panel did not confirm the requested brightness").into(),
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    power::save_brightness(actual).map_err(|error| {
        io::Error::other(format!(
            "The brightness was applied but could not be saved in the Windows power plan ({error})"
        ))
    })?;
    Ok(actual)
}

struct WinRt;
// windows-rs caches the agile Radio factory across requests. Tearing down
// the last MTA between reads can leave GetRadiosAsync with a stale vtable.
thread_local! {
    static DEVICE_RUNTIME: windows::core::Result<WinRt> = WinRt::initialize();
}

impl WinRt {
    fn initialize() -> windows::core::Result<Self> {
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        Ok(Self)
    }
}
impl Drop for WinRt {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

fn audio() -> windows::core::Result<IAudioEndpointVolume> {
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
    let endpoint = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia)? };
    unsafe { endpoint.Activate(CLSCTX_ALL, None) }
}

fn radio_states() -> windows::core::Result<(Option<bool>, Option<bool>)> {
    let mut wifi = None;
    let mut bluetooth = None;
    for radio in Radio::GetRadiosAsync()?.join()? {
        let enabled = match radio.State()? {
            RadioState::On => true,
            RadioState::Off => false,
            _ => continue,
        };
        let slot = match radio.Kind()? {
            RadioKind::WiFi => &mut wifi,
            RadioKind::Bluetooth => &mut bluetooth,
            _ => continue,
        };
        *slot = Some(slot.unwrap_or(false) || enabled);
    }
    Ok((wifi, bluetooth))
}

fn set_radio(kind: RadioKind, enable: bool) -> Result<()> {
    if Radio::RequestAccessAsync()?.join()? != RadioAccessStatus::Allowed {
        return Err(io::Error::other(
            "Windows denied radio control. Use its network or Bluetooth settings.",
        )
        .into());
    }
    let target = if enable {
        RadioState::On
    } else {
        RadioState::Off
    };
    let mut found = false;
    for radio in Radio::GetRadiosAsync()?.join()? {
        if radio.Kind()? == kind {
            found = true;
            if radio.State()? != target {
                if radio.SetStateAsync(target)?.join()? != RadioAccessStatus::Allowed {
                    return Err(
                        io::Error::other("Windows refused the requested radio state").into(),
                    );
                }
                let deadline = Instant::now() + Duration::from_secs(2);
                while radio.State()? != target {
                    if Instant::now() >= deadline {
                        return Err(io::Error::other(
                            "The radio did not confirm the requested state",
                        )
                        .into());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
    if !found {
        return Err(io::Error::other("The requested radio is not exposed by Windows").into());
    }
    Ok(())
}

pub fn controls(action: DeviceAction) -> Result<Devices> {
    let confirmed_brightness = match action {
        DeviceAction::Brightness(percent) => Some(set_brightness(|_| percent)?),
        DeviceAction::BrightnessStep(increase) => Some(set_brightness(|current| {
            if increase {
                current.saturating_add(10).min(100)
            } else {
                current.saturating_sub(10)
            }
        })?),
        _ => None,
    };
    if confirmed_brightness.is_some() {
        return Ok(Devices {
            brightness: confirmed_brightness,
            ..Devices::default()
        });
    }

    let winrt = DEVICE_RUNTIME.with(|runtime| runtime.as_ref().map(|_| ()).map_err(Clone::clone));
    if matches!(
        action,
        DeviceAction::Wifi(_) | DeviceAction::ToggleWifi | DeviceAction::Bluetooth(_)
    ) {
        winrt.as_ref().map_err(Clone::clone)?;
    }
    match action {
        DeviceAction::Brightness(_) | DeviceAction::BrightnessStep(_) | DeviceAction::Read => {}
        DeviceAction::Volume(percent) => unsafe {
            audio()?.SetMasterVolumeLevelScalar(f32::from(percent) / 100.0, null())?;
        },
        DeviceAction::Mute(value) => unsafe { audio()?.SetMute(value, null())? },
        DeviceAction::Wifi(value) => set_radio(RadioKind::WiFi, value)?,
        DeviceAction::ToggleWifi => {
            let enabled = radio_states()?
                .0
                .ok_or_else(|| io::Error::other("No controllable Wi-Fi radio is available"))?;
            set_radio(RadioKind::WiFi, !enabled)?;
        }
        DeviceAction::Bluetooth(value) => set_radio(RadioKind::Bluetooth, value)?,
    }
    let mut devices = Devices::default();
    if let Ok(wmi) = WMIConnection::with_namespace_path("ROOT\\WMI") {
        devices.brightness = brightness(&wmi)
            .ok()
            .map(|panel| panel.current)
            .filter(|v| *v <= 100);
    }
    if let Ok(endpoint) = audio() {
        devices.volume = unsafe { endpoint.GetMasterVolumeLevelScalar() }
            .ok()
            .map(|v| (v * 100.0).round() as u8);
        devices.muted = unsafe { endpoint.GetMute() }.ok().map(|v| v.as_bool());
    }
    if winrt.is_ok()
        && let Ok((wifi, bluetooth)) = radio_states()
    {
        devices.wifi = wifi;
        devices.bluetooth = bluetooth;
    }
    match action {
        DeviceAction::Volume(value) if devices.volume != Some(value) => {
            return Err(io::Error::other(
                "The audio endpoint did not confirm the requested volume",
            )
            .into());
        }
        DeviceAction::Mute(value) if devices.muted != Some(value) => {
            return Err(io::Error::other(
                "The audio endpoint did not confirm the requested mute state",
            )
            .into());
        }
        _ => {}
    }
    Ok(devices)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Disk {
    pub friendly_name: String,
    pub size: u64,
    pub health_status: u16,
    pub media_type: u16,
    pub bus_type: Option<u16>,
    pub firmware_version: Option<String>,
    device_id: Option<String>,
    unique_id: Option<String>,
    #[serde(skip)]
    pub telemetry: Option<DiskTelemetry>,
}

#[derive(Default)]
pub struct DiskTelemetry {
    pub temperature: Option<i32>,
    pub wear: Option<u8>,
    pub power_on_hours: Option<u64>,
    pub bytes_written: Option<u64>,
    pub bytes_read: Option<u64>,
    pub warning: Option<u8>,
    pub spare: Option<u8>,
    pub media_errors: Option<u64>,
    pub unsafe_shutdowns: Option<u64>,
    pub warning_minutes: Option<u32>,
    pub critical_minutes: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DiskEndpoint {
    unique_id: Option<String>,
    size: Option<u64>,
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ReliabilityCounter {
    device_id: Option<String>,
    temperature: Option<u8>,
    wear: Option<u8>,
    power_on_hours: Option<u32>,
}

#[repr(C)]
struct NvmeRequest {
    property: STORAGE_PROPERTY_ID,
    query_type: STORAGE_QUERY_TYPE,
    protocol: STORAGE_PROTOCOL_SPECIFIC_DATA,
    payload: [u8; size_of::<NVME_HEALTH_INFO_LOG>()],
}

fn read_nvme(path: &str) -> Option<DiskTelemetry> {
    let disk = OpenOptions::new().access_mode(0).open(path).ok()?;
    let mut request = NvmeRequest {
        property: StorageDeviceProtocolSpecificProperty,
        query_type: PropertyStandardQuery,
        protocol: STORAGE_PROTOCOL_SPECIFIC_DATA {
            ProtocolType: ProtocolTypeNvme,
            DataType: NVMeDataTypeLogPage as u32,
            ProtocolDataRequestValue: NVME_LOG_PAGE_HEALTH_INFO as u32,
            ProtocolDataRequestSubValue: 0,
            ProtocolDataOffset: size_of::<STORAGE_PROTOCOL_SPECIFIC_DATA>() as u32,
            ProtocolDataLength: size_of::<NVME_HEALTH_INFO_LOG>() as u32,
            FixedProtocolReturnData: 0,
            ProtocolDataRequestSubValue2: 0,
            ProtocolDataRequestSubValue3: 0,
            ProtocolDataRequestSubValue4: 0,
        },
        payload: [0; size_of::<NVME_HEALTH_INFO_LOG>()],
    };
    let buffer = (&mut request as *mut NvmeRequest).cast();
    let capacity = size_of::<NvmeRequest>() as u32;
    let mut returned = 0;
    // IOCTL_STORAGE_QUERY_PROPERTY reads the SMART log page through the documented buffered request.
    let success = unsafe {
        DeviceIoControl(
            disk.as_raw_handle(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            buffer,
            capacity,
            buffer,
            capacity,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if success == 0 || returned > capacity {
        return None;
    }
    parse_nvme(unsafe { std::slice::from_raw_parts(buffer.cast(), returned as usize) })
}

fn parse_nvme(response: &[u8]) -> Option<DiskTelemetry> {
    let header_size = size_of::<STORAGE_PROTOCOL_DATA_DESCRIPTOR>() as u32;
    response.get(..header_size as usize)?;
    let header = unsafe {
        response
            .as_ptr()
            .cast::<STORAGE_PROTOCOL_DATA_DESCRIPTOR>()
            .read_unaligned()
    };
    let protocol = header.ProtocolSpecificData;
    if header.Version != header_size
        || header.Size != header_size
        || protocol.ProtocolType != ProtocolTypeNvme
        || protocol.DataType != NVMeDataTypeLogPage as u32
        || protocol.ProtocolDataOffset < size_of::<STORAGE_PROTOCOL_SPECIFIC_DATA>() as u32
        || protocol.ProtocolDataLength < size_of::<NVME_HEALTH_INFO_LOG>() as u32
    {
        return None;
    }
    let offset = std::mem::offset_of!(STORAGE_PROTOCOL_DATA_DESCRIPTOR, ProtocolSpecificData)
        .checked_add(protocol.ProtocolDataOffset as usize)?;
    let data = response.get(offset..offset.checked_add(size_of::<NVME_HEALTH_INFO_LOG>())?)?;
    if data.iter().all(|byte| *byte == 0) {
        return None;
    }
    let log = unsafe {
        data.as_ptr()
            .cast::<NVME_HEALTH_INFO_LOG>()
            .read_unaligned()
    };
    let temperature = u16::from_le_bytes(log.Temperature);
    let bytes = |value| {
        let units = u128::from_le_bytes(value);
        (units != 0).then_some(())?;
        units.checked_mul(512_000)?.try_into().ok()
    };
    Some(DiskTelemetry {
        temperature: (temperature != 0).then_some(i32::from(temperature) - 273),
        wear: Some(log.PercentageUsed),
        warning: Some(data[0]),
        spare: (log.AvailableSpare <= 100).then_some(log.AvailableSpare),
        media_errors: u128::from_le_bytes(log.MediaErrors).try_into().ok(),
        unsafe_shutdowns: u128::from_le_bytes(log.UnsafeShutdowns).try_into().ok(),
        warning_minutes: Some(log.WarningCompositeTemperatureTime),
        critical_minutes: Some(log.CriticalCompositeTemperatureTime),
        power_on_hours: u128::from_le_bytes(log.PowerOnHours).try_into().ok(),
        bytes_written: bytes(log.DataUnitWritten),
        bytes_read: bytes(log.DataUnitRead),
    })
}

pub fn disks() -> Result<Vec<Disk>> {
    let wmi = WMIConnection::with_namespace_path("ROOT\\Microsoft\\Windows\\Storage")?;
    let mut disks: Vec<Disk> = wmi.raw_query(
        "SELECT FriendlyName, Size, HealthStatus, MediaType, BusType, FirmwareVersion, DeviceId, UniqueId FROM MSFT_PhysicalDisk",
    )?;
    if disks.iter().any(|disk| disk.bus_type == Some(17)) {
        let endpoints: Vec<DiskEndpoint> = wmi
            .raw_query("SELECT UniqueId, Size, Path FROM MSFT_Disk WHERE BusType=17")
            .unwrap_or_default();
        for disk in disks.iter_mut().filter(|disk| disk.bus_type == Some(17)) {
            if let Some(id) = disk.unique_id.as_deref().filter(|id| !id.is_empty()) {
                let mut matches = endpoints.iter().filter(|entry| {
                    entry.unique_id.as_deref() == Some(id) && entry.size == Some(disk.size)
                });
                if let (Some(endpoint), None) = (matches.next(), matches.next()) {
                    disk.telemetry = endpoint.path.as_deref().and_then(read_nvme);
                }
            }
        }
    }
    if disks.iter().any(|disk| disk.telemetry.is_none()) {
        let counters: Vec<ReliabilityCounter> = wmi.raw_query(
            "SELECT DeviceId, Temperature, Wear, PowerOnHours FROM MSFT_StorageReliabilityCounter",
        ).unwrap_or_default();
        for disk in disks.iter_mut().filter(|disk| disk.telemetry.is_none()) {
            if let Some(id) = disk.device_id.as_deref().filter(|id| !id.is_empty()) {
                let mut matches = counters
                    .iter()
                    .filter(|counter| counter.device_id.as_deref() == Some(id));
                if let (Some(counter), None) = (matches.next(), matches.next()) {
                    disk.telemetry = Some(DiskTelemetry {
                        temperature: counter.temperature.map(i32::from),
                        wear: counter.wear,
                        power_on_hours: counter.power_on_hours.map(u64::from),
                        ..DiskTelemetry::default()
                    });
                }
            }
        }
    }
    Ok(disks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "reads the desktop audio and radio state repeatedly without changing it"]
    fn repeated_general_page_reads() {
        for _ in 0..50 {
            let devices = controls(DeviceAction::Read).unwrap();
            assert!(devices.wifi.is_some() || devices.bluetooth.is_some());
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    #[test]
    #[ignore = "changes the default audio volume by one percentage point and restores it"]
    fn physical_audio_volume_round_trip() {
        let _runtime = WinRt::initialize().unwrap();
        let endpoint = audio().unwrap();
        let original = unsafe { endpoint.GetMasterVolumeLevelScalar().unwrap() };
        let percent = (original * 100.0).round() as u8;
        let requested = if percent == 0 { 1 } else { percent - 1 };
        let changed = controls(DeviceAction::Volume(requested));
        unsafe {
            endpoint
                .SetMasterVolumeLevelScalar(original, null())
                .unwrap()
        };
        let restored = unsafe { endpoint.GetMasterVolumeLevelScalar().unwrap() };
        assert!((original - restored).abs() < 0.0001);
        assert_eq!(changed.unwrap().volume, Some(requested));
        println!(
            "Audio read-back: {percent}% -> {requested}% -> {}%",
            (restored * 100.0).round()
        );
    }

    #[test]
    fn storage_fallback_preserves_32_bit_power_on_hours() {
        let counter: ReliabilityCounter = serde_json::from_value(serde_json::json!({
            "DeviceId": "1", "PowerOnHours": 70000
        }))
        .unwrap();
        assert_eq!(counter.power_on_hours, Some(70_000));
    }

    #[test]
    fn nvme_health_checks_descriptor_and_converts_vendor_counters() {
        let header = size_of::<STORAGE_PROTOCOL_DATA_DESCRIPTOR>();
        let mut response = [0; size_of::<NvmeRequest>()];
        for (index, value) in [
            header as u32,
            header as u32,
            ProtocolTypeNvme as u32,
            NVMeDataTypeLogPage as u32,
            NVME_LOG_PAGE_HEALTH_INFO as u32,
            0,
            size_of::<STORAGE_PROTOCOL_SPECIFIC_DATA>() as u32,
            size_of::<NVME_HEALTH_INFO_LOG>() as u32,
        ]
        .into_iter()
        .enumerate()
        {
            response[index * 4..][..4].copy_from_slice(&value.to_le_bytes());
        }
        let log = &mut response[header..];
        log[1..3].copy_from_slice(&307_u16.to_le_bytes());
        log[0] = 4;
        log[3] = 90;
        log[5] = 115;
        log[144] = 3;
        log[160] = 2;
        log[192] = 8;
        log[196] = 5;
        log[48..64].copy_from_slice(&3_u128.to_le_bytes());
        log[128..144].copy_from_slice(&12_357_u128.to_le_bytes());

        let result = parse_nvme(&response).unwrap();
        assert_eq!(result.temperature, Some(34));
        assert_eq!(result.wear, Some(115));
        assert_eq!(result.warning, Some(4));
        assert_eq!(result.spare, Some(90));
        assert_eq!(result.unsafe_shutdowns, Some(3));
        assert_eq!(result.media_errors, Some(2));
        assert_eq!(result.warning_minutes, Some(8));
        assert_eq!(result.critical_minutes, Some(5));
        assert_eq!(result.bytes_written, Some(1_536_000));
        assert_eq!(result.bytes_read, None);
        assert_eq!(result.power_on_hours, Some(12_357));
        assert!(parse_nvme(&response[..response.len() - 1]).is_none());
        response[header..].fill(0);
        assert!(parse_nvme(&response).is_none());
        response[24..28].fill(0xff);
        assert!(parse_nvme(&response).is_none());
    }
}
