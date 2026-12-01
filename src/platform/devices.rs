use serde::Deserialize;
use std::{io, ptr::null};
use windows::Devices::Radios::{Radio, RadioAccessStatus, RadioKind, RadioState};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eMultimedia, eRender};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use wmi::WMIConnection;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy)]
pub enum DeviceAction {
    Read,
    Brightness(u8),
    Volume(u8),
    Mute(bool),
    Wifi(bool),
    Bluetooth(bool),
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

fn set_brightness(requested: u8) -> Result<()> {
    let wmi = WMIConnection::with_namespace_path("ROOT\\WMI")?;
    let panel = brightness(&wmi)?;
    let actual = panel
        .levels
        .into_iter()
        .filter(|v| *v <= 100)
        .min_by_key(|level| level.abs_diff(requested))
        .ok_or_else(|| io::Error::other("The panel exposes no supported brightness levels"))?;
    if panel.current == actual {
        return Ok(());
    }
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
    if brightness(&wmi)?.current != actual {
        return Err(io::Error::other("The panel did not confirm the requested brightness").into());
    }
    Ok(())
}

struct WinRt;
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
            if radio.State()? != target
                && radio.SetStateAsync(target)?.join()? != RadioAccessStatus::Allowed
            {
                return Err(io::Error::other("Windows refused the requested radio state").into());
            }
        }
    }
    if !found {
        return Err(io::Error::other("The requested radio is not exposed by Windows").into());
    }
    Ok(())
}

pub fn controls(action: DeviceAction) -> Result<Devices> {
    let winrt = WinRt::initialize();
    match action {
        DeviceAction::Brightness(percent) => set_brightness(percent)?,
        DeviceAction::Volume(percent) => unsafe {
            audio()?.SetMasterVolumeLevelScalar(f32::from(percent) / 100.0, null())?;
        },
        DeviceAction::Mute(value) => unsafe { audio()?.SetMute(value, null())? },
        DeviceAction::Wifi(value) => set_radio(RadioKind::WiFi, value)?,
        DeviceAction::Bluetooth(value) => set_radio(RadioKind::Bluetooth, value)?,
        DeviceAction::Read => {}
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
    if let Ok(_winrt) = winrt
        && let Ok((wifi, bluetooth)) = radio_states()
    {
        devices.wifi = wifi;
        devices.bluetooth = bluetooth;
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
}

pub fn disks() -> Result<Vec<Disk>> {
    let wmi = WMIConnection::with_namespace_path("ROOT\\Microsoft\\Windows\\Storage")?;
    Ok(wmi.raw_query(
        "SELECT FriendlyName, Size, HealthStatus, MediaType, BusType, FirmwareVersion FROM MSFT_PhysicalDisk",
    )?)
}
